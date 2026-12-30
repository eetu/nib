// App-level display preferences as a shared rune store — the Svelte equivalent
// of a jotai atom: import `settings` anywhere and read/write it directly, no
// prop-drilling. Holds the theme and the backend to talk to; tool
// prefs (snap/grid) live in `tool.svelte.ts`, the document session — including
// the backdrop the artwork is seen against — in `document.svelte.ts`.
//
// `themeMode` is the chosen preference; the *resolved* effective theme
// ('light'|'dark') is applied as `data-theme` on <html> by the root layout (and
// pre-paint by the inline shell script in app.html) so the halo tokens key off
// it.
//
// Persistence is explicit in the setters: a module-level rune store has no
// component/effect context to run an $effect in.

export type ThemeMode = "auto" | "light" | "dark";

const THEME_KEY = "nib:theme";
const BACKEND_URL_KEY = "nib:backendUrl";
const BACKEND_TOKEN_KEY = "nib:backendToken";

function read(key: string): string | null {
  return typeof localStorage !== "undefined" ? localStorage.getItem(key) : null;
}

function initialMode(): ThemeMode {
  const v = read(THEME_KEY);
  return v === "light" || v === "dark" || v === "auto" ? v : "auto";
}

export const settings = $state<{
  themeMode: ThemeMode;
  /** Backend base URL for connected mode; "" = same origin (dev proxy / backend-embedded build). */
  backendUrl: string;
  /** The user's bearer token, mirrored from `/api/me` after sign-in — used for a cross-origin
   *  backend and pasted into an MCP client. Same-origin, the session cookie authenticates instead,
   *  so this being empty (signed out, or a fresh browser) is normal. */
  backendToken: string;
}>({
  themeMode: initialMode(),
  backendUrl: read(BACKEND_URL_KEY) ?? "",
  backendToken: read(BACKEND_TOKEN_KEY) ?? "",
});

function persist(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* storage unavailable — non-fatal */
  }
}

export function setThemeMode(mode: ThemeMode) {
  settings.themeMode = mode;
  persist(THEME_KEY, mode);
}

export function setBackendUrl(url: string) {
  settings.backendUrl = url.trim();
  persist(BACKEND_URL_KEY, settings.backendUrl);
}

export function setBackendToken(token: string) {
  settings.backendToken = token.trim();
  persist(BACKEND_TOKEN_KEY, settings.backendToken);
}
