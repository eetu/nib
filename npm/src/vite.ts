import path from "node:path";

import type { Logger, Plugin } from "vite";

import { type Nib, serve } from "./serve.ts";

export type Options = {
  /** The folder of SVGs to edit, relative to the Vite root. Default: the Vite root. */
  root?: string;
  /** The port nib serves on. Default 3062, where MCP is registered; taken, nib picks another. */
  port?: number;
  /** Open the editor in the browser when the dev server starts. */
  open?: boolean;
};

/** On the dev server, a redirect to nib, which runs on its own origin. */
const REDIRECT = "/__nib";
const DEFAULT_PORT = 3062;

type Shared = { nib: Nib; servers: number; crashed: string | null };

// One nib per folder and port, shared by every dev server using it. A config change makes Vite
// build the new server before closing the old one: each starting its own would find the old one's
// nib, reuse it, and lose it a moment later when the old server's close stopped it.
const running = new Map<string, Shared>();
let exitHooked = false;

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function start(key: string, root: string, port: number | undefined, log: Logger): Shared {
  if (!exitHooked) {
    exitHooked = true;
    process.once("exit", () => {
      for (const { nib } of running.values()) nib.stop();
    });
  }
  // Once it has failed or stopped, the next dev server (a config change) starts a fresh one.
  const forget = () => {
    if (running.get(key) === shared) running.delete(key);
  };
  const shared: Shared = {
    nib: serve(root, {
      port,
      onCrash(why) {
        shared.crashed = why;
        forget();
        log.error(`  ➜  nib:     stopped: ${why}`);
      },
    }),
    servers: 0,
    crashed: null,
  };
  shared.nib.ready.catch(forget);
  running.set(key, shared);
  return shared;
}

async function announce(nib: Nib, port: number, log: Logger) {
  try {
    const at = await nib.ready;
    log.info(`  ➜  nib:     ${at.url}  (${at.root}${at.reused ? ", already running" : ""})`);
    // Named by folder, the registration is right in every checkout and finds this nib whatever
    // port it took. Relative to where the dev server runs, which is where a client starts it.
    const folder = path.relative(process.cwd(), at.root) || ".";
    log.info(`  ➜  MCP:     ${at.mcp}  — for Claude Code, once in this project:`);
    log.info(
      `              claude mcp add --transport stdio --scope project nib -- npx -y @anarkisti/nib mcp ${folder}`,
    );
    if (at.port !== port) {
      log.warn(
        `  ➜  port ${port} is taken, so an MCP client registered by that address is not drawing` +
          " in this folder",
      );
    }
  } catch (e) {
    log.error(`  ➜  nib:     ${message(e)}`);
  }
}

/**
 * nib beside a Vite dev server: the editor on the folder of SVGs, with MCP, on nib's own port;
 * `/__nib` (`?file=<path in the folder>` to open one) redirects there. Dev only.
 */
export default function nib(options: Options = {}): Plugin {
  return {
    name: "nib",
    apply: "serve",
    config() {
      if (options.open) return { server: { open: REDIRECT } };
    },
    configureServer(server) {
      const root = path.resolve(server.config.root, options.root ?? ".");
      const key = `${root}\0${options.port ?? ""}`;
      const log = server.config.logger;
      const mine = running.get(key) ?? start(key, root, options.port, log);
      mine.servers += 1;

      server.httpServer?.once("close", () => {
        mine.servers -= 1;
        if (mine.servers > 0) return;
        if (running.get(key) === mine) running.delete(key);
        mine.nib.stop();
      });

      server.middlewares.use(REDIRECT, (req, res, next) => {
        const asked = new URL(req.url ?? "/", "http://dev");
        if ((req.method !== "GET" && req.method !== "HEAD") || asked.pathname !== "/") {
          next();
          return;
        }
        const fail = (why: string) => {
          res.writeHead(502, { "content-type": "text/plain; charset=utf-8" });
          res.end(`nib is not running: ${why}\n`);
        };
        if (mine.crashed) {
          fail(mine.crashed);
          return;
        }
        mine.nib.ready.then(
          (at) => res.writeHead(302, { location: new URL(asked.search, at.url).href }).end(),
          (e: unknown) => fail(message(e)),
        );
      });

      const expected = options.port ?? DEFAULT_PORT;
      if (server.httpServer) {
        // After Vite's own banner, which it prints once listening.
        server.httpServer.once("listening", () => {
          setTimeout(() => void announce(mine.nib, expected, log), 0);
        });
      } else {
        void announce(mine.nib, expected, log);
      }
    },
  };
}
