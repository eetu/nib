// The nib backend REST client (connected mode). Only imported behind the `BACKEND` flag. The base
// URL defaults to same-origin (the backend-served build, or a local `nib serve`), or an explicit
// `settings.backendUrl`.
//
// Two credentials, by design. Same-origin the browser sends the `nib_session` cookie the OIDC
// login set, and that's what authorizes the account endpoints. A bearer token is sent too when one
// is configured, which is how a *cross-origin* SPA (an explicit `backendUrl`) authenticates, since
// the production server serves no CORS credentials. A local nib needs neither.

import { base } from "$app/paths";
import { settings } from "$lib/stores/settings.svelte";

/** A file in the folder: `path` (relative, forward slashes) is its identity. */
export type FileMeta = { path: string; name: string; modified: string };

// `model` is the native document-model JSON (the source of truth); `svg` its canonical export.
export type FileDoc = {
  path: string;
  name: string;
  model: string;
  svg: string;
  /** Names the last wholesale replacement of the document. Echoed back as `If-Match` on the next
   *  import, so one that would land on top of a replacement this client never saw is refused
   *  rather than silently winning. */
  generation: string;
  /** How it opened, when that's worth saying (the file changed outside nib, say). */
  notice?: string;
};

/** A `PUT` refused because the file moved on — the server's message says where it is. */
export class FileConflict extends Error {}

/** Identity + the personal bearer token, from `/api/me` (session-authenticated). */
export type Me = {
  id: number;
  name: string;
  email: string | null;
  /** The first characters of your bearer token — enough to tell which one a client is configured
   *  with, useless as a credential. The token itself is only stored hashed, so the server cannot
   *  hand it back: rotating is the one moment it exists outside you. */
  tokenHint: string;
  /** A local `nib serve`: no accounts or tokens, one folder. */
  local: boolean;
  /** The folder a local nib edits. */
  root?: string;
  /** A local nib's MCP endpoint. */
  mcp?: string;
  files: FileMeta[];
};

function apiBase(): string {
  return settings.backendUrl || base; // "" → same-origin (respecting the Pages base path)
}

function authHeaders(extra?: Record<string, string>): Record<string, string> {
  const auth: Record<string, string> = settings.backendToken
    ? { Authorization: `Bearer ${settings.backendToken}` }
    : {};
  return { ...auth, ...(extra ?? {}) };
}

/** A file path as a URL path: each segment encoded, the slashes kept. */
function filePath(path: string): string {
  return path.split("/").map(encodeURIComponent).join("/");
}

/** Bounce to the OIDC login and come back where we were. */
export function signIn(): void {
  const here = location.pathname + location.search + location.hash;
  location.assign(`${apiBase()}/auth/login?next=${encodeURIComponent(here)}`);
}

async function failure(res: Response, what: string): Promise<Error> {
  // A 401 means "not signed in", not "broken" — send them through the login flow. Anything else
  // is a real failure and must surface as one, or a down backend becomes a redirect loop.
  if (res.status === 401) {
    signIn();
    return new Error("not signed in");
  }
  const text = await res.text().catch(() => "");
  return new Error(text || `${what}: ${res.status}`);
}

async function json<T>(res: Response, what: string): Promise<T> {
  if (!res.ok) throw await failure(res, what);
  return res.json() as Promise<T>;
}

/** Who am I, my token, and my files — one call on connect. Session cookie only. */
export async function me(): Promise<Me> {
  return json(await fetch(`${apiBase()}/api/me`, { headers: authHeaders() }), "me");
}

/** Mint a replacement bearer token. Invalidates the previous one immediately. */
export async function rotateToken(): Promise<string> {
  const { token } = await json<{ token: string }>(
    await fetch(`${apiBase()}/api/token/rotate`, { method: "POST", headers: authHeaders() }),
    "rotate token",
  );
  return token;
}

/** Drop the session cookie. The bearer token survives, so a configured MCP client keeps working. */
export async function signOut(): Promise<void> {
  await fetch(`${apiBase()}/auth/logout`, { method: "POST", headers: authHeaders() });
  location.assign(`${apiBase()}/auth/login?next=/`);
}

export async function listFiles(): Promise<FileMeta[]> {
  return json(await fetch(`${apiBase()}/api/files`, { headers: authHeaders() }), "list files");
}

export async function getFile(path: string): Promise<FileDoc> {
  return json(
    await fetch(`${apiBase()}/api/files/${filePath(path)}`, { headers: authHeaders() }),
    "open file",
  );
}

/** Create a file (blank unless `svg` is given). Refused when the path exists. */
export async function createFile(path: string, svg?: string): Promise<FileMeta> {
  return json(
    await fetch(`${apiBase()}/api/files`, {
      method: "POST",
      headers: authHeaders({ "Content-Type": "application/json" }),
      body: JSON.stringify({ path, svg }),
    }),
    "create file",
  );
}

/**
 * Replace a file's document, returning it as the server now holds it.
 *
 * `generation` is the one the caller believes it is replacing; the server refuses (409) if the
 * file has moved on since. Omitting it forces the write, which is what a deliberate overwrite
 * looks like — so it is never omitted by accident here.
 */
export async function putFile(path: string, svg: string, generation?: string): Promise<FileDoc> {
  const headers = authHeaders({ "Content-Type": "image/svg+xml" });
  if (generation !== undefined) headers["If-Match"] = generation;
  const res = await fetch(`${apiBase()}/api/files/${filePath(path)}`, {
    method: "PUT",
    headers,
    body: svg,
  });
  if (res.status === 409) throw new FileConflict((await res.text()) || "the file moved on");
  return json(res, "save file");
}

/** Rename or move a file. PATCH, not PUT — PUT replaces the *document*. */
export async function moveFile(path: string, to: string): Promise<FileMeta> {
  return json(
    await fetch(`${apiBase()}/api/files/${filePath(path)}`, {
      method: "PATCH",
      headers: authHeaders({ "Content-Type": "application/json" }),
      body: JSON.stringify({ to }),
    }),
    "rename file",
  );
}

/** Delete a file: it moves to the folder's `.nib/trash`. Not undoable — callers confirm first. */
export async function deleteFile(path: string): Promise<void> {
  const res = await fetch(`${apiBase()}/api/files/${filePath(path)}`, {
    method: "DELETE",
    headers: authHeaders(),
  });
  if (!res.ok) throw await failure(res, "delete file");
}
