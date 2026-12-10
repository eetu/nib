# @anarkisti/nib

[nib](https://github.com/eetu/nib), a direct-manipulation SVG path editor, on a folder of SVGs:
the editor in any browser, saving to the files in place, and an MCP server through which a model
draws in the same documents while you watch.

0.x: the interface may change between minor versions.

## In a Vite project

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

`vite dev` then starts nib on that folder at `http://127.0.0.1:3062/`, on its own origin.
`/__nib` on the dev server redirects there, and `/__nib?file=logos/mark.svg` opens that file.

| Option | Default       | What                                          |
| ------ | ------------- | --------------------------------------------- |
| `root` | the Vite root | the folder of SVGs, relative to the Vite root |
| `port` | `3062`        | nib's port; when taken, nib picks another     |
| `open` | `false`       | open the editor when the dev server starts    |

## Without Vite

```sh
npx nib serve src/lib/icons
```

`--port <n>` picks the port. A second `nib serve` on a folder already being served reports the
running server and exits.

## MCP

Register `nib mcp` with the folder, in the project, so everyone who clones it gets it:

```sh
claude mcp add --transport stdio --scope project nib -- npx -y @anarkisti/nib mcp src/lib/icons
```

or, in `.mcp.json`:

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

`nib mcp` talks to the nib already serving that folder, on whatever port it took, and serves the
folder itself for the session when none is running. The config names a folder rather than a
port, so it reaches the right files in every checkout.

A running nib can also be registered by its address,
`claude mcp add --transport http nib-local http://127.0.0.1:3062/mcp`, which reaches whichever
folder's nib holds 3062; `list_files` names the folder.

## The `.nib/` folder

nib keeps what an SVG can't hold (stable ids, live booleans, the backdrop) in `.nib/models/`
beside the files. It holds only while its SVG is unchanged (an edit made outside nib, such as a
merge or a formatter, sends nib back to the SVG), so `.nib/.gitignore` keeps it out of git, along
with deleted and replaced files (`.nib/trash/`, 30 days) and the rest of what's local to your
machine.

## Platforms

macOS (arm64, x64) and Linux (arm64, x64, static), each an optional dependency installed only on
its platform. Elsewhere, build `nib-backend` (`cargo build --release -p nib-backend`) and point
`NIB_BINARY` at it.
