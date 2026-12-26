import { WebSocket } from "ws";
import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";
import { check } from "../../lib/assert.js";
import { now } from "../../lib/nostr.js";
import { PORTS } from "../../lib/ports.js";
import { waitForEose, waitForMessage } from "../../lib/ws.js";
import { withRelay, withStateDir, connect, closedWithin, refused, wait } from "../../lib/relay.js";

/** A subscription filter the relay accepts (it needs `authors` or a tag). */
const WALLET_FILTER = { kinds: [13194], authors: ["0".repeat(64)] };

export async function testMessageBudget() {
  console.log("\n--- Testing the per-connection message budget ---");

  // Small enough to spend in a few frames, large enough to be legal traffic.
  const vars = { CONN_MAX_MESSAGES_PER_MINUTE: 6 };

  await withRelay({ port: PORTS.messageBudget, vars }, async ({ wsURL, log }) => {
    const client = await connect(wsURL);
    const notices = [];
    client.on("message", (data) => {
      const message = JSON.parse(data.toString());
      if (message[0] === "NOTICE") notices.push(message[1]);
    });

    // A `CLOSE` for a subscription that was never opened is the cheapest
    // message a client can send, and it used to rewrite the whole connection
    // snapshot. The budget has to count it all the same.
    for (let i = 0; i < 6; i += 1) {
      client.send(JSON.stringify(["CLOSE", `missing-${i}`]));
    }
    await wait(500);

    // The relay logs every REQ it processes. The socket is closed before a
    // refused frame could be answered, so the log is what shows whether the
    // frame over the budget was processed at all.
    client.send(JSON.stringify(["REQ", "one-too-many", WALLET_FILTER]));
    check(
      await closedWithin(client, 5000),
      "a connection over its message budget should have been closed",
    );
    // Log lines arrive late: wait until the last frame inside the budget is
    // logged, then give the refused one the same time to show up.
    const deadline = Date.now() + 10_000;
    while (!log().includes("RECV CLOSE sub=missing-5") && Date.now() < deadline) {
      await wait(250);
    }
    check(log().includes("RECV CLOSE sub=missing-5"), "the frames inside the budget were not logged");
    await wait(1500);
    check(!log().includes("sub=one-too-many"), "the frame over the budget was processed");
    check(
      notices.some((notice) => notice.includes("rate limited")),
      `the relay should say why it closed, got ${JSON.stringify(notices)}`,
    );
    console.log("✅ The message budget closed a client that kept sending.");

    // The budget is per connection, so a reconnect does not inherit it. The
    // connection caps are what bound how often a client can start over.
    const fresh = await connect(wsURL);
    fresh.send(JSON.stringify(["CLOSE", "fresh"]));
    await wait(500);
    check(
      fresh.readyState === WebSocket.OPEN,
      "a new connection must start with a fresh message budget",
    );
    fresh.close();
    console.log("✅ A new connection starts with a fresh budget.");

    // A client may ignore the close and keep sending. Each frame used to add
    // a warning to the log, whose daily quota is shared by the whole relay.
    const warnings = () => log().split("exceeded 6 messages").length - 1;
    const before = warnings();
    const stubborn = await connect(wsURL);
    stubborn.pause();
    for (let i = 0; i < 30; i += 1) {
      stubborn.send(JSON.stringify(["CLOSE", `stubborn-${i}`]));
    }
    const warned = Date.now() + 10_000;
    while (warnings() === before && Date.now() < warned) {
      await wait(250);
    }
    await wait(1500);
    check(warnings() === before + 1, `expected one warning, saw ${warnings() - before}`);
    stubborn.terminate();
    console.log("✅ Frames sent after the close are dropped without a log line.");
  });
}

/** Each answer to a `REQ` for one new author, which costs 4 rows. */
function reqNewAuthor(ws, subId) {
  const author = getPublicKey(generateSecretKey());
  const answer = waitForMessage(ws, (msg) => msg[1] === subId, 5000, `answer for ${subId}`);
  ws.send(JSON.stringify(["REQ", subId, { kinds: [23195], authors: [author] }]));
  return answer;
}

