// Remove the given directories, so a build never ships a file its source no longer has.
import { rmSync } from "node:fs";

for (const dir of process.argv.slice(2)) rmSync(dir, { recursive: true, force: true });
