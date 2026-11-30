import { WebSocket } from "ws";
import { RELAY_URL } from "../../lib/env.js";
import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";
import { publish, query } from "../../lib/ws.js";

export async function testInfoEventRetrieval() {
  console.log("\n--- Simulating Alby Go: Wallet Info Event (kind 13194) Retrieval ---");

  const walletSk = generateSecretKey();
  const walletPk = getPublicKey(walletSk);
  const ws = new WebSocket(RELAY_URL);

  return new Promise((resolve, reject) => {
    let infoEventId = null;

    ws.on("open", () => {
      console.log("  Connected. Publishing info event (kind 13194)...");

      const infoEvent = finalizeEvent({
        kind: 13194,
        created_at: Math.floor(Date.now() / 1000),
        tags: [["encryption", "nip44_v2"]],
        content: "pay_invoice make_invoice get_balance get_info",
      }, walletSk);
      infoEventId = infoEvent.id;
      ws.send(JSON.stringify(["EVENT", infoEvent]));

      ws.send(JSON.stringify(["REQ", "info-test", {
        kinds: [13194],
        authors: [walletPk],
      }]));
    });

    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      console.log("  Received:", msg[0], msg[1] || "");

      if (msg[0] === "OK" && msg[1] === infoEventId) {
        console.log("  ✅ Info event published (OK).");
      }

      if (msg[0] === "EVENT" && msg[1] === "info-test") {
        if (msg[2].kind === 13194) {
          console.log("✅ Alby Go simulation: info event (kind 13194) retrieved successfully.");
          ws.close();
          resolve();
        }
      }

      if (msg[0] === "EOSE" && msg[1] === "info-test") {
        console.log("  EOSE received (subscription active).");
      }
    });

    ws.on("error", reject);
    setTimeout(() => {
      ws.close();
      reject(new Error(
        "FAIL: Info event (kind 13194) was NOT retrieved. "
        + "Publish succeeded (OK) but REQ returned no EVENT. "
        + "Check: wallet registry caching, filter matching, or subscription routing."
      ));
    }, 5000);
  });
}

export async function testAppAliasInfoNotReplayed() {
  console.log("\n--- info replay for a #p-only (wallet-auth) subscription ---");

  const walletSk = generateSecretKey();
  const walletPk = getPublicKey(walletSk);
  const appPk = getPublicKey(generateSecretKey());

  // 1. Wallet publishes its info event addressed to an app through a p tag.
  const publisher = new WebSocket(RELAY_URL);
  await new Promise((resolve, reject) => {
    const sentinel = setTimeout(() => {
      publisher.close();
      reject(new Error("info publish timeout"));
    }, 5000);
    publisher.on("open", () => {
      const info = finalizeEvent({
        kind: 13194,
        created_at: Math.floor(Date.now() / 1000),
        tags: [["encryption", "nip44_v2"], ["p", appPk]],
        content: "pay_invoice get_info",
      }, walletSk);
      publisher.send(JSON.stringify(["EVENT", info]));
    });
    publisher.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "OK" && msg[2] === true) {
        clearTimeout(sentinel);
        resolve();
      }
    });
    publisher.on("error", (e) => { clearTimeout(sentinel); reject(e); });
  });
  publisher.close();

  // 2. A #p-only subscription names the app, not the wallet. The relay caches
  //    info events by author only, so this replays nothing and just EOSEs.
  const app = new WebSocket(RELAY_URL);
  try {
    await new Promise((resolve, reject) => {
      const sentinel = setTimeout(() => {
        reject(new Error("timed out waiting for EOSE"));
      }, 5000);
      const events = [];
      app.on("open", () => {
        app.send(JSON.stringify(["REQ", "app-info", { kinds: [13194], "#p": [appPk] }]));
      });
      app.on("message", (data) => {
        const msg = JSON.parse(data.toString());
        if (msg[0] === "EVENT" && msg[1] === "app-info") events.push(msg[2]);
        if (msg[0] === "EOSE" && msg[1] === "app-info") {
          clearTimeout(sentinel);
          try {
            if (events.length !== 0) {
              throw new Error(
                `#p-only discovery replayed ${events.length} event(s); ` +
                  `info events are cached by author only`,
              );
            }
            console.log("  ✅ #p-only discovery replayed nothing (author-only cache).");
            resolve();
          } catch (err) {
            reject(err);
          }
        }
      });
      app.on("error", (e) => { clearTimeout(sentinel); reject(e); });
    });
  } finally {
    app.close();
  }

  // 3. The author-scoped filter still serves the same cached event.
  const author = new WebSocket(RELAY_URL);
  try {
    await new Promise((resolve, reject) => {
      const sentinel = setTimeout(() => {
        reject(new Error("authors replay timed out"));
      }, 5000);
      author.on("open", () => {
        author.send(JSON.stringify(["REQ", "author-info", { kinds: [13194], authors: [walletPk] }]));
      });
      author.on("message", (data) => {
        const msg = JSON.parse(data.toString());
        if (
          msg[0] === "EVENT" &&
          msg[1] === "author-info" &&
          msg[2].kind === 13194 &&
          msg[2].pubkey === walletPk
        ) {
          clearTimeout(sentinel);
          console.log("  ✅ authors filter still replays the cached info event.");
          resolve();
        }
      });
      author.on("error", (e) => { clearTimeout(sentinel); reject(e); });
    });
  } finally {
    author.close();
  }
}

