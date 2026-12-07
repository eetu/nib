import { type ChildProcess, spawn } from "node:child_process";

import { APP, binaryPath } from "./binary.ts";

/** The line `nib-backend serve` prints on stdout once it is listening. */
export type Serving = {
  url: string;
  mcp: string;
  port: number;
  root: string;
  /** Another nib already serves this folder; the process that said so has exited. */
  reused: boolean;
};

export type Nib = {
  /** Where nib is serving, once it says so. */
  ready: Promise<Serving>;
  /** Stop the server this call started; a reused one is left running. */
  stop(): void;
};

const STARTUP_MS = 15_000;
/** How much of stderr to keep for a failure message: the tail is where the reason is. */
const STDERR_KEPT = 8_000;

function isServing(value: unknown): value is Serving {
  const v = value as Partial<Serving> | null;
  return typeof v?.url === "string" && typeof v.mcp === "string" && typeof v.port === "number";
}

/**
 * Run `nib-backend serve <root>` on the editor this package ships. `onCrash` hears about a server
 * this call owns stopping on its own after it was serving.
 */
export function serve(
  root: string,
  options: { port?: number; onCrash?: (why: string) => void } = {},
): Nib {
  let child: ChildProcess;
  try {
    const args = ["serve", root, "--dist", APP];
    if (options.port !== undefined) args.push("--port", String(options.port));
    child = spawn(binaryPath(), args, { stdio: ["ignore", "pipe", "pipe"] });
  } catch (e) {
    const ready = Promise.reject(e instanceof Error ? e : new Error(String(e)));
    ready.catch(() => {});
    return { ready, stop() {} };
  }

  let stderr = "";
  let owned = false;
  let stopping = false;
  const tail = () => (stderr.trim() ? `\n${stderr.trim()}` : "");

  const ready = new Promise<Serving>((resolve, reject) => {
    let stdout = "";
    let settled = false;
    const settle = (fn: () => void) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      fn();
    };
    const timer = setTimeout(() => {
      settle(() => reject(new Error(`nib did not start within ${STARTUP_MS / 1000}s${tail()}`)));
      child.kill();
    }, STARTUP_MS);

    // Both pipes are drained for the server's whole life: one left full blocks its writes.
    child.stderr?.setEncoding("utf8").on("data", (chunk: string) => {
      stderr = (stderr + chunk).slice(-STDERR_KEPT);
    });
    child.stdout?.setEncoding("utf8").on("data", (chunk: string) => {
      if (settled) return;
      stdout += chunk;
      for (let nl = stdout.indexOf("\n"); nl >= 0; nl = stdout.indexOf("\n")) {
        const line = stdout.slice(0, nl).trim();
        stdout = stdout.slice(nl + 1);
        let parsed: unknown;
        try {
          parsed = JSON.parse(line);
        } catch {
          continue;
        }
        if (!isServing(parsed)) continue;
        const serving = parsed;
        owned = !serving.reused;
        settle(() => resolve(serving));
        return;
      }
    });
    child.on("error", (e) => settle(() => reject(new Error(`could not run nib: ${e.message}`))));
    child.on("close", (code, signal) => {
      const how = signal ? `on ${signal}` : `with code ${code}`;
      settle(() => reject(new Error(`nib exited ${how} before it was serving${tail()}`)));
      if (owned && !stopping) options.onCrash?.(`nib exited ${how}${tail()}`);
    });
  });
  ready.catch(() => {});

  return {
    ready,
    stop() {
      stopping = true;
      // A reused server is another process: this one only reported it, and has exited or is about to.
      if (child.exitCode === null && child.signalCode === null) child.kill();
    },
  };
}
