// The published types of `@anarkisti/nib/vite`. Written by hand, so the package carries no
// declarations of its internals; `__tests__/types.check.ts` fails the typecheck if they drift from
// src/vite.ts.
import type { Plugin } from "vite";

export type Options = {
  /** The folder of SVGs to edit, relative to the Vite root. Default: the Vite root. */
  root?: string;
  /** The port nib serves on. Default 3062, where MCP is registered; taken, nib picks another. */
  port?: number;
  /** Open the editor in the browser when the dev server starts. */
  open?: boolean;
};

/**
 * nib beside a Vite dev server: the editor on the folder of SVGs at `/__nib/`
 * (`?file=<path in the folder>` to open one), for this machine alone, and MCP on nib's own port.
 * Dev only.
 */
export default function nib(options?: Options): Plugin;
