import { check } from "../../lib/assert.js";
import { PORTS } from "../../lib/ports.js";
import { waitForEose } from "../../lib/ws.js";
import { withRelay, connect, wait } from "../../lib/relay.js";

/**
 * Without `LOG_INFO` the relay logs warnings and errors only, so routine
 * lines cannot use up the log quota those need. The harness turns info on
 * for every other relay; this one sets it off, as production leaves it.
 */
export async function testInfoLogsOffByDefault() {
  console.log("\n--- Testing that info logs are off without LOG_INFO ---");

  await withRelay({ port: PORTS.logLevel, vars: { LOG_INFO: 0 } }, async ({ wsURL, log }) => {
    const ws = await connect(wsURL);
    ws.send(JSON.stringify(["REQ", "s", { kinds: [23195], authors: ["0".repeat(64)] }]));
    await waitForEose(ws, "s");
    // A warning after the REQ: once it is in the log, the REQ's info line
    // would be too, since one Durable Object writes both in order.
    ws.send(Buffer.from([1, 2, 3]));
    const deadline = Date.now() + 10_000;
    while (!log().includes("binary message not supported") && Date.now() < deadline) {
      await wait(250);
    }
    check(log().includes("binary message not supported"), "the warning was not logged");
    check(!log().includes("RECV REQ"), "an info line was logged with LOG_INFO off");
    console.log("✅ Warnings are logged; info lines are not.");
    ws.close();
  });
}
