// nib has one version: the Cargo workspace's, which the binary reports. This writes it to
// @anarkisti/nib, its platform packages and the optionalDependencies pinning them, then refreshes
// yarn.lock. `--check` changes nothing and fails if any of them differs.
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const pkg = resolve(import.meta.dirname, "..");
const check = process.argv.includes("--check");

const cargo = readFileSync(join(pkg, "../Cargo.toml"), "utf8");
const version = cargo.match(/^\[workspace\.package\][^[]*?^version\s*=\s*"([^"]+)"/m)?.[1];
if (!version) throw new Error("no [workspace.package] version in ../Cargo.toml");

const manifests = [
  join(pkg, "package.json"),
  ...readdirSync(join(pkg, "platforms")).map((p) => join(pkg, "platforms", p, "package.json")),
];
const wrong = [];
for (const file of manifests) {
  const text = readFileSync(file, "utf8");
  const json = JSON.parse(text);
  if (json.version !== version) wrong.push(`${json.name} is ${json.version}`);
  json.version = version;
  for (const [dep, range] of Object.entries(json.optionalDependencies ?? {})) {
    if (range !== version) wrong.push(`${json.name} pins ${dep} at ${range}`);
    json.optionalDependencies[dep] = version;
  }
  const next = `${JSON.stringify(json, null, 2)}\n`;
  if (!check && next !== text) writeFileSync(file, next);
}

if (check) {
  if (wrong.length) {
    console.error(`Not at the Cargo workspace's ${version} (yarn sync-version):`);
    for (const w of wrong) console.error(`  ${w}`);
    process.exit(1);
  }
} else if (wrong.length) {
  const yarn = join(pkg, ".yarn/releases", readdirSync(join(pkg, ".yarn/releases"))[0]);
  execFileSync("node", [yarn, "install"], { cwd: pkg, stdio: "inherit" });
  console.log(`@anarkisti/nib and its platform packages are at ${version}`);
}
