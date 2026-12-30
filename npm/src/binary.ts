import { accessSync, constants } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

/** Where the editor lives, on a dev server and on nib's own port: what app/ is built for. */
export const BASE = "/__nib";

/** What nib-backend is told of the built editor, shipped beside dist/. */
export const EDITOR = ["--dist", fileURLToPath(new URL("../app", import.meta.url)), "--base", BASE];

/** Where a binary is published, as `${process.platform}-${process.arch}`. */
const PLATFORMS = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"];

const require = createRequire(import.meta.url);

/** The nib-backend to run: `$NIB_BINARY`, else the one in this platform's package. */
export function binaryPath(): string {
  const override = process.env.NIB_BINARY;
  if (override) return path.resolve(override);

  const platform = `${process.platform}-${process.arch}`;
  if (!PLATFORMS.includes(platform)) {
    throw new Error(
      `nib ships binaries for ${PLATFORMS.join(", ")}, not ${platform}. Build one ` +
        "(cargo build --release -p nib-backend) and point NIB_BINARY at it.",
    );
  }
  const pkg = `@anarkisti/nib-${platform}`;
  let manifest: string;
  try {
    manifest = require.resolve(`${pkg}/package.json`);
  } catch {
    throw new Error(
      `${pkg} is not installed. It is an optional dependency of @anarkisti/nib, so ` +
        "--omit=optional or a lockfile written on another platform skips it; " +
        `install it with: npm install -D ${pkg}`,
    );
  }
  // The binary speaks to the editor this package ships, so the two must be one release.
  const { version } = require("../package.json") as { version: string };
  const found = (require(manifest) as { version: string }).version;
  if (found !== version) {
    throw new Error(
      `${pkg} is ${found} but @anarkisti/nib is ${version}; ` +
        `install the matching one with: npm install -D ${pkg}@${version}`,
    );
  }
  const binary = path.join(path.dirname(manifest), "bin", "nib");
  try {
    accessSync(binary, constants.X_OK);
  } catch {
    throw new Error(`${binary} is missing or not executable; reinstall ${pkg}`);
  }
  return binary;
}
