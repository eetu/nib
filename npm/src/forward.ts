// The dev server's /__nib is nib's own: the page, its API and its sockets, passed on to nib's port.
import {
  type IncomingHttpHeaders,
  type IncomingMessage,
  request,
  type ServerResponse,
} from "node:http";
import { connect } from "node:net";
import type { Duplex } from "node:stream";
import type { TLSSocket } from "node:tls";

const HOST = "127.0.0.1";
const LOOPBACK = new Set([HOST, "::1", "::ffff:127.0.0.1"]);

/** These describe one connection, so they are never passed on. */
const HOP = new Set(["connection", "keep-alive", "te", "trailer", "transfer-encoding", "upgrade"]);

const isLoopback = (host: string) => {
  const name = host.replace(/:\d+$/, "").replace(/^\[|\]$/g, "");
  return name === "localhost" || name.endsWith(".localhost") || LOOPBACK.has(name);
};

/**
 * Why a request may not go on to nib, or null. nib takes whoever reaches its port for the person at
 * this machine, and whatever is passed on reaches it from there, so this is the only check on the
 * network (`vite --host`) and on other sites' pages.
 */
export const refusal = (req: IncomingMessage): string | null => {
  // Over https Vite speaks HTTP/2, which says the host as `:authority`.
  const host = req.headers.host ?? (req.headers[":authority"] as string | undefined) ?? "";
  if (!LOOPBACK.has(req.socket.remoteAddress ?? "") || !isLoopback(host)) {
    return "nib only answers on this machine";
  }
  const { origin } = req.headers;
  const scheme = (req.socket as TLSSocket).encrypted ? "https" : "http";
  if (origin !== undefined && origin !== `${scheme}://${host}`) {
    return "cross-origin requests aren't accepted";
  }
  return null;
};

const passedOn = (headers: IncomingHttpHeaders): IncomingHttpHeaders =>
  Object.fromEntries(
    Object.entries(headers).filter(([name]) => !name.startsWith(":") && !HOP.has(name)),
  );

/** The headers as if the page had asked nib itself. Without an origin, which `refusal` has checked. */
const asked = (req: IncomingMessage, port: number): IncomingHttpHeaders => {
  const { origin: _, ...headers } = passedOn(req.headers);
  return { ...headers, host: `${HOST}:${port}` };
};

/** Answer a request with nib's answer for `path`. */
export const forward = (
  req: IncomingMessage,
  res: ServerResponse,
  { path, port, fail }: { path: string; port: number; fail: (why: string) => void },
) => {
  const { method } = req;
  const nib = request(
    { host: HOST, port, method, path, headers: asked(req, port), agent: false },
    (answer) => {
      res.writeHead(answer.statusCode ?? 502, passedOn(answer.headers));
      answer.on("error", () => res.destroy());
      answer.pipe(res);
    },
  );
  nib.on("error", (e) => (res.headersSent ? res.destroy() : fail(e.message)));
  res.on("close", () => nib.destroy());
  req.pipe(nib);
};

/** Join a WebSocket's connection to one of nib's, which answers the handshake. */
export const forwardSocket = (req: IncomingMessage, socket: Duplex, head: Buffer, port: number) => {
  const nib = connect(port, HOST, () => {
    const headers = { ...asked(req, port), connection: "Upgrade", upgrade: "websocket" };
    const lines = Object.entries(headers).map(([name, value]) => `${name}: ${value}`);
    nib.write([`GET ${req.url} HTTP/1.1`, ...lines, "", ""].join("\r\n"));
    nib.write(head);
    socket.pipe(nib).pipe(socket);
  });
  nib.on("error", () => socket.destroy());
  socket.on("close", () => nib.destroy());
};
