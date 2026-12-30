import type { IncomingMessage } from "node:http";
import path from "node:path";
import type { Duplex } from "node:stream";

import type { Logger, Plugin, ViteDevServer } from "vite";

import { BASE } from "./binary.ts";
import { forward, forwardSocket, refusal } from "./forward.ts";
import { type Nib, type Serving, serve } from "./serve.ts";

export type Options = {
  /** The folder of SVGs to edit, relative to the Vite root. Default: the Vite root. */
  root?: string;
  /** The port nib serves on. Default 3062, where MCP is registered; taken, nib picks another. */
  port?: number;
  /** Open the editor in the browser when the dev server starts. */
  open?: boolean;
};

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

/**
 * Whether the dev server can stand in for nib's own address. It can't without an HTTP server to take
 * the page's sockets (Vite as middleware), nor for a nib already serving the folder from a release
 * that has its page at the root.
 */
const standsIn = (server: ViteDevServer, at: Serving) =>
  server.httpServer !== null && new URL(at.url).pathname === `${BASE}/`;

async function announce(nib: Nib, port: number, server: ViteDevServer) {
  const log = server.config.logger;
  try {
    const at = await nib.ready;
    const [own] = server.resolvedUrls?.local ?? [];
    const url = own && standsIn(server, at) ? new URL(`${BASE}/`, own).href : at.url;
    log.info(`  ➜  nib:     ${url}  (${at.root}${at.reused ? ", already running" : ""})`);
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
 * nib beside a Vite dev server: the editor on the folder of SVGs at `/__nib/`
 * (`?file=<path in the folder>` to open one), for this machine alone, and MCP on nib's own port.
 * Dev only.
 */
export default function nib(options: Options = {}): Plugin {
  return {
    name: "nib",
    apply: "serve",
    config() {
      if (options.open) return { server: { open: BASE } };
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

      server.middlewares.use(BASE, (req, res) => {
        const say = (status: number, why: string) => {
          res.writeHead(status, { "content-type": "text/plain; charset=utf-8" });
          res.end(`${why}\n`);
        };
        const fail = (why: string) => say(502, `nib is not running: ${why}`);
        const refused = refusal(req);
        if (refused) return say(403, refused);
        if (mine.crashed) return fail(mine.crashed);
        // The path within BASE, which connect has taken off.
        const within = req.url ?? "/";
        mine.nib.ready.then(
          (at) => {
            if (standsIn(server, at)) {
              forward(req, res, { path: `${BASE}${within}`, port: at.port, fail });
            } else {
              const { search } = new URL(within, "http://dev");
              res.writeHead(302, { location: new URL(search, at.url).href }).end();
            }
          },
          (e: unknown) => fail(message(e)),
        );
      });

      // Vite's own socket is on this server too, and each of the two leaves the other's be.
      server.httpServer?.on("upgrade", (req: IncomingMessage, socket: Duplex, head: Buffer) => {
        if (!req.url?.startsWith(`${BASE}/`)) return;
        socket.on("error", () => socket.destroy());
        if (refusal(req)) {
          socket.end("HTTP/1.1 403 Forbidden\r\nconnection: close\r\ncontent-length: 0\r\n\r\n");
          return;
        }
        mine.nib.ready.then(
          (at) => forwardSocket(req, socket, head, at.port),
          () => socket.destroy(),
        );
      });

      const expected = options.port ?? DEFAULT_PORT;
      if (server.httpServer) {
        // After Vite's own banner, which it prints once listening.
        server.httpServer.once("listening", () => {
          setTimeout(() => void announce(mine.nib, expected, server), 0);
        });
      } else {
        void announce(mine.nib, expected, server);
      }
    },
  };
}
