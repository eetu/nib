// What a consumer gets: pack @anarkisti/nib and this machine's platform package as npm would ship
// them, install both into a throwaway project, and use what shipped — the plugin in a real Vite dev
// server, the `nib` command, the editor beside them, the types under nodenext. A stand-in answers
// for nib-backend, so no binary is needed; when platforms/<this platform>/bin/nib is a real one (CI
// places them), the plugin also runs it and loads the editor from it.
import { execFileSync, spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const pkg = resolve(import.meta.dirname, "..");
const yarn = join(pkg, ".yarn/releases", readdirSync(join(pkg, ".yarn/releases"))[0]);
const tsc = join(pkg, "node_modules/.bin/tsc");
const manifest = JSON.parse(readFileSync(join(pkg, "package.json"), "utf8"));
const host = `${process.platform}-${process.arch}`;
const platformName = `@anarkisti/nib-${host}`;
const platformBin = join(pkg, "platforms", host, "bin");
const run = (cmd, args, cwd) => execFileSync(cmd, args, { cwd, stdio: "inherit" });
const fail = (why) => {
  throw new Error(`publish-smoke: ${why}`);
};

const STUB = `#!/usr/bin/env node
// Stands in for nib-backend: answers \`serve\` as it does. NIB_STUB says how: "own" keeps serving,
// saying back whatever it is asked; "reused" reports another server, one with its page at the root,
// and exits; "fail" exits before serving.
const { appendFileSync } = require("node:fs");
const { createServer } = require("node:http");
const args = process.argv.slice(2);
const mode = process.env.NIB_STUB ?? "reused";
if (mode === "fail") {
  console.error("stub: cannot serve this folder");
  process.exit(3);
}
const at = args.indexOf("--port");
const port = Number(process.env.NIB_STUB_PORT ?? (at >= 0 ? args[at + 1] : 3062));
if (process.env.NIB_STUB_PIDS) appendFileSync(process.env.NIB_STUB_PIDS, process.pid + "\\n");
const origin = "http://127.0.0.1:" + port;
const base = mode === "own" ? args[args.indexOf("--base") + 1] : "";
const say = () =>
  console.log(
    JSON.stringify({
      url: origin + base + "/",
      mcp: origin + "/mcp",
      port,
      root: args[1],
      reused: mode === "reused",
      args,
    }),
  );
if (mode === "own") {
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    const { method, url, headers } = req;
    res.end(JSON.stringify({ method, url, headers, body }));
  });
  server.on("upgrade", (req, socket) => {
    socket.on("error", () => {});
    socket.write("HTTP/1.1 101 Switching Protocols\\r\\nupgrade: websocket\\r\\nconnection: Upgrade\\r\\n\\r\\n");
    socket.pipe(socket);
  });
  server.listen(port, "127.0.0.1", say);
} else say();
`;

const PROBE = `
import { readFileSync } from "node:fs";
import { request } from "node:http";
import { networkInterfaces } from "node:os";
import { setTimeout as sleep } from "node:timers/promises";

import nib from "@anarkisti/nib/vite";
import { createLogger, createServer } from "vite";

const fail = (why) => { console.error("publish-smoke:", why); process.exit(1); };
const lines = [];
const logger = createLogger("info");
for (const level of ["info", "warn", "error"]) logger[level] = (msg) => lines.push(level + ": " + msg);

/** One request as no browser would send it: to any address, with any host and origin. */
const ask = (server, path, { to = "127.0.0.1", method = "GET", headers = {}, body } = {}) =>
  new Promise((resolve, reject) => {
    const { port } = server.httpServer.address();
    const req = request({ host: to, port, path, method, headers, agent: false });
    req.on("error", reject);
    req.on("response", async (res) => {
      let text = "";
      for await (const chunk of res) text += chunk;
      resolve({ status: res.statusCode, text });
    });
    req.on("upgrade", (_, socket) => {
      socket.once("data", (data) => {
        socket.destroy();
        resolve({ status: 101, text: String(data) });
      });
      socket.write("ping");
    });
    req.end(body);
  });

async function dev(options, host = "127.0.0.1") {
  const server = await createServer({
    configFile: false,
    customLogger: logger,
    optimizeDeps: { noDiscovery: true },
    server: { host, port: 0 },
    plugins: [nib(options)],
  });
  await server.listen();
  const get = (path) =>
    fetch("http://127.0.0.1:" + server.httpServer.address().port + path, { redirect: "manual" });
  return { server, get };
}
const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
async function until(test, what) {
  for (let i = 0; i < 100; i++) { if (await test()) return; await sleep(50); }
  fail(what);
}
const pids = () => readFileSync(process.env.NIB_STUB_PIDS, "utf8").trim().split("\\n").map(Number);

if (process.env.NIB_SMOKE_REAL) {
  const stub = process.env.NIB_BINARY;
  delete process.env.NIB_BINARY;
  const real = await dev({ root: "icons" });
  const page = await real.get("/__nib/");
  const type = page.headers.get("content-type") ?? "";
  if (page.status !== 200 || !type.includes("text/html")) {
    fail("/__nib/ answered " + page.status + " " + type + ": " + lines.join("\\n"));
  }
  const html = await page.text();
  if (!html.includes("smoke stand-in")) {
    // Built for another path, the page would ask the dev server's root for its scripts.
    const script = /"(\\/__nib\\/_app\\/[^"]+\\.js)"/.exec(html)?.[1];
    if (!script) fail("the editor was not built for /__nib");
    const js = (await real.get(script)).headers.get("content-type") ?? "";
    if (!js.includes("javascript")) fail(script + " came as " + js);
  }
  const files = await (await real.get("/__nib/api/files")).json();
  if (files[0]?.path !== "dot.svg") fail("the real nib listed " + JSON.stringify(files));
  const { mcp } = await (await real.get("/__nib/api/me")).json();
  const own = new URL("/status", mcp);
  if (!(await fetch(own)).ok) fail(own + " did not answer");
  await real.server.close();
  await until(() => fetch(own).then(() => false, () => true), "closing the dev server left nib running");
  console.log("publish-smoke: the real nib-backend served the editor at /__nib/");
  process.env.NIB_BINARY = stub;
}

process.env.NIB_STUB = "own";
const own = await dev({ root: "icons", port: 39999 }, "0.0.0.0");
const { port } = own.server.httpServer.address();
const mine = { host: "localhost:" + port, origin: "http://localhost:" + port };
let res = await ask(own.server, "/__nib?file=logos/a.svg", { headers: { host: mine.host } });
let said = JSON.parse(res.text);
if (said.url !== "/__nib/?file=logos/a.svg" || said.headers.host !== "127.0.0.1:39999") {
  fail("nib was asked for " + res.text);
}
res = await ask(own.server, "/__nib/api/files/a.svg", {
  method: "PUT",
  headers: { ...mine, "if-match": "3" },
  body: "<svg/>",
});
said = JSON.parse(res.text);
if (said.method !== "PUT" || said.body !== "<svg/>" || said.headers["if-match"] !== "3") {
  fail("a write reached nib as " + res.text);
}
const socket = { connection: "Upgrade", upgrade: "websocket" };
res = await ask(own.server, "/__nib/ws/me", { headers: { ...mine, ...socket } });
if (res.status !== 101 || res.text !== "ping") fail("a socket answered " + res.status + " " + res.text);

// nib trusts whatever is passed on to it, so nobody else's may be.
const lan = Object.values(networkInterfaces()).flat().find((a) => a.family === "IPv4" && !a.internal);
const strangers = {
  "another site's page": { headers: { ...mine, origin: "http://evil.example" } },
  "a name made to point here": { headers: { host: "evil.example", origin: "http://evil.example" } },
  ...(lan && { "the network": { to: lan.address, headers: mine } }),
};
for (const [who, how] of Object.entries(strangers)) {
  for (const extra of [{}, socket]) {
    const { status } = await ask(own.server, "/__nib/ws/me", { ...how, headers: { ...how.headers, ...extra } });
    if (status !== 403) fail(who + " was answered " + status + (extra === socket ? " for a socket" : ""));
  }
}
if (!lan) console.log("publish-smoke: no network here, so requests from it were not tried");
await until(() => lines.some((l) => l.includes("nib:     " + mine.origin + "/__nib/")), "no line for the editor");
const [pid] = pids();
if (!alive(pid)) fail("nib stopped while the dev server ran");
await own.server.restart();
if (pids().length !== 1 || !alive(pid)) fail("a restarted dev server did not keep its nib");
if ((await own.get("/__nib")).status !== 200) fail("/__nib did not answer after a restart");
res = await ask(own.server, "/__nib/ws/me", { headers: { ...mine, ...socket } });
if (res.status !== 101) fail("a socket answered " + res.status + " after a restart");
await own.server.close();
await until(() => !alive(pid), "closing the dev server left nib running");
if (!lines.some((l) => l.includes("claude mcp add --transport stdio --scope project nib -- npx -y @anarkisti/nib mcp"))) {
  fail("no MCP line:\\n" + lines.join("\\n"));
}

process.env.NIB_STUB = "reused";
process.env.NIB_STUB_PORT = "40000";
const reused = await dev({ root: "icons", port: 39999 });
res = await reused.get("/__nib");
if (res.headers.get("location") !== "http://127.0.0.1:40000/") fail("a nib at the root was not redirected to");
await reused.server.close();
if (!lines.some((l) => l.includes("already running"))) fail("a reused nib was not said to be");
if (!lines.some((l) => l.startsWith("warn:") && l.includes("39999 is taken"))) fail("no warning for the port");

process.env.NIB_STUB = "fail";
const failing = await dev({ root: "icons" });
res = await failing.get("/__nib");
const body = await res.text();
if (res.status !== 502 || !body.includes("cannot serve this folder")) fail("a failed nib answered " + res.status + " " + body);
await failing.server.close();

console.log("publish-smoke: the plugin starts, shares, stands in for and stops nib");
`;

const CHECK = `import nib, { type Options } from "@anarkisti/nib/vite";
import type { Plugin } from "vite";

const options: Options = { root: "icons", port: 3062, open: false };
export const plugins: Plugin[] = [nib(options), nib()];
// @ts-expect-error the folder is a path
export const wrong = nib({ root: true });
`;

const dir = mkdtempSync(join(tmpdir(), "nib-smoke-"));
const consumer = join(dir, "consumer");
const stub = join(dir, "stub-nib");
const app = join(pkg, "app");
const stubbedApp = !existsSync(join(app, "index.html"));
const real = existsSync(join(platformBin, "nib"));

try {
  if (Object.keys(manifest.dependencies ?? {}).length) fail("@anarkisti/nib declares dependencies");
  writeFileSync(stub, STUB);
  chmodSync(stub, 0o755);
  if (stubbedApp) {
    mkdirSync(app, { recursive: true });
    writeFileSync(join(app, "index.html"), "<!doctype html><title>nib (smoke stand-in)</title>\n");
  }
  if (!real) {
    mkdirSync(platformBin, { recursive: true });
    writeFileSync(join(platformBin, "nib"), STUB);
    chmodSync(join(platformBin, "nib"), 0o755);
  }

  const wrapperTgz = join(dir, "nib.tgz");
  const platformTgz = join(dir, "platform.tgz");
  run("node", [yarn, "pack", "--out", wrapperTgz], pkg);
  run("node", [yarn, "workspace", platformName, "pack", "--out", platformTgz], pkg);

  mkdirSync(join(consumer, "icons"), { recursive: true });
  writeFileSync(
    join(consumer, "icons/dot.svg"),
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle cx="5" cy="5" r="4"/></svg>\n',
  );
  writeFileSync(
    join(consumer, "package.json"),
    JSON.stringify({
      name: "nib-smoke",
      private: true,
      type: "module",
      dependencies: {
        "@anarkisti/nib": `file:${wrapperTgz}`,
        [platformName]: `file:${platformTgz}`,
        "@types/node": manifest.devDependencies["@types/node"],
        vite: manifest.devDependencies.vite,
      },
    }),
  );
  run("npm", ["install", "--no-package-lock", "--no-audit", "--no-fund"], consumer);

  const installed = join(consumer, "node_modules/@anarkisti/nib");
  for (const file of ["app/index.html", "types/vite.d.ts", "dist/vite.js", "dist/nib.js"]) {
    if (!existsSync(join(installed, file))) fail(`${file} is not in the package`);
  }

  run("node", ["--input-type=module", "-e", 'await import("@anarkisti/nib/vite")'], consumer);

  writeFileSync(join(consumer, "check.ts"), CHECK);
  writeFileSync(
    join(consumer, "tsconfig.json"),
    JSON.stringify({
      compilerOptions: {
        target: "es2023",
        module: "nodenext",
        moduleResolution: "nodenext",
        lib: ["es2023", "dom"],
        strict: true,
        noEmit: true,
        skipLibCheck: false,
        types: [],
      },
      files: ["check.ts"],
    }),
  );
  run(tsc, ["-p", "tsconfig.json"], consumer);

  // The command: the editor injected as --dist, the exit status carried back.
  const nibCmd = join(consumer, "node_modules/.bin/nib");
  const command = (args, env) =>
    spawnSync(nibCmd, args, { cwd: consumer, encoding: "utf8", env: { ...process.env, ...env } });
  let out = command(["serve", "icons"], { NIB_BINARY: stub });
  const said = JSON.parse(out.stdout || "null");
  const dist = said?.args[said.args.indexOf("--dist") + 1];
  if (out.status !== 0 || !dist || !existsSync(join(dist, "index.html"))) {
    fail(`nib serve did not hand nib-backend the editor: ${out.status} ${out.stdout}${out.stderr}`);
  }
  out = command(["serve", "icons", "--dist", "elsewhere"], { NIB_BINARY: stub });
  if (JSON.parse(out.stdout).args.filter((a) => a === "--dist").length !== 1) {
    fail("nib serve overrode a --dist it was given");
  }
  out = command(["serve", "icons"], { NIB_BINARY: stub, NIB_STUB: "fail" });
  if (out.status !== 3) fail(`nib did not exit with nib-backend's status: ${out.status}`);
  if (!real) {
    // The platform package's binary, found as a consumer finds it: no NIB_BINARY.
    out = command(["serve", "icons"], { NIB_BINARY: "" });
    if (out.status !== 0 || !out.stdout.includes('"reused":true')) {
      fail(`nib did not run ${platformName}'s binary: ${out.stdout}${out.stderr}`);
    }
  }

  writeFileSync(join(consumer, "probe.mjs"), PROBE);
  execFileSync("node", ["probe.mjs"], {
    cwd: consumer,
    stdio: "inherit",
    env: {
      ...process.env,
      NIB_BINARY: stub,
      NIB_STUB_PIDS: join(dir, "pids"),
      ...(real ? { NIB_SMOKE_REAL: "1" } : {}),
    },
  });

  console.log(
    `publish-smoke: PASS (${real ? `the real ${host} binary` : "a stand-in binary"}, ` +
      `${stubbedApp ? "a stand-in editor" : "the built editor"})`,
  );
} finally {
  rmSync(dir, { recursive: true, force: true });
  if (stubbedApp) rmSync(app, { recursive: true, force: true });
  if (!real) rmSync(platformBin, { recursive: true, force: true });
}
