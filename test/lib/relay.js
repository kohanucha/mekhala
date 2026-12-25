import { spawn, execSync } from "child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { wait } from "./poll.js";

export { connect, refused, closedWithin } from "./ws.js";
export { wait } from "./poll.js";

const projectRoot = new URL("../..", import.meta.url).pathname.replace(/\/$/, "");
// The version pinned in test/package.json, not whichever `npx` finds first.
const wrangler = path.join(projectRoot, "test/node_modules/.bin/wrangler");

/**
 * Limits switched off by default so each scenario states exactly the gate it
 * exercises; `wrangler.toml` carries the production defaults.
 */
export const QUIET_LIMITS = {
  CONN_MAX_PER_IP: 0,
  CONN_MAX_PER_ASN: 0,
  CONN_IDLE_TIMEOUT_SECONDS: 0,
  CONN_SWEEP_SECONDS: 0,
  CONN_EVICT_MIN_IDLE_SECONDS: 3600,
  QUOTA_DAILY_PERCENT_PER_IP: 0,
  QUOTA_DAILY_PERCENT_PER_ASN: 0,
};

/** How long a relay may take to answer its first request, by default. */
const START_TIMEOUT_MS = 60_000;

/**
 * Runs `fn` with a fresh state directory and removes it afterwards. For
 * scenarios that restart a relay on the same storage.
 */
export async function withStateDir(name, fn) {
  const dir = await mkdtemp(path.join(tmpdir(), `mekhala-${name}-`));
  try {
    return await fn(dir);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

/** How long a shut-down relay may keep its port before it is killed. */
const STOP_TIMEOUT_MS = 5_000;

/**
 * PIDs of the processes holding anything on `port`, excluding this one.
 *
 * `lsof` also reports the test process's own keep-alive connection to an
 * earlier relay on the same port, and killing that kills the test.
 */
function portHolders(port) {
  let output = "";
  try {
    output = execSync(`lsof -ti :${port}`, {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
  } catch (e) {
    // Either nothing holds the port or the machine has no `lsof`; nothing to
    // kill in both cases.
    return [];
  }
  return [...new Set(output.trim().split(/\s+/).filter(Boolean))]
    .map(Number)
    .filter((pid) => pid !== process.pid);
}

/**
 * Kills whatever still holds `port` and resolves true once it is clear.
 *
 * A relay left behind by an interrupted run keeps the next `wrangler dev` from
 * binding, and wrangler waits on a bound port instead of reporting the
 * conflict, so the port is cleared before every start rather than trusted.
 */
async function freePort(port, timeoutMs = STOP_TIMEOUT_MS) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const holders = portHolders(port);
    if (holders.length === 0) {
      return true;
    }
    for (const pid of holders) {
      try {
        process.kill(pid, "SIGKILL");
      } catch (e) {
        // Already gone.
      }
    }
    await wait(100);
  }
  return portHolders(port).length === 0;
}

/**
 * Starts a private `wrangler dev` on `port` with the given vars, runs `fn`
 * against it, and always stops it again.
 *
 * `persistTo` points the relay at a given state directory, for scenarios that
 * restart on the same storage; without it the relay gets a fresh temporary
 * one, so nothing from another test or an earlier run can leak in. `fn`
 * receives `log`, which returns everything the server has
 * printed so far — the only way to observe work the relay does without a
 * client-visible response.
 */
export async function withRelay(
  { port, vars = {}, secret = "limited-test-secret", persistTo, startTimeoutMs = START_TIMEOUT_MS },
  fn,
) {
  if (!persistTo) {
    return withStateDir(`relay-${port}`, (dir) =>
      withRelay({ port, vars, secret, persistTo: dir, startTimeoutMs }, fn),
    );
  }
  // `secret: null` starts a relay with no secret, reached at the root path.
  const path = secret ?? "";
  const httpURL = `http://127.0.0.1:${port}/${path}`;
  const wsURL = `ws://127.0.0.1:${port}/${path}`;

  // Clear the port first: a relay left behind by an interrupted run keeps the
  // new server from binding, and a start that cannot bind hangs rather than
  // fails, which turns into a suite that never finishes.
  if (!(await freePort(port))) {
    throw new Error(`port ${port} is still held by another process`);
  }

  const args = ["dev", "--port", String(port), "--ip", "127.0.0.1"];
  // Info lines on: several tests can observe the relay's work only in its log.
  const defaults = { ...QUIET_LIMITS, LOG_INFO: 1 };
  for (const [key, value] of Object.entries({ ...defaults, ...vars })) {
    args.push("--var", `${key}:${value}`);
  }
  if (secret !== null) {
    args.push("--var", `AUTH_RELAY_SECRET:${secret}`);
  }
  args.push("--persist-to", persistTo);

  console.log(`Starting relay on port ${port} (${JSON.stringify(vars)})...`);
  const server = spawn(wrangler, args, {
    cwd: projectRoot,
    // Its own process group: `wrangler dev` runs as node → workerd, and
    // signalling only the process that was spawned leaves the others behind
    // with the port still bound.
    detached: true,
    stdio: ["ignore", "pipe", "pipe"],
  });

  let output = "";
  server.stdout.on("data", (chunk) => (output += chunk.toString()));
  server.stderr.on("data", (chunk) => (output += chunk.toString()));

  /** Signals the whole tree, falling back to the process if the group is gone. */
  const signalTree = (sig) => {
    try {
      process.kill(-server.pid, sig);
    } catch (e) {
      try {
        server.kill(sig);
      } catch (e2) {
        // Already gone.
      }
    }
  };

  const stop = async () => {
    if (server.exitCode === null && server.signalCode === null) {
      const exited = new Promise((resolve) => server.once("exit", resolve));
      signalTree("SIGTERM");
      const graceful = await Promise.race([exited.then(() => true), wait(2000).then(() => false)]);
      if (!graceful) {
        signalTree("SIGKILL");
        await Promise.race([exited, wait(2000)]);
      }
    }
    // Scenarios reuse ports, and the next start would otherwise bind against a
    // server that is still shutting down.
    await freePort(port);
  };

  try {
    const deadline = Date.now() + startTimeoutMs;
    let ready = false;
    while (Date.now() < deadline) {
      if (server.exitCode !== null) {
        throw new Error(
          `relay on port ${port} exited early (${server.exitCode}):\n${output.slice(-2000)}`,
        );
      }
      try {
        // Bounded: a server that accepts the connection but never answers must
        // not stall the wait for good.
        const resp = await fetch(httpURL, { signal: AbortSignal.timeout(2000) });
        if (resp.status === 404 || resp.status === 200) {
          ready = true;
          break;
        }
      } catch (e) {
        // Not listening yet.
      }
      await wait(500);
    }
    if (!ready) {
      throw new Error(`relay on port ${port} did not start:\n${output.slice(-2000)}`);
    }
    console.log("Relay is up.");

    try {
      await fn({ httpURL, wsURL, log: () => output });
    } catch (e) {
      // The caller sees only the error; this relay's own output is the only
      // record of what it did, and it is discarded once the relay stops.
      console.error(`--- relay on port ${port}: last output ---\n${output.slice(-4000)}\n---`);
      throw e;
    }
  } finally {
    await stop();
  }
}
