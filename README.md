# nib

> mightier than the prose.

<p align="center">
  <a href="https://eetu.github.io/nib/"><strong>▶ Live demo</strong></a>
</p>

<p align="center">
  <a href="https://eetu.github.io/nib/">
    <img src="docs/hero.png" width="820"
         alt="nib editing an SVG path: a selected bezier node with its control handles extended, tool rail and inspector around a dark canvas" />
  </a>
</p>

A direct-manipulation **SVG editor** for drawing alongside an LLM. Models are good at roughing
out an SVG and hopeless at fine-tuning one by prose: "nudge that node left, close the loop"
doesn't work in words. In nib you grab the actual anchors and handles. With `nib serve`, the
model draws in the same document over MCP while you watch, and you take over where words stop
working.

It runs three ways:

| | |
| --- | --- |
| [**Live demo**](https://eetu.github.io/nib/) | the editor alone, in the browser: open a file or a folder, save back |
| **`nib serve <dir>`** | on a folder of your own, with an MCP server for a model to draw through |
| **Self-hosted** | a container with sign-in, a folder per user, and the same MCP server |

## Editing

- **Nodes**: drag anchors and bezier handles; double-click a shape to edit its nodes, and an
  anchor to toggle corner/smooth. Add and delete nodes; close a loop by snapping an endpoint
  onto its start.
- **Objects**: move, scale and rotate from the selection box (it stays turned with the shape),
  rotate about a pivot you place, tilt, flip, align and distribute. Snapping to the grid, to
  points and to smart guides.
- **Drawing**: pen (resume any open path from either end), text, circle, rectangle (rounded),
  line, polygon, star.
- **Path craft**: union, subtract, intersect and exclude, either baked or *live* (the operands
  stay editable); compound paths; simplify; outline stroke; offset.
- **Style**: fill and stroke as solid colours or linear/radial gradients, stroke caps, joins and
  dashes, opacity, drop shadow, an eyedropper.
- **Structure**: a layers tree of nested groups (drag to reorder or regroup, show/hide, lock) and
  reusable components (`<use>` instances that follow their source).
- **Text**: edit a label in place; convert it to outlines, shaped in-engine from your installed
  fonts or a picked font file.
- **Files**: paste, drop or open an SVG, or a whole folder (Chromium); edit the source directly;
  save in place or download; revert to the saved file. The header sets the backdrop the drawing
  is judged on.

The editor starts in *advanced*; *basic* trims it to touch-up tools (Settings). Saving writes
clean SVG: one element per line, and a rectangle you only moved stays a `<rect>`.

## Shortcuts

| | |
| --- | --- |
| Tools | `V` select · `P` pen · `T` text · `I` eyedropper · `C` `R` `L` `G` `S` circle, rectangle, line, polygon, star · `E` rotate about a pivot · `K` tilt · `A` add node · `D` delete node |
| Commands | `⌘K` palette · `⌘Z` / `⇧⌘Z` undo/redo · `⌘C` `⌘X` `⌘V` `⌘D` copy, cut, paste, duplicate · `⌘A` select all |
| Arrange | `⌘G` / `⇧⌘G` group/ungroup · `⌘]` `⌘[` forward/backward (with `⇧`, to front/back) · `⇧H` `⇧V` flip |
| Selection | arrows nudge (`⇧` ×10) · `Delete` removes · `Esc` steps out (finish the path, leave node edit, deselect) · `Enter` finishes a pen path |
| Dragging | `⇧` locks the axis, keeps the aspect, or turns in 15° steps · `⌘` skips snapping |
| View | `0` fit · pinch or `⌘`-scroll to zoom · scroll, `Space`-drag or middle-drag to pan |

`Ctrl` stands in for `⌘` off a Mac.

## With an LLM

`nib serve <dir>` runs the editor on a folder of SVGs. Every edit is written to the file as you
make it, an edit made on disk shows up on the canvas, and an MCP server at `/mcp` lets a model
draw in the same documents. In a Vite project, the [`@anarkisti/nib`](./npm) plugin starts it
with the dev server; [its README](./npm/README.md) has the setup.

```sh
npx @anarkisti/nib serve src/lib/icons
claude mcp add --transport http nib-local http://127.0.0.1:3062/mcp
```

The model gets cheap text reads (`get_document`, `find`), a rendered image when it needs to see
(`render_document`), the editor's whole op vocabulary (`apply_op`, `apply_ops`), drawing tools
(`draw_path`, `add_shape`, `add_text`, `set_style`, `set_gradient`, `boolean_op`, `group`,
`mirror`, …) and the file's shared undo history, and `show` puts a file on your screen. What an
SVG can't hold (stable ids, live booleans, the backdrop) is kept in `.nib/models/` beside the
files.

## Self-hosting

`ghcr.io/eetu/nib` (linux/arm64) serves the editor, the files API, live sync and MCP on port
3009, keeping its SQLite database and every user's folder under `/data`. Users sign in through
OpenID Connect; each gets a folder and a bearer token (Settings) for their MCP client.

| Variable | |
| --- | --- |
| `SESSION_KEY` | required: 128 hex characters (`openssl rand -hex 64`) |
| `OIDC_ISSUER`, `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET`, `OIDC_REDIRECT_URL` | all four or none; with none, nobody can sign in |
| `NIB_FILES` | the users' folders (default `files/` beside the database) |
| `NIB_FONT_DIR` | extra fonts for outlining and rendering text, on top of the bundled Liberation and DejaVu faces |

## Develop

Rust with `wasm-pack` and the `wasm32-unknown-unknown` target, Node, and
[just](https://github.com/casey/just); `bacon` for `just dev`; `binaryen` optionally, to shrink
the `.wasm`.

```sh
just dev            # backend (:4321) + editor (:5173), connected
just dev-frontend   # the editor alone, as the live demo runs
just validate       # typecheck + lint + format
just test           # core + frontend unit tests (test-backend for the server)
just test-e2e       # Playwright against a production build
just release X.Y.Z  # open the release pull request
```

The editing engine is a Rust crate (`core/`) compiled to WASM for the browser and linked natively
into the server (`backend/`); the SvelteKit app (`frontend/`) is the view over it.
[`CLAUDE.md`](./CLAUDE.md) has the architecture.

MIT licensed.
