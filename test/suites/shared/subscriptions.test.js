import { WebSocket } from "ws";
import { RELAY_URL } from "../../lib/env.js";
import { until } from "../../lib/poll.js";
import { closedReason, publish, waitForMessage } from "../../lib/ws.js";
import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";

/**
 * A `CLOSE` for a subscription that never existed is ignored: no answer, the
 * socket stays open and keeps working.
 */
export async function testCloseNonExistentSub() {
  console.log("\n--- Testing CLOSE on Non-Existent Subscription ---");
  const ws = new WebSocket(RELAY_URL);
  await new Promise((resolve, reject) => {
    ws.on("open", resolve);
    ws.on("error", reject);
  });
  try {
    const answers = [];
    ws.on("message", (data) => answers.push(JSON.parse(data.toString())));
    ws.send(JSON.stringify(["CLOSE", "never-created-sub"]));
    await new Promise((resolve) => setTimeout(resolve, 1000));
    if (answers.length > 0) {
      throw new Error(`CLOSE of an unknown subscription got an answer: ${JSON.stringify(answers)}`);
    }
    if (ws.readyState !== WebSocket.OPEN) {
      throw new Error("CLOSE of an unknown subscription closed the socket");
    }

    const author = getPublicKey(generateSecretKey());
    ws.send(JSON.stringify(["REQ", "after-close", { kinds: [23194], authors: [author] }]));
    await until(() => answers.some((m) => m[0] === "EOSE" && m[1] === "after-close"), 5000, "EOSE after the ignored CLOSE");
    console.log("✅ CLOSE on an unknown subscription is ignored and the socket keeps working.");
  } finally {
    ws.close();
  }
}

export async function testReplaceSubscription() {
  console.log("\n--- Testing Replace Subscription (same sub_id) ---");
  const ws = new WebSocket(RELAY_URL);
  const sk = generateSecretKey();
  const pk = getPublicKey(sk);

  return new Promise((resolve, reject) => {
    let eoseCount = 0;
    let eventsAfterReplace = 0;

    ws.on("open", () => {
      ws.send(JSON.stringify(["REQ", "replace-sub", { kinds: [23194], "#p": [pk] }]));
    });

    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());

      if (msg[0] === "EOSE" && msg[1] === "replace-sub") {
        eoseCount++;
        if (eoseCount === 1) {
          ws.send(JSON.stringify(["REQ", "replace-sub", { kinds: [23194], authors: [pk] }]));
        } else if (eoseCount === 2) {
          const eventWithPTag = finalizeEvent({
            kind: 23194,
            created_at: Math.floor(Date.now() / 1000),
            tags: [["p", pk]],
            content: "after-replace",
          }, sk);
          ws.send(JSON.stringify(["EVENT", eventWithPTag]));
        }
      }

      if (msg[0] === "EVENT" && msg[1] === "replace-sub") {
        eventsAfterReplace++;
      }

      if (eoseCount === 2) {
        setTimeout(() => {
          if (eventsAfterReplace === 1) {
            console.log("✅ Subscription replaced correctly (new filter active).");
            ws.close();
            resolve();
          } else {
            reject(new Error(`Expected 1 event after replace, got ${eventsAfterReplace}`));
          }
        }, 1000);
      }
    });

    ws.on("error", reject);
    setTimeout(() => reject(new Error("Replace subscription test timeout")), 5000);
  });
}

export async function testDuplicateEventPublish() {
  console.log("\n--- Testing Duplicate Event Publish (no dedup) ---");
  const appSk = generateSecretKey();
  const appPk = getPublicKey(appSk);
  const subWs = new WebSocket(RELAY_URL);
  const pubWs = new WebSocket(RELAY_URL);

  return new Promise((resolve, reject) => {
    let subOk = false;
    let eventCount = 0;

    subWs.on("open", () => {
      subWs.send(JSON.stringify(["REQ", "dedup-sub", { kinds: [23194], "#p": [appPk] }]));
    });

    subWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EOSE" && msg[1] === "dedup-sub") {
        subOk = true;
        if (pubWs.readyState === WebSocket.OPEN) publishTwice();
      }
      if (msg[0] === "EVENT" && msg[1] === "dedup-sub") {
        eventCount++;
      }
    });

    let publishedTwice = false;
    const publishTwice = () => {
      const event = finalizeEvent({
        kind: 23194,
        created_at: Math.floor(Date.now() / 1000),
        tags: [["p", appPk]],
        content: "dedup-test",
      }, appSk);

      pubWs.send(JSON.stringify(["EVENT", event]));
      pubWs.send(JSON.stringify(["EVENT", event]));
      publishedTwice = true;
    };

    pubWs.on("open", () => {
      if (subOk) publishTwice();
    });

    let okCount = 0;
    pubWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "OK" && msg[2] === true) {
        okCount++;
      }
    });

    setTimeout(() => {
      if (!publishedTwice) {
        reject(new Error("Never published"));
        return;
      }
      if (okCount !== 2) {
        reject(new Error(`Publisher got ${okCount}/2 OKs`));
        return;
      }
      if (eventCount === 2) {
        console.log("✅ Duplicate event accepted twice (no dedup).");
        subWs.close();
        pubWs.close();
        resolve();
      } else {
        reject(new Error(`Subscriber got ${eventCount}/2 events`));
      }
    }, 2000);

    subWs.on("error", reject);
    pubWs.on("error", reject);
    setTimeout(() => reject(new Error("Duplicate event test timeout")), 5000);
  });
}