export async function testInfoEventCaching() {
  console.log(
    "\n--- Testing NIP-47 Info Event Caching (Memory Persistence) ---",
  );

  const walletSk = generateSecretKey();
  const walletPk = getPublicKey(walletSk);

  const walletWs = new WebSocket(RELAY_URL);
  await new Promise((resolve, reject) => {
    walletWs.on("open", () => {
      const infoEvent = finalizeEvent(
        {
          kind: 13194,
          created_at: Math.floor(Date.now() / 1000),
          tags: [],
          content: "cached_info_test",
        },
        walletSk,
      );
      walletWs.send(JSON.stringify(["EVENT", infoEvent]));
    });

    walletWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "OK" && msg[2] === true) {
        console.log("✅ Wallet received OK for Info Event (13194).");
        resolve();
      }
    });

    walletWs.on("error", reject);
    setTimeout(() => reject(new Error("Wallet publish timeout waiting for OK")), 5000);
  });

  const appWs = new WebSocket(RELAY_URL);
  await new Promise((resolve, reject) => {
    appWs.on("open", () => {
      appWs.send(
        JSON.stringify([
          "REQ",
          "cache-sub",
          { kinds: [13194], authors: [walletPk] },
        ]),
      );
    });

    appWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "cache-sub") {
        if (msg[2].kind === 13194 && msg[2].content === "cached_info_test") {
          console.log("✅ App received cached Info Event (13194) correctly.");
          appWs.close();
          resolve();
        }
      }
    });

    appWs.on("error", reject);
    setTimeout(() => reject(new Error("App cache retrieval timeout")), 5000);
  });

  walletWs.close();
}

export async function testKind13194OK() {
  console.log("\n--- Testing Kind 13194 (Info Event) Produces OK and Broadcast ---");
  const ws = new WebSocket(RELAY_URL);
  const subWs = new WebSocket(RELAY_URL);
  const sk = generateSecretKey();
  const pk = getPublicKey(sk);

  return new Promise((resolve, reject) => {
    let okReceived = false;
    let eventBroadcastReceived = false;
    let eventCached = false;

    subWs.on("open", () => {
      subWs.send(JSON.stringify(["REQ", "sub-13194", { kinds: [13194], authors: [pk] }]));
    });

    subWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "sub-13194") {
        if (msg[2].kind === 13194 && msg[2].content === "ok_test") {
          eventBroadcastReceived = true;
          console.log("✅ Kind 13194 broadcast received by subscriber.");
        }
      }
    });

    ws.on("open", () => {
      setTimeout(() => {
        const infoEvent = finalizeEvent({
          kind: 13194,
          created_at: Math.floor(Date.now() / 1000),
          tags: [],
          content: "ok_test"
        }, sk);

        ws.send(JSON.stringify(["EVENT", infoEvent]));
      }, 500);
    });

    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());

      if (msg[0] === "OK" && msg[2] === true) {
        okReceived = true;
        console.log("✅ Kind 13194 event produced OK message.");
        ws.send(JSON.stringify(["REQ", "info-ok", { kinds: [13194], authors: [pk] }]));
      }

      if (msg[0] === "EVENT" && msg[1] === "info-ok") {
        if (msg[2].kind === 13194 && msg[2].content === "ok_test") {
          eventCached = true;
          console.log("✅ Kind 13194 event was cached and retrievable.");
        }
      }

      if (okReceived && eventCached && eventBroadcastReceived) {
        ws.close();
        subWs.close();
        resolve();
      }
    });

    setTimeout(() => {
      ws.close();
      subWs.close();
      reject(new Error(`Kind 13194 test timeout. OK: ${okReceived}, Cached: ${eventCached}, Broadcast: ${eventBroadcastReceived}`));
    }, 8000);
  });
}

/// Kind 13194 is replaceable: sending an older info event again, which anyone
/// who saw it can do, must not roll the cache back.
export async function testInfoEventNotRolledBack() {
  console.log("\n--- Testing an older info event does not replace a newer one ---");
  const sk = generateSecretKey();
  const pk = getPublicKey(sk);
  const now = Math.floor(Date.now() / 1000);
  const older = finalizeEvent({ kind: 13194, created_at: now - 60, tags: [], content: "pay_invoice" }, sk);
  const newer = finalizeEvent({ kind: 13194, created_at: now, tags: [], content: "pay_invoice get_balance" }, sk);
  const ws = new WebSocket(RELAY_URL);

  // Every send here is valid, including the older event sent again: it is
  // accepted and routed, only not cached. `publish` throws on `OK false`.
  const send = (event) => publish(ws, event, 5000);
  const cached = async () =>
    (await query(ws, "rollback", { kinds: [13194], authors: [pk] }, 5000)).map((event) => event.id);

  await new Promise((resolve, reject) => {
    ws.on("open", resolve);
    ws.on("error", reject);
  });
  try {
    await send(older);
    await send(newer);
    await send(older);
    const ids = await cached();
    if (ids.length !== 1 || ids[0] !== newer.id) {
      throw new Error(`expected the newer info event, got ${JSON.stringify(ids)}`);
    }
    console.log("✅ The older info event sent again did not replace the newer one.");
  } finally {
    ws.close();
  }
}
