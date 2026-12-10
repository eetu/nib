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
clean SVG: one element per line, in the file's own indentation. A path you didn't touch keeps its
path data as written and a rectangle you only moved stays a `<rect>`, so once a file is in that
shape, a recolour is a one-line diff.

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

`nib serve` runs the editor on a folder of SVGs on your machine. Every edit is written to the
file as you make it, an edit made on disk shows up on the canvas, and an MCP server lets a model
draw in the same documents. It ships on npm as
[`@anarkisti/nib`](https://www.npmjs.com/package/@anarkisti/nib), for macOS and Linux (arm64,
x64) on Node 22 or later.

### In a Vite project

```sh
npm install -D @anarkisti/nib
```

```ts
// vite.config.ts
import nib from "@anarkisti/nib/vite";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [nib({ root: "src/lib/icons" })],
});
```

`vite dev` then starts nib on that folder at `http://127.0.0.1:3062/` and prints its MCP address.
`/__nib` on the dev server redirects to the editor, and `/__nib?file=logos/mark.svg` opens that
file.

| Option | |
| --- | --- |
| `root` | the folder of SVGs, relative to the Vite root (default: the Vite root) |
| `port` | nib's port (default `3062`; when it's taken, nib picks another) |
| `open` | open the editor when the dev server starts (default `false`) |

### Without Vite

```sh
npx @anarkisti/nib serve src/lib/icons
```

and open `http://127.0.0.1:3062/`. `--port <n>` picks the port; `npm install -g @anarkisti/nib`
puts `nib` on your path. One server runs per folder: a second `nib serve` there reports the one
running and exits.

### Connect the model

Register `nib mcp` with the folder, in the project, so everyone who clones it gets it:

```sh
claude mcp add --transport stdio --scope project nib -- npx -y @anarkisti/nib mcp src/lib/icons
```

That writes `.mcp.json`:

```json
{
  "mcpServers": {
    "nib": {
      "type": "stdio",
      "command": "npx",
      "args": ["-y", "@anarkisti/nib", "mcp", "src/lib/icons"]
    }
  }
}
```

`nib mcp` talks to the nib already serving that folder (the Vite plugin's, a `nib serve`), on
whatever port it took, and serves the folder itself for the session when none is running, at
`http://127.0.0.1:3062/` or the port it logs. Because the config names a folder rather than a
port, it reaches the right files in every checkout.

A nib that's already running can also be registered by its address:
`claude mcp add --transport http nib-local http://127.0.0.1:3062/mcp`. That reaches whichever
folder's nib holds 3062, and `list_files` names the folder so the model can tell.

Then ask for a drawing, e.g. *"draw a magnifier icon in search.svg and show it to me"*.

The model gets cheap text reads (`get_document`, `find`), a rendered image when it needs to see
(`render_document`), the editor's whole op vocabulary (`apply_op`, `apply_ops`), drawing tools
(`draw_path`, `add_shape`, `add_text`, `set_style`, `set_gradient`, `boolean_op`, `group`,
`mirror`, …) and the file's shared undo history, and `show` puts a file on your screen.

What an SVG can't hold (stable ids, live booleans, the backdrop) is kept in `.nib/models/`, which
`.nib/.gitignore` keeps out of git: the model holds only while its SVG is unchanged, and an edit
made outside nib (a merge, a formatter) sends nib back to the SVG.

## Self-hosting

`ghcr.io/eetu/nib` (linux/arm64) serves the editor, the files API, live sync and MCP on port
3009, keeping its SQLite database and every user's folder under `/data`. Users sign in through
OpenID Connect; each gets a folder and a bearer token (Settings) for their MCP client:

```sh
claude mcp add --transport http nib https://nib.example.com/mcp --header "Authorization: Bearer <token>"
```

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