/// One subscription with 200 routing keys: a Durable Object `put` takes at
/// most 128 entries, so the relay saves this connection in several puts.
/// Local workerd does not enforce that cap (production does); this checks that
/// the split write still saves and routes on the real runtime.
export async function testSubscriptionBeyondOneStorageBatch() {
  console.log("\n--- Testing a Subscription Larger Than One Storage Batch ---");
  // 10 filters (the most a REQ may carry), each 10 authors and 10 `#p`.
  const keys = Array.from({ length: 100 }, () => generateSecretKey());
  const payees = Array.from({ length: 100 }, () => getPublicKey(generateSecretKey()));
  const filters = [];
  for (let i = 0; i < keys.length; i += 10) {
    filters.push({
      kinds: [23194],
      authors: keys.slice(i, i + 10).map((sk) => getPublicKey(sk)),
      "#p": payees.slice(i, i + 10),
    });
  }
  const last = keys[keys.length - 1];
  const subWs = new WebSocket(RELAY_URL);
  const pubWs = new WebSocket(RELAY_URL);
  const event = finalizeEvent({
    kind: 23194,
    created_at: Math.floor(Date.now() / 1000),
    tags: [["p", payees[payees.length - 1]]],
    content: "big-sub",
  }, last);

  return new Promise((resolve, reject) => {
    const finish = (err) => {
      clearTimeout(timer);
      subWs.close();
      pubWs.close();
      err ? reject(err) : resolve();
    };
    const timer = setTimeout(() => finish(new Error("no event for the last author")), 8000);
    const opened = new Promise((r) => pubWs.on("open", r));

    subWs.on("open", () => subWs.send(JSON.stringify(["REQ", "big-sub", ...filters])));
    subWs.on("message", async (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[1] !== "big-sub") return;
      if (msg[0] === "CLOSED") return finish(new Error(`subscription refused: ${msg[2]}`));
      if (msg[0] === "EOSE") {
        await opened;
        pubWs.send(JSON.stringify(["EVENT", event]));
      }
      if (msg[0] === "EVENT" && msg[2].id === event.id) {
        console.log("✅ 200-key subscription saved and routed the last filter's event.");
        finish();
      }
    });
  });
}

/**
 * One REQ must not be able to make the relay hold an unbounded number of
 * filters, or filter values that are not ids or keys.
 */
export async function testRefusedReqShapes() {
  console.log("\n--- Testing REQs the relay refuses ---");
  const ws = new WebSocket(RELAY_URL);
  await new Promise((resolve, reject) => {
    ws.on("open", resolve);
    ws.on("error", reject);
  });
  try {
    const author = getPublicKey(generateSecretKey());
    const filters = Array.from({ length: 11 }, () => ({ kinds: [23194], authors: [author] }));
    ws.send(JSON.stringify(["REQ", "too-many", ...filters]));
    const tooMany = await closedReason(ws, "too-many");
    if (!tooMany.startsWith("invalid: too many filters")) {
      throw new Error(`unexpected reason for 11 filters: ${tooMany}`);
    }
    console.log("✅ A REQ with 11 filters is closed.");

    ws.send(JSON.stringify(["REQ", "not-hex", { kinds: [23194], authors: ["alice"] }]));
    const notHex = await closedReason(ws, "not-hex");
    if (!notHex.startsWith("invalid: filter values")) {
      throw new Error(`unexpected reason for a non-hex author: ${notHex}`);
    }
    console.log("✅ A REQ with a non-hex author is closed.");

    ws.send(JSON.stringify(["REQ", "tagged", { kinds: [23194], authors: [author], "#t": ["x"] }]));
    const tagged = await closedReason(ws, "tagged");
    if (tagged !== "unsupported: filter field #t") {
      throw new Error(`unexpected reason for a #t filter: ${tagged}`);
    }
    console.log("✅ A REQ with a field the relay does not apply is closed.");

    // Storage holds JavaScript numbers. Sent as text so the value reaches the
    // relay exactly; it used to be dropped from the save while the client got
    // EOSE, and the subscription vanished after hibernation.
    ws.send(`["REQ","big-until",{"kinds":[23194],"authors":["${author}"],"until":18446744073709551615}]`);
    const bigUntil = await closedReason(ws, "big-until");
    if (!bigUntil.endsWith("could not save subscription")) {
      throw new Error(`unexpected reason for an until past 2^53: ${bigUntil}`);
    }
    console.log("✅ A REQ whose until storage cannot hold is closed.");

    // Alby's js-sdk sends the request even after its REQ was closed. Routing
    // it would let the wallet pay while the app never sees the response.
    const pay = (content) =>
      finalizeEvent(
        { kind: 23194, created_at: Math.floor(Date.now() / 1000), tags: [["p", author]], content },
        generateSecretKey(),
      );
    const refused = pay("refused");
    const ok = waitForMessage(ws, (msg) => msg[1] === refused.id, 5000, "OK for the request");
    ws.send(JSON.stringify(["EVENT", refused]));
    const [, , accepted, reason] = await ok;
    if (accepted || !reason.startsWith("error: request not sent to the wallet")) {
      throw new Error(`a request whose response cannot arrive was answered: ${accepted} ${reason}`);
    }

    const answered = pay("answered");
    ws.send(JSON.stringify(["REQ", "answer", { kinds: [23195], authors: [author], "#e": [answered.id] }]));
    await waitForMessage(ws, (msg) => msg[0] === "EOSE" && msg[1] === "answer", 5000, "EOSE");
    await publish(ws, answered);
    console.log("✅ A request is routed only if its response can arrive.");
  } finally {
    ws.close();
  }
}
