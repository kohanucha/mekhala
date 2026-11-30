import { WebSocket } from "ws";
import { RELAY_URL } from "./env.js";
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
    const deadline = Date.now() + 5000;
    while (!answers.some((m) => m[0] === "EOSE" && m[1] === "after-close")) {
      if (Date.now() > deadline) throw new Error("no EOSE after the ignored CLOSE");
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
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

/** Resolves with the reason of the `CLOSED` the relay sends for `subId`. */
function closedReason(ws, subId, ms = 5000) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`no answer for ${subId}`)), ms);
    const handler = (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[1] !== subId) return;
      clearTimeout(timer);
      ws.off("message", handler);
      if (msg[0] === "CLOSED") resolve(msg[2]);
      else reject(new Error(`${subId}: expected CLOSED, got ${msg[0]}`));
    };
    ws.on("message", handler);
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
    if (!tooMany.startsWith("too many filters")) {
      throw new Error(`unexpected reason for 11 filters: ${tooMany}`);
    }
    console.log("✅ A REQ with 11 filters is closed.");

    ws.send(JSON.stringify(["REQ", "not-hex", { kinds: [23194], authors: ["alice"] }]));
    const notHex = await closedReason(ws, "not-hex");
    if (!notHex.startsWith("invalid filter value")) {
      throw new Error(`unexpected reason for a non-hex author: ${notHex}`);
    }
    console.log("✅ A REQ with a non-hex author is closed.");
  } finally {
    ws.close();
  }
}
