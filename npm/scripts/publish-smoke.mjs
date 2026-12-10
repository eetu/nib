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
// "reused" reports another server and exits, "fail" exits before serving.
const { appendFileSync } = require("node:fs");
const args = process.argv.slice(2);
const mode = process.env.NIB_STUB ?? "reused";
if (mode === "fail") {
  console.error("stub: cannot serve this folder");
  process.exit(3);
}
const at = args.indexOf("--port");
const port = Number(process.env.NIB_STUB_PORT ?? (at >= 0 ? args[at + 1] : 3062));
if (process.env.NIB_STUB_PIDS) appendFileSync(process.env.NIB_STUB_PIDS, process.pid + "\\n");
const url = "http://127.0.0.1:" + port + "/";
console.log(JSON.stringify({ url, mcp: url + "mcp", port, root: args[1], reused: mode === "reused", args }));
if (mode === "own") setInterval(() => {}, 1 << 30);
`;

const PROBE = `
import { readFileSync } from "node:fs";
import { setTimeout as sleep } from "node:timers/promises";

import nib from "@anarkisti/nib/vite";
import { createLogger, createServer } from "vite";

const fail = (why) => { console.error("publish-smoke:", why); process.exit(1); };
const lines = [];
const logger = createLogger("info");
for (const level of ["info", "warn", "error"]) logger[level] = (msg) => lines.push(level + ": " + msg);

async function dev(options) {
  const server = await createServer({
    configFile: false,
    customLogger: logger,
    optimizeDeps: { noDiscovery: true },
    server: { host: "127.0.0.1", port: 0 },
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
  const to = (await real.get("/__nib")).headers.get("location");
  if (!to) fail("/__nib did not redirect to the real nib: " + lines.join("\\n"));
  const page = await fetch(to);
  const type = page.headers.get("content-type") ?? "";
  if (page.status !== 200 || !type.includes("text/html")) fail(to + " answered " + page.status + " " + type);
  await real.server.close();
  await until(() => fetch(to).then(() => false, () => true), "closing the dev server left nib running");
  console.log("publish-smoke: the real nib-backend served the editor at " + to);
  process.env.NIB_BINARY = stub;
}

process.env.NIB_STUB = "own";
const own = await dev({ root: "icons", port: 39999 });
let res = await own.get("/__nib?file=logos/a.svg");
if (res.status !== 302 || res.headers.get("location") !== "http://127.0.0.1:39999/?file=logos/a.svg") {
  fail("/__nib answered " + res.status + " " + res.headers.get("location"));
}
const [pid] = pids();
if (!alive(pid)) fail("nib stopped while the dev server ran");
await own.server.restart();
if (pids().length !== 1 || !alive(pid)) fail("a restarted dev server did not keep its nib");
if ((await own.get("/__nib")).status !== 302) fail("/__nib did not redirect after a restart");
await own.server.close();
await until(() => !alive(pid), "closing the dev server left nib running");
if (!lines.some((l) => l.includes("claude mcp add --transport stdio --scope project nib -- npx -y @anarkisti/nib mcp"))) {
  fail("no MCP line:\\n" + lines.join("\\n"));
}

process.env.NIB_STUB = "reused";
process.env.NIB_STUB_PORT = "40000";
const reused = await dev({ root: "icons", port: 39999 });
res = await reused.get("/__nib");
if (res.headers.get("location") !== "http://127.0.0.1:40000/") fail("a reused nib was not redirected to");
await reused.server.close();
if (!lines.some((l) => l.includes("already running"))) fail("a reused nib was not said to be");
if (!lines.some((l) => l.startsWith("warn:") && l.includes("39999 is taken"))) fail("no warning for the port");

process.env.NIB_STUB = "fail";
const failing = await dev({ root: "icons" });
res = await failing.get("/__nib");
const body = await res.text();
if (res.status !== 502 || !body.includes("cannot serve this folder")) fail("a failed nib answered " + res.status + " " + body);
await failing.server.close();

console.log("publish-smoke: the plugin starts, shares, redirects to and stops nib");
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
