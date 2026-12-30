# @anarkisti/nib

**▶ [Live demo](https://eetu.github.io/nib/)**

[nib](https://github.com/eetu/nib) is a direct-manipulation SVG editor. This package runs it on a
folder of SVGs in your project. You edit in the browser, a model can draw in the same files through
MCP, and each of you sees the other's changes as they happen.

You need Node 22 or later, on macOS or Linux. The interface may change between 0.x versions.

## Connect a model

Register `nib mcp` with the folder, in the project, so that everyone who clones it gets the server:

```sh
claude mcp add --transport stdio --scope project nib -- npx -y @anarkisti/nib mcp src/lib/icons
```

For another MCP client, the same entry in `.mcp.json` form is:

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

Then ask for a drawing, such as _"draw a magnifier icon in search.svg and show it to me"_. The model
can read the drawing as text or as a rendered image, use the editor's drawing tools and undo
history, and put a file on your screen.

`nib mcp` uses the nib that is already serving the folder, whichever port it has. If none is
running, it serves the folder itself for the session, at `http://127.0.0.1:3062/` or at the port it
logs.

You can also register a running nib by its address. That reaches whichever folder's nib has the
port, and the model can check which one with `list_files`:

```sh
claude mcp add --transport http nib-local http://127.0.0.1:3062/mcp
```

## Open the editor with Vite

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

`vite dev` then serves the editor at `/__nib/`, and `/__nib/?file=logos/mark.svg` opens that file.
It answers only on your machine, also when `vite --host` serves the rest to your network. MCP is on
nib's own port, which `vite dev` prints.

| Option | Default       | What                                               |
| ------ | ------------- | -------------------------------------------------- |
| `root` | the Vite root | the folder of SVGs, relative to the Vite root      |
| `port` | `3062`        | nib's port, for MCP; when taken, nib picks another |
| `open` | `false`       | open the editor when the dev server starts         |

## Open the editor without Vite

```sh
npx @anarkisti/nib serve src/lib/icons
```

Pass `--port <n>` for another port. Only one server runs per folder, so a second `nib serve` there
reports the running one and exits. `npm install -g @anarkisti/nib` puts `nib` on your path.

## The `.nib/` folder

nib keeps what an SVG can't hold, such as live booleans and the backdrop, in `.nib/models/` beside
the files. That data is valid only while the SVG is unchanged. After an edit made outside nib, such
as a merge or a formatter, nib starts again from the SVG.

`.nib/.gitignore` keeps the folder out of git. It also holds deleted and replaced files, in
`.nib/trash/` for 30 days.

## Platforms

Binaries are included for macOS (arm64, x64) and Linux (arm64, x64), and npm installs only the one
for your platform. Elsewhere, build `nib-backend` with `cargo build --release -p nib-backend` and
point `NIB_BINARY` at it.
