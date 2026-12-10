#!/usr/bin/env node
import { spawn } from "node:child_process";

import { APP, binaryPath } from "./binary.ts";

/** `serve` or `mcp` without `--dist` serves the editor this package ships. */
function withEditor(args: string[]): string[] {
  const [command, ...rest] = args;
  const serves = command === "serve" || command === "mcp";
  if (!serves || rest.some((a) => a === "--dist" || a.startsWith("--dist="))) {
    return args;
  }
  return [command, "--dist", APP, ...rest];
}

function main(args: string[]) {
  let binary: string;
  try {
    binary = binaryPath();
  } catch (e) {
    console.error(`nib: ${e instanceof Error ? e.message : String(e)}`);
    process.exit(1);
  }
  const child = spawn(binary, withEditor(args), { stdio: "inherit" });

  // A signal sent to this process alone (a supervisor's SIGTERM) must reach the server too.
  const signals = ["SIGINT", "SIGTERM", "SIGHUP"] as const;
  const forward = (signal: NodeJS.Signals) => child.kill(signal);
  for (const signal of signals) process.on(signal, forward);

  child.on("error", (e) => {
    console.error(`nib: could not run ${binary}: ${e.message}`);
    process.exit(1);
  });
  child.on("exit", (code, signal) => {
    for (const s of signals) process.off(s, forward);
    if (signal) process.kill(process.pid, signal);
    else process.exit(code ?? 1);
  });
}

main(process.argv.slice(2));
