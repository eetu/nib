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
                    nearestOnSubpath (render + hit-test), shapes (ellipse), STYLE_KEYS
src/lib/snap/       client snapping over the doc mirror (nearest anchor, close-loop, grid)
src/lib/text/       finding font bytes for "convert to outlines" (Local Font Access →
                    picked file, cached in IndexedDB) + the flow the UI calls; the
                    shaping itself is in the Rust core
src/lib/canvas/     gesture statechart (XState) — idle / panning / dragging
src/lib/tools/      pluggable editing tools + hit-testing (select / pen / circle / add / delete)
src/lib/workspace/  File System Access API wrappers + fallbacks
src/lib/stores/     rune stores: document (a facade over the WASM Editor), viewport, tool, workspace, interaction, settings (theme + interface level)
src/lib/backend/    connected mode only (VITE_NIB_BACKEND), reached by dynamic import: the
                    REST client, FileSync (the open file's socket + the tab channel), account
src/lib/components/ EditorCanvas, Overlay, ToolRail, SidePanel (the left navigator: layers ·
                    files, as tabs; FilesPanel/FileLink when connected), Layers, Inspector (the
                    right subject panel),
                    ColorInput, PaintInput, Switch, TopBar, SourceView, FileList,
                    ImportDialog, SettingsDialog, Wordmark
src/routes/         +layout (tokens + global control base), +page (composition root)
```

## Validation

Run `yarn validate` after changes — `svelte-check` (typecheck) + `biome check` (lint, format,
import order; `@anarkisti/biome-config/svelte`).

- `yarn dev` — dev server (:5173)
- `yarn lint` / `yarn lint:fix`
- `yarn typecheck` (svelte-check), `yarn test` (vitest, node/jsdom)
- `yarn build` — production build to `dist/`

Use yarn (the repo-vendored release). Unit tests cover the pure-TS core
(model / snap / edit geometry); component (browser) tests are Phase-0-deferred.

## Notes

- `svg-pathdata` v9: `new SVGPathData(d).toAbs().normalizeST().qtToC().aToC()`
  reduces any path to absolute M/L/H/V/C/Z before the walker builds anchor nodes.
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
  snippet, one `g.artwork`. Editable shapes (imported _and_ drawn — everything is a tree node
  now) draw as `<path>` from the model (live geometry by `uid`, true document z-order); a
  `<g booleanOp>` node paints its computed result (from `booleanResults`, keyed by uid) instead
  of its operands; opaque elements (`<g>`/`<text>`/`<image>`/`<defs>`/…) render verbatim via
  `<svelte:element>`. (The old imperative import + `livePaths[index]` mapping + the separate
  `g.drawn`/`g.booleans` groups + the flat `doc.layers` model are gone.)
