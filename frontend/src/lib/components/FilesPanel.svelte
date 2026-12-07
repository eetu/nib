<script lang="ts">
  // Connected-mode files (only mounted when the BACKEND flag is on): the SVGs in the folder nib is
  // editing — a local `nib serve` folder, or the user's own on the deployed server. Opens one
  // (loading it + attaching the live-sync socket), creates, renames and deletes them.
  import { onMount } from "svelte";

  import { account } from "$lib/backend/account.svelte";
  import { createFile, deleteFile, type FileMeta, listFiles, moveFile } from "$lib/backend/client";
  import { sync } from "$lib/backend/sync.svelte";
  import { askConfirm } from "$lib/confirm.svelte";
  import { openMenu } from "$lib/menu.svelte";

  let files = $state<FileMeta[]>([]);
  let error = $state<string | null>(null);

  function fail(e: unknown) {
    error = e instanceof Error ? e.message : String(e);
  }

  async function refresh() {
    error = null;
    try {
      files = await listFiles();
    } catch (e) {
      fail(e);
    }
  }

  // `/api/me` carries the first listing, and — being session-authenticated — it's what bounces an
  // unauthenticated visitor to the login.
  onMount(async () => {
    await account.load();
    if (account.me) files = account.me.files;
    else if (account.error) error = account.error;
  });

  // Files appear and vanish behind this panel's back (the LLM, another tab, an edit on disk).
  let listedVersion = sync.listVersion;
  $effect(() => {
    if (sync.listVersion === listedVersion) return;
    listedVersion = sync.listVersion;
    void refresh();
  });

  // Loading-then-attaching lives in the sync store, not here: a reload has to do exactly the same
  // thing with no panel mounted, and two copies of it are two chances to drift.
  async function open(path: string) {
    error = null;
    try {
      await sync.open(path);
    } catch (e) {
      fail(e);
    }
  }

  /** What was typed, as a file path: trimmed, leading slashes dropped, `.svg` added if missing. */
  function asPath(typed: string): string {
    const p = typed.trim().replace(/^\/+/, "");
    return !p || /\.svg$/i.test(p) ? p : `${p}.svg`;
  }

  // --- inline edits ----------------------------------------------------------
  // One input at a time: a new file's path, or a rename of an existing one. Same shape as the
  // LAYERS rows — Enter or blur commits, Escape abandons.
  let editing = $state<{ from: string | null; value: string } | null>(null);

  function startNew() {
    editing = { from: null, value: "untitled.svg" };
  }

  function startRename(f: FileMeta) {
    editing = { from: f.path, value: f.path };
  }

  async function commit() {
    const e = editing;
    if (!e) return;
    editing = null;
    const path = asPath(e.value);
    if (!path || path === e.from) return; // nothing to do — don't spend a request
    error = null;
    try {
      if (e.from === null) {
        const made = await createFile(path);
        await refresh();
        await open(made.path);
      } else {
        // The open canvas follows on its own: the server tells its socket where the file went.
        await moveFile(e.from, path);
        await refresh();
      }
    } catch (err) {
      fail(err);
    }
  }

  async function remove(f: FileMeta) {
    const ok = await askConfirm({
      title: `delete ${f.path}?`,
      body: "it moves to .nib/trash in the folder, where it's kept for 30 days. undo can't bring it back.",
      confirmLabel: "delete",
      danger: true,
    });
    if (!ok) return;
    error = null;
    try {
      await deleteFile(f.path);
      await refresh();
    } catch (e) {
      fail(e);
    }
  }

  /** The verbs for one file row. */
  function fileMenu(e: MouseEvent, f: FileMeta) {
    openMenu(e, f.path, [
      { label: "open", run: () => void open(f.path) },
      { label: "rename", run: () => startRename(f) },
      { label: "delete", danger: true, run: () => void remove(f) },
    ]);
  }

  function autofocus(node: HTMLInputElement) {
    // Select the name, not the folder or the extension — that's the part a rename usually changes.
    const v = node.value;
    const start = v.lastIndexOf("/") + 1;
    const end = /\.svg$/i.test(v) ? v.length - 4 : v.length;
    node.focus();
    node.setSelectionRange(start, end);
  }

  function folderName(root: string): string {
    return root.split(/[\\/]/).filter(Boolean).at(-1) ?? root;
  }

  function folderOf(path: string): string {
    const i = path.lastIndexOf("/");
    return i < 0 ? "" : path.slice(0, i + 1);
  }
</script>

{#snippet input()}
  {#if editing}
    <input
      class="edit"
      bind:value={editing.value}
      use:autofocus
      spellcheck="false"
      onblur={commit}
      onkeydown={(e) => {
        if (e.key === "Enter") void commit();
        else if (e.key === "Escape") editing = null;
      }}
    />
  {/if}
{/snippet}

<aside class="files">
  {#if account.me?.root}
    <div class="root" title={account.me.root}>{folderName(account.me.root)}</div>
  {/if}
  {#if error}
    <p class="err">{error}</p>
  {/if}
  {#if sync.error}
    <p class="err">{sync.error}</p>
  {/if}
  <ul class="list">
    {#if editing && editing.from === null}
      <li>{@render input()}</li>
    {/if}
    {#each files as f (f.path)}
      <li>
        {#if editing?.from === f.path}
          {@render input()}
        {:else}
          <button
            class="row"
            class:active={sync.path === f.path}
            onclick={() => open(f.path)}
            ondblclick={() => startRename(f)}
            oncontextmenu={(e) => fileMenu(e, f)}
            title="{f.path}\nclick to open · double-click to rename · right-click for more"
          >
            <span class="dir">{folderOf(f.path)}</span>{f.name}
          </button>
        {/if}
      </li>
    {/each}
    {#if files.length === 0 && !error && !editing}
      <li class="empty">no svg files here yet</li>
    {/if}
  </ul>
  <div class="actions">
    <button onclick={startNew}>new</button>
    <button onclick={refresh}>refresh</button>
  </div>
</aside>

<style>
  /* Tab content — the panel around it owns the column, the background and the border. */
  .files {
    display: flex;
    flex: 1;
    min-height: 0;
    flex-direction: column;
    padding: 8px;
    gap: 6px;
  }

  .root {
    overflow: hidden;
    padding: 0 8px;
    color: var(--halo-text-muted);
    font-family: var(--halo-font-heading);
    font-size: 11px;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
    flex: 1;
    min-height: 0;
  }

  .row {
    width: 100%;
    overflow: hidden;
    padding: 5px 8px;
    border: none;
    border-radius: var(--halo-radius);
    background: transparent;
    color: var(--halo-text-main);
    font-size: 13px;
    text-align: left;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .row:hover {
    background: var(--halo-bg-main);
  }

  .row.active {
    background: var(--halo-accent-soft);
    color: var(--halo-accent);
  }

  .dir {
    color: var(--halo-text-muted);
  }

  .edit {
    width: 100%;
    margin: 1px 0;
    font-size: 13px;
  }

  .empty {
    padding: 6px 8px;
    color: var(--halo-text-muted);
    font-size: 12px;
    font-style: italic;
  }

  .err {
    margin: 0;
    color: var(--halo-error);
    font-size: 12px;
  }

  .actions {
    display: flex;
    gap: 6px;
  }

  .actions button {
    flex: 1;
    height: 28px;
    border: 1px solid var(--halo-border);
    border-radius: var(--halo-radius);
    background: var(--halo-bg-main);
    color: var(--halo-text-main);
    font-size: 12px;
  }

  .actions button:hover {
    border-color: var(--halo-accent);
    color: var(--halo-accent);
  }
</style>
