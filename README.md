# nib

**▶ [Live demo](https://eetu.github.io/nib/)**

> mightier than the prose.

<p align="center">
  <a href="https://eetu.github.io/nib/">
    <img src="docs/hero.png" width="820"
         alt="nib editing an SVG path: a selected bezier node with its control handles extended, tool rail and inspector around a dark canvas" />
  </a>
</p>

A direct-manipulation **SVG editor** for drawing alongside an LLM. Models are good at roughing out
an SVG and hopeless at fine-tuning one by prose, because "nudge that node left, close the loop"
doesn't work in words. In nib you grab the actual anchors and handles, and a model can draw in the
same document while you watch.

## Draw with a model

nib can run on a folder of SVGs in your project. You need macOS or Linux and Node 22 or later.
Register it with Claude Code:

```sh
claude mcp add --transport stdio --scope project nib -- npx -y @anarkisti/nib mcp src/lib/icons
```

Then ask for a drawing, such as *"draw a magnifier icon in search.svg and show it to me"*. The
editor is at `http://127.0.0.1:3062/` while the session runs. Your edits are saved to the file as
you make them, and the model's appear on your canvas.

The [package README](npm/README.md) covers the Vite plugin, running nib without a model, and other
MCP clients.

## Edit by hand

- Drag anchors and bezier handles, and close a loop by snapping one end onto the other.
- Draw with the pen, or start from text and basic shapes.
- Combine shapes with union, subtract, intersect and exclude, and keep the originals editable.
- Organise the drawing in a layers tree, with components that can be reused.
- Save clean SVG. A path you didn't touch keeps its data as written, so recolouring an icon is a
  one-line diff.

[Editing in nib](docs/editing.md) has the full list and the keyboard shortcuts.

The live demo is the editor without the model. It opens a file from your machine, or a whole folder
in Chromium browsers, and saves back to it.

## Host it for several people

The container image adds sign-in, and gives each user a folder and an MCP token.
[Self-hosting](docs/self-hosting.md) describes the setup.

## Develop

The editing engine is written in Rust and compiled to WebAssembly, so you need Rust with
`wasm-pack` and the `wasm32-unknown-unknown` target, as well as Node and
[just](https://github.com/casey/just). `just dev` also needs
[bacon](https://github.com/Canop/bacon).

```sh
just dev-frontend   # the editor alone, as the live demo runs
just dev            # backend (:4321) and editor (:5173), connected
just validate       # typecheck, lint and format
just test           # unit tests for the engine and the editor
just test-e2e       # browser tests on a production build
```

[CLAUDE.md](CLAUDE.md) describes the architecture and how to release.

MIT licensed.
