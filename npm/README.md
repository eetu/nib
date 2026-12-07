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

Port 3062 is the same in every project, so the server is registered once:

```sh
claude mcp add --transport http nib-local http://127.0.0.1:3062/mcp
```

or, in a client's JSON config:

```json
{ "mcpServers": { "nib-local": { "type": "http", "url": "http://127.0.0.1:3062/mcp" } } }
```

It draws in whichever folder holds port 3062; a second folder's nib takes another port and says so.

## The `.nib/` folder

nib keeps what an SVG can't hold (stable ids, live booleans, the backdrop) in `.nib/models/`
beside the files. Commit it to keep those across clones, or add `.nib/` to `.gitignore`. Deleted
and replaced files go to `.nib/trash/` for 30 days; `.nib/.gitignore` keeps that, and the rest of
what's local to your machine, out of git.

## Platforms

macOS (arm64, x64) and Linux (arm64, x64, static), each an optional dependency installed only on
its platform. Elsewhere, build `nib-backend` (`cargo build --release -p nib-backend`) and point
`NIB_BINARY` at it.
