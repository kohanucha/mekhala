import { check } from "../../lib/assert.js";
import { PORTS } from "../../lib/ports.js";
import { withRelay, connect, wait } from "../../lib/relay.js";

/**
 * Without `LOG_INFO` the relay logs warnings and errors only, so routine
 * lines cannot use up the log quota those need. That includes every frame it
 * refuses, since a client decides how many of those it sends. The harness
 * turns info on for every other relay; this one sets it off, as production
 * leaves it.
 */
export async function testInfoLogsOffByDefault() {
  console.log("\n--- Testing that info logs are off without LOG_INFO ---");

  const filter = { kinds: [23195], authors: ["0".repeat(64)] };
  const unsigned = { kind: 23194, created_at: 1, tags: [], content: "", pubkey: "", id: "", sig: "" };
  const frames = [
    JSON.stringify(["REQ", "s", filter]),
    JSON.stringify(["REQ", "one-too-many", filter]),
    "not json",
    JSON.stringify(["EVENT", unsigned]),
    Buffer.from([1, 2, 3]),
    "x".repeat(128 * 1024 + 1),
  ];
  const vars = { LOG_INFO: 0, SUB_MAX_PER_CONN: 1, CONN_MAX_MESSAGES_PER_MINUTE: frames.length };

  await withRelay({ port: PORTS.logLevel, vars }, async ({ wsURL, log }) => {
    const ws = await connect(wsURL);
    let answers = 0;
    ws.on("message", () => (answers += 1));
    frames.forEach((frame) => ws.send(frame));
    // The subscription raised the budget by 20: spend those on frames that
    // get no answer.
    for (let i = 0; i < 20; i += 1) ws.send(JSON.stringify(["CLOSE", `filler-${i}`]));
    // One frame over the budget, for a warning after the others: once it is in
    // the log their lines would be too, since one Durable Object writes them
    // in order.
    ws.send("over the budget");
    const warning = `exceeded ${frames.length + 20} messages in a window`;
    const deadline = Date.now() + 10_000;
    while (!log().includes(warning) && Date.now() < deadline) {
      await wait(250);
    }
    check(log().includes(warning), "the warning was not logged");
    check(answers === frames.length + 1, `the relay answered ${answers} of ${frames.length + 1} frames`);
    const routine = [
      "RECV REQ",
      "sub rejected",
      "parse failed",
      "EVENT rejected",
      "binary message not supported",
      "message too large",
    ];
    const logged = routine.filter((line) => log().includes(line));
    check(logged.length === 0, `logged with LOG_INFO off: ${logged.join(", ")}`);
    console.log("✅ Warnings are logged; info lines and refused frames are not.");
    ws.close();
  });
}
