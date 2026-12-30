# Frontend

SvelteKit (Svelte 5 runes) + Vite, pure SPA (`adapter-static`, `ssr = false`,
output to `dist/`). Consumes halo-design tokens via `src/lib/styles/halo.css`
(adopted from the canonical file, with one deliberate deviation — `data-theme`
instead of a media query; see Notes); `--halo-*` vars in scoped `<style>`
blocks. See the `nib-design` skill for the brand delta.

## Structure

```
src/lib/core/       thin wrapper around the nib-core WASM engine (one-time init +
                    the Editor handle); the authoritative model/ops/geometry/undo
                    live in the Rust core (../core), not here
src/lib/model/      client view helpers over the WASM data contract: types (the TS
                    shape of the core's JSON), geometry math, pathToD +
                    nearestOnSubpath (render + hit-test), STYLE_KEYS, and safe (the
                    attribute filter for maps the canvas spreads onto live DOM)
src/lib/snap/       client snapping over the doc mirror (nearest anchor, close-loop, grid)
src/lib/text/       finding font bytes for "convert to outlines" (Local Font Access →
                    picked file, cached in IndexedDB) + the flow the UI calls; the
                    shaping itself is in the Rust core
src/lib/canvas/     gesture statechart (XState) — idle / panning / dragging
src/lib/tools/      pluggable tools, registered in index.ts (select · pen · text · eyedropper ·
                    circle/rect/line/polygon/star · rotate · tilt · add/delete node), plus
                    hit-testing, the transform box (BoxFrame) and smart guides
src/lib/workspace/  File System Access API wrappers + fallbacks; folder handles in IndexedDB
src/lib/persistence/ the localStorage adapter the stores rehydrate from, + the IndexedDB helper
src/lib/stores/     rune stores: document (a facade over the WASM Editor), canvas (wraps the
                    gesture machine), viewport, tool, workspace, interaction, settings
src/lib/backend/    connected mode only (VITE_NIB_BACKEND), reached by dynamic import: the
                    REST client, FileSync (the open file's socket + the tab channel),
                    first-file (which file a page opens by itself), account
src/lib/menu.svelte.ts, confirm.svelte.ts
                    the one context menu (openMenu) and askConfirm, both rendered at the root
src/lib/components/ EditorCanvas, Overlay, ToolRail, TopBar (+ BackdropSwitch, FileLink),
                    SidePanel (the navigator: Layers · files as tabs — FileList for a local
                    folder, FilesPanel when connected), Inspector (the subject panel),
                    SourceView, CommandPalette; Modal and the dialogs on it (Import, Settings,
                    AccountSettings, Confirm); ContextMenu, Popover; controls
                    (ColorInput, PaintInput, Switch); Wordmark
src/routes/         +layout (tokens + global control base), +page (composition root + keys)
e2e/                Playwright smoke (Chromium full; WebKit + Firefox the @cross subset)
```

## Validation

Run `yarn validate` after changes — `svelte-check` (typecheck) + `biome check` (lint, format,
import order; `@anarkisti/biome-config/svelte`).

- `yarn dev` — dev server (:5173)
- `yarn lint` / `yarn lint:fix`
- `yarn typecheck` (svelte-check), `yarn test` (vitest), `yarn test:e2e` (Playwright, needs a
  build)
- `yarn build` — production build to `dist/`

Use yarn (the repo-vendored release). Unit tests cover the client-side helpers (snap, guides,
the transform box, font lookup); the engine's tests are `cargo test` in `../core`, and behaviour
in the real app is the e2e suite's job.

## Notes

- File System Access picker types aren't in this TS lib version — augmented in
  `src/lib/workspace/file-system-access.d.ts`.
- **Theme is `data-theme`-driven, not a media query** (so light/dark/auto can be
  chosen — see `stores/settings.svelte.ts` + `SettingsDialog`). `halo.css` is
  light-first (`:root`) + `[data-theme='dark']`; the root `+layout` resolves the
  mode to a concrete `data-theme` on `<html>` (re-resolving `auto` on system
  flips), and an inline script in `app.html` does the same pre-paint (no flash).
  The artwork's preview surface is the document's own backdrop (`BackdropSwitch` in the
  header) — absolute colours, orthogonal to the UI theme.
- EditorCanvas renders the whole document **declaratively** from the core's render tree
  (`editor.renderTree()`, re-fetched on source change + `treeVersion` bump): one recursive
  snippet, one `g.artwork`. Editable shapes (imported _and_ drawn) draw as `<path>` from the
  model (live geometry by `uid`, true document z-order); a `<g booleanOp>` node paints its
  computed result (from `booleanResults`, keyed by uid) instead of its operands; opaque
  elements (`<g>`/`<text>`/`<image>`/`<defs>`/…) render verbatim via `<svelte:element>`.
