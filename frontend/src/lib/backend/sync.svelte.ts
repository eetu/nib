// Live file sync (connected mode). Opens a WebSocket to /ws/files/{path}, streams the local
// editor's committed ops to the backend (which writes them to the file), and applies remote ops
// (from another browser or the LLM) back into the document — echo-guarded by a per-tab client id.
// Only imported behind `BACKEND`. A `.svelte.ts` module so the reactive `$state` compiles.

import { base } from "$app/paths";
import { FileConflict, type FileDoc, type FileMeta, getFile, putFile } from "$lib/backend/client";
import { firstFile } from "$lib/backend/first-file";
import { askConfirm } from "$lib/confirm.svelte";
import { loadState, removeState, saveState } from "$lib/persistence";
import { canvas } from "$lib/stores/canvas.svelte";
import { type DocumentReplacement, editor } from "$lib/stores/document.svelte";
import { settings } from "$lib/stores/settings.svelte";
import { workspace } from "$lib/stores/workspace.svelte";

const CLIENT_ID = crypto.randomUUID();

/** Which file this browser was editing — so a reload comes back to it instead of detaching. */
const FILE_KEY = "file";

type SyncMsg = {
  clientId: string;
  ops?: unknown[];
  /** The whole document was replaced (an import, an undo, an edit made outside nib): re-fetch. */
  reload?: boolean;
  /** The file was renamed to this path. */
  moved?: string;
  /** The file was deleted. */
  gone?: boolean;
  notice?: string;
};

/** What the per-user channel (`/ws/me`) says: show a file (an MCP call), or the listing changed. */
type TabMsg = { type: "show"; path: string; name: string } | { type: "files" };

