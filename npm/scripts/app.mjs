// The editor the package ships in app/: a connected-mode SPA build (VITE_NIB_BACKEND=1, BASE_PATH
// unset — nib serves it at the root of its own origin), copied from the given folder, by default
// ../frontend/dist. `--check` only fails when app/ has none, so a pack never ships without it.
import { cpSync, existsSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";

const app = resolve(import.meta.dirname, "../app");
const [from = resolve(import.meta.dirname, "../../frontend/dist")] = process.argv.slice(2);

function need(dir, hint) {
  if (existsSync(join(dir, "index.html"))) return;
  console.error(`${join(dir, "index.html")} is missing: ${hint}`);
  process.exit(1);
}

if (from === "--check") {
  need(app, "build the editor into it with `just npm-app`");
} else {
  need(resolve(from), "build the frontend with VITE_NIB_BACKEND=1 first");
  rmSync(app, { recursive: true, force: true });
  cpSync(resolve(from), app, { recursive: true });
  console.log(`app/: the editor from ${resolve(from)}`);
}