export async function testDailyWriteBudget() {
  console.log("\n--- Testing the daily quota budget across hibernation ---");

  // 1,200 units: 10 rows written, the frames and the few rows each REQ
  // reads, and room for one REQ more to be refused without spending it all.
  const vars = { QUOTA_DAILY_PERCENT_PER_IP: 0.012 };

  // No secret: the Durable Object logs `public relay` each time it is built,
  // which is what shows that it slept.
  await withRelay({ port: PORTS.writeBudget, vars, secret: null }, async ({ wsURL, log }) => {
    const starts = () => log().split("public relay:").length - 1;
    const home = { "CF-Connecting-IP": "203.0.113.40" };
    const client = await connect(wsURL, home);
    check((await reqNewAuthor(client, "first"))[0] === "EOSE", "the first REQ is within the budget");

    // The usage is saved with the charge; 10 s of silence and it sleeps.
    await wait(17_000);
    check((await reqNewAuthor(client, "second"))[0] === "EOSE", "the second REQ is within the budget");
    const deadline = Date.now() + 10_000;
    while (starts() < 2 && Date.now() < deadline) await wait(250);
    check(starts() === 2, `the relay should have slept once, it started ${starts()} times`);

    const refusal = await reqNewAuthor(client, "third");
    check(
      refusal[0] === "CLOSED" && refusal[2].startsWith("rate-limited: "),
      `usage from before the sleep must count, got ${JSON.stringify(refusal)}`,
    );
    console.log("✅ The usage survived hibernation and the REQ over the budget was refused.");

    // Alby's js-sdk sends the request even after its REQ was closed. Routing it
    // would let the wallet pay with nobody listening for the answer.
    const request = finalizeEvent(
      { kind: 23194, created_at: now(), tags: [["p", "0".repeat(64)]], content: "pay" },
      generateSecretKey(),
    );
    const ok = waitForMessage(client, (msg) => msg[1] === request.id, 5000, "OK for the request");
    client.send(JSON.stringify(["EVENT", request]));
    const [, , accepted, reason] = await ok;
    check(
      !accepted && reason.includes("no subscription would receive its response"),
      `the request must be refused, got ${reason}`,
    );
    console.log("✅ An NWC request whose answer could not be received was refused.");

    // A new connection does not start over; another address is not affected.
    const again = await connect(wsURL, home);
    check((await reqNewAuthor(again, "again"))[0] === "CLOSED", "a reconnect must not reset the budget");
    const neighbour = await connect(wsURL, { "CF-Connecting-IP": "203.0.113.41" });
    check((await reqNewAuthor(neighbour, "other"))[0] === "EOSE", "another address has its own budget");
    console.log("✅ The budget follows the address, not the connection.");

    for (const ws of [client, again, neighbour]) ws.close();
  });
}

/** A deletion naming 10 pubkeys and events: 13 rows read, none written. */
function sendDeletion(ws) {
  const hex = () => getPublicKey(generateSecretKey());
  const tags = [...Array(5)].flatMap(() => [["p", hex()], ["e", hex()]]);
  const event = finalizeEvent({ kind: 5, created_at: now(), tags, content: "" }, generateSecretKey());
  const ok = waitForMessage(ws, (msg) => msg[0] === "OK" && msg[1] === event.id, 5000, "OK for the deletion");
  ws.send(JSON.stringify(["EVENT", event]));
  return ok;
}

export async function testDailyReadBudget() {
  console.log("\n--- Testing that rows read count across hibernation and a close ---");

  // 50 units: a deletion is 5 units and 13 rows read (31), the first of a
  // wake reads one more.
  const vars = { QUOTA_DAILY_PERCENT_PER_IP: 0.0005 };

  await withRelay({ port: PORTS.readBudget, vars, secret: null }, async ({ wsURL, log }) => {
    const starts = () => log().split("public relay:").length - 1;
    const slept = async (times) => {
      const deadline = Date.now() + 10_000;
      while (starts() < times && Date.now() < deadline) await wait(250);
      check(starts() === times, `the relay should have started ${times} times, it started ${starts()}`);
    };

    // Nothing is saved: the socket's attachment carries the units.
    const home = { "CF-Connecting-IP": "203.0.113.50" };
    const client = await connect(wsURL, home);
    check((await sendDeletion(client))[2] === true, "the first deletion is within the share");
    await wait(17_000);
    check((await sendDeletion(client))[2] === true, "the second deletion is within the share");
    await slept(2);
    const [, , accepted, reason] = await sendDeletion(client);
    check(
      !accepted && reason.startsWith("rate-limited: "),
      `reads from before the sleep must count, got ${accepted} ${reason}`,
    );
    console.log("✅ Rows read before a hibernation counted after it.");

    // Refusing frame by frame would still spend a request on each.
    check(await closedWithin(client, 5000), "a spent client's socket must be closed");
    check(await refused(wsURL, home), "a spent address must be refused at connect");
    console.log("✅ A spent client was disconnected and refused a new connection.");

    // A closed socket has no attachment left: its units are saved on close.
    const away = { "CF-Connecting-IP": "203.0.113.51" };
    const leaving = await connect(wsURL, away);
    check((await sendDeletion(leaving))[2] === true, "a deletion within the share");
    leaving.close();
    await wait(17_000);
    check(await refused(wsURL, away), "a close must save the units");
    await slept(3);
    console.log("✅ Rows read by a closed connection counted after a hibernation.");
  });
}

export async function testMessageLimitFollowsSubscriptions() {
  console.log("\n--- Testing that the message limit grows with subscriptions ---");

  // 6 frames a minute, and 20 more for each subscription.
  const vars = { CONN_MAX_MESSAGES_PER_MINUTE: 6 };

  await withRelay({ port: PORTS.messageLimit, vars, secret: null }, async ({ wsURL, log }) => {
    const client = await connect(wsURL);
    client.send(JSON.stringify(["REQ", "wallet", WALLET_FILTER]));
    await waitForEose(client, "wallet");

    // After a hibernation the count comes from the socket's attachment.
    await wait(17_000);
    for (let i = 0; i < 26; i += 1) {
      client.send(JSON.stringify(["CLOSE", `missing-${i}`]));
    }
    const deadline = Date.now() + 10_000;
    const starts = () => log().split("public relay:").length - 1;
    while (starts() < 2 && Date.now() < deadline) await wait(250);
    check(starts() === 2, `the relay should have slept once, it started ${starts()} times`);
    check(client.readyState === WebSocket.OPEN, "26 frames are within 6 + 20 for one subscription");
    client.send(JSON.stringify(["CLOSE", "one-too-many"]));
    check(await closedWithin(client, 5000), "the 27th frame of the minute must close the socket");
    console.log("✅ A subscription raised the message limit, across a hibernation.");
  });
}