/** `path` under `/ws/`, e.g. `files/logos/mark.svg` or `me`. */
function wsUrl(path: string): string {
  if (settings.backendUrl) {
    // Cross-origin: the session cookie won't ride along, so the token has to.
    const u = new URL(settings.backendUrl);
    const proto = u.protocol === "https:" ? "wss:" : "ws:";
    const token = encodeURIComponent(settings.backendToken);
    return `${proto}//${u.host}${base}/ws/${path}?token=${token}`;
  }
  // Same-origin: the browser sends `nib_session` on the handshake. Keeping the token out of the
  // URL keeps it out of proxy access logs and browser history.
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${location.host}${base}/ws/${path}`;
}

function filePath(path: string): string {
  return path.split("/").map(encodeURIComponent).join("/");
}

function displayName(path: string): string {
  return path.split("/").pop() ?? path;
}

/** Resolves once no gesture is in flight, so a document is never swapped out from under a drag. */
function whenIdle(): Promise<void> {
  return new Promise((resolve) => {
    const check = () => (canvas.idle ? resolve() : requestAnimationFrame(check));
    check();
  });
}

const TABS_RETRY_MIN = 1_000;
const TABS_RETRY_MAX = 30_000;

class FileSync {
  #ws: WebSocket | null = null;
  status = $state<"disconnected" | "connecting" | "connected">("disconnected");
  /** The open file's path, or null when the canvas is a local copy. */
  path = $state<string | null>(null);
  /** Surfaced by the files panel — an import that couldn't reach the file must not be silent. */
  error = $state<string | null>(null);

  /**
   * The document generation this client last saw, echoed back as `If-Match` on the next import.
   *
   * Only whole-document replacements move it. Ops don't, deliberately: one authoritative session
   * applies them in order and broadcasts them, so every client converges — counting them here
   * would make this stale the moment anyone drew anything and turn the guard into noise.
   */
  #generation: string | null = null;

  /** Bumped when the file list changed under this tab, so the panel re-lists. */
  listVersion = $state(0);
  #tabs: WebSocket | null = null;
  #tabsRetry = TABS_RETRY_MIN;
  /** The open in flight: the most recent request wins, and a repeat of it shares it. */
  #inflight: { path: string; done: Promise<void> } | null = null;

  /**
   * Hold this tab's per-user channel (`/ws/me`) for the life of the page. It's how an MCP call
   * puts a file on this screen ("open the logo we just made in nib"), and how a file appearing or
   * vanishing reaches the list. Reconnects with backoff, since the backend restarting must not
   * leave a tab deaf to it for good.
   */
  listen(): void {
    if (this.#tabs) return;
    const ws = new WebSocket(wsUrl("me"));
    this.#tabs = ws;
    ws.addEventListener("open", () => {
      this.#tabsRetry = TABS_RETRY_MIN;
    });
    ws.addEventListener("message", (e) => {
      let msg: TabMsg;
      try {
        msg = JSON.parse(e.data);
      } catch {
        return;
      }
      if (msg.type === "show") void this.#show(msg.path, msg.name);
      else if (msg.type === "files") this.listVersion++;
    });
    ws.addEventListener("close", () => {
      this.#tabs = null;
      setTimeout(() => this.listen(), this.#tabsRetry);
      this.#tabsRetry = Math.min(this.#tabsRetry * 2, TABS_RETRY_MAX);
    });
  }

  /**
   * Switch to the file an MCP call asked for. Immediate — the human asked for it, in words, a
   * moment ago — except that it waits out a drag, and a local drawing with unsaved changes asks
   * first: it isn't a file, so nothing else holds those changes.
   */
  async #show(path: string, name: string): Promise<void> {
    this.listVersion++;
    await whenIdle();
    if (this.path === path && this.status === "connected") {
      workspace.notice = `“${name}” is on screen`;
      return;
    }
    if (this.path === null && editor.dirty) {
      const ok = await askConfirm({
        title: `open “${name}”?`,
        body: "your MCP session asked to show it; the unsaved changes in this drawing are discarded.",
        confirmLabel: "discard",
        danger: true,
      });
      if (!ok) return;
    }
    try {
      await this.open(path);
      workspace.notice = `opened “${name}” for your MCP session`;
    } catch (e) {
      this.error = `couldn't open “${name}”: ${e instanceof Error ? e.message : String(e)}`;
    }
  }

  /** Put a document fetched from the server on the canvas. Never through `importDocument`: this
   *  came *from* the file, so announcing it as an import would push it straight back. */
  #adopt(doc: FileDoc): void {
    this.#generation = doc.generation;
    editor.loadModel(JSON.parse(doc.model), displayName(doc.path));
    if (doc.notice) workspace.notice = doc.notice;
  }

  /**
   * Open a file: load the server's model, then attach.
   *
   * The model, not the SVG — it carries the node uids every client and the LLM address, so loading
   * it is what keeps identity shared.
   */
  open(path: string): Promise<void> {
    // Clicking the file that's open isn't a reload: reconnecting would drop the socket that hears
    // where the file goes next, so a rename right after the click would strand the canvas.
    if (path === this.path && this.status !== "disconnected") return Promise.resolve();
    if (this.#inflight?.path === path) return this.#inflight.done;
    const done = this.#load(path).finally(() => {
      if (this.#inflight?.done === done) this.#inflight = null;
    });
    this.#inflight = { path, done };
    return done;
  }

  async #load(path: string): Promise<void> {
    const doc = await getFile(path);
    await editor.ready; // until then a model loads into nothing
    // The latest request wins: a `show` arriving while a reload restores the previous file must
    // not be overwritten when the slower fetch lands.
    if (this.#inflight?.path !== path) return;
    this.#adopt(doc);
    this.connect(doc.path);
  }

  /**
   * Put a file on the canvas as the page loads: the one the URL names (`?file=`, how the Vite
   * plugin links straight to one), else `firstFile`'s.
   *
   * The server's copy wins, deliberately: it's what every other client and the LLM are working
   * from, and a local copy that drifted while detached is exactly what must not be pushed over it.
   */
  async restore(files: readonly FileMeta[]): Promise<void> {
    const url = new URL(location.href);
    const asked = url.searchParams.get("file");
    if (asked !== null) {
      url.searchParams.delete("file");
      history.replaceState(history.state, "", url);
    }
    await editor.ready; // the last session is back, so an empty canvas is really empty
    if (this.path !== null || this.#inflight) return; // a `show` or a click got here first
    if (asked !== null && !files.some((f) => f.path === asked)) {
      this.error = `no file named ${asked}`;
      removeState(FILE_KEY);
      return;
    }
    const path = asked ?? firstFile(files, loadState<string>(FILE_KEY), editor.hasDocument);
    if (path === null) {
      removeState(FILE_KEY);
      return;
    }
    try {
      await this.open(path);
    } catch {
      removeState(FILE_KEY); // gone, or unreachable — start detached rather than pretend
    }
  }

  connect(path: string): void {
    this.disconnect();
    this.path = path;
    saveState(FILE_KEY, path);
    this.status = "connecting";
    const ws = new WebSocket(wsUrl(`files/${filePath(path)}`));
    this.#ws = ws;

    ws.addEventListener("open", () => {
      if (this.#ws !== ws) return;
      this.status = "connected";
      // Stream each committed op-batch to the backend, which writes + broadcasts it.
      editor.setSyncSink((ops) => this.#send({ clientId: CLIENT_ID, ops }));
      // …catch whole-document swaps, which ops can't carry…
      editor.setReplaceSink((r) => void this.#onReplace(r));
      // …and step the file's history on the server, where every client shares it.
      editor.setHistorySink((step) => this.#send({ clientId: CLIENT_ID, history: step }));
    });
    ws.addEventListener("message", (e) => {
      let msg: SyncMsg;
      try {
        msg = JSON.parse(e.data);
      } catch {
        return;
      }
      if (msg.notice) workspace.notice = msg.notice;
      if (msg.gone) {
        this.#gone(this.path ?? path); // `path` is the name it was opened under; it may have moved
        return;
      }
      if (msg.moved) {
        this.#moved(msg.moved);
        return;
      }
      if (msg.reload) {
        void this.#reload();
        return;
      }
      if (msg.clientId === CLIENT_ID || !msg.ops?.length) return; // our own echo
      editor.applyRemote(msg.ops);
    });
    const drop = () => {
      if (this.#ws === ws) {
        this.status = "disconnected";
        this.#unhook();
      }
    };
    ws.addEventListener("close", drop);
    ws.addEventListener("error", drop);
  }

  /** The file was renamed (here, in another tab, or by the LLM): follow it. The socket stays —
   *  the server keys the session by the file, not by the name it was opened under. */
  #moved(to: string): void {
    this.path = to;
    saveState(FILE_KEY, to);
    editor.fileName = displayName(to);
    this.listVersion++;
  }

  /** The file was deleted. Keep the drawing on screen as a local copy rather than blanking it. */
  #gone(path: string): void {
    this.disconnect();
    this.listVersion++;
    workspace.notice = `${path} was deleted — what's on screen is now a local copy`;
  }

  /** The document was replaced wholesale while a file was open. */
  async #onReplace(r: DocumentReplacement): Promise<void> {
    const path = this.path;
    if (path === null) return;
    // Starting a blank document means you've left the file behind — detaching is what stops
    // subsequent edits streaming into a file that no longer matches the canvas.
    if (r.kind === "new") {
      this.disconnect();
      return;
    }
    try {
      // Adopt the server's parse: it mints the node uids every client (and the LLM) addresses, so
      // loading its model is what keeps identity shared. Skipping this is how ops start referring
      // to nodes the backend has never heard of.
      const doc = await putFile(path, r.svg, this.#generation ?? undefined);
      if (this.path === path) this.#adopt(doc);
      this.error = null;
    } catch (e) {
      if (e instanceof FileConflict) {
        // Someone else replaced the document. The import is refused rather than landing on top of
        // work this client never saw — so stay attached, put the file's current document back on
        // the canvas, and say what happened. Detaching here would be the harsher answer to the
        // safer failure: nothing was lost, and the next import from the refreshed state succeeds.
        this.error = `${e.message}. The canvas has been put back to the file's current document; import again if you still want to replace it.`;
        await this.#reload().catch(() => {});
        return;
      }
      // Anything else means the file did NOT receive the import, so the canvas and the file have
      // diverged — stop streaming edits into it.
      this.error = `import into ${path} failed: ${e instanceof Error ? e.message : String(e)}`;
      this.disconnect();
    }
  }

  /** Re-fetch the open file and load its model (after an import, an undo, an outside edit). */
  async #reload(): Promise<void> {
    const path = this.path;
    if (path === null) return;
    await whenIdle();
    const doc = await getFile(path);
    if (this.path === path) this.#adopt(doc);
  }

  #send(msg: { clientId: string; ops?: unknown[]; history?: "undo" | "redo" }): void {
    if (this.#ws?.readyState !== WebSocket.OPEN) return;
    this.#ws.send(JSON.stringify(msg));
    // The server writes what it receives to the file, so nothing here is unsaved any more.
    editor.dirty = false;
  }

  #unhook(): void {
    editor.setSyncSink(null);
    editor.setReplaceSink(null);
    editor.setHistorySink(null);
  }

  disconnect(): void {
    this.#generation = null;
    this.#unhook();
    this.#ws?.close();
    this.#ws = null;
    this.path = null;
    this.status = "disconnected";
    // Forget it too: New detaches on purpose, and a reload that re-opened the file you had just
    // left would undo that decision for you.
    removeState(FILE_KEY);
  }
}

export const sync = new FileSync();
