import { WebSocket } from "ws";
import { RELAY_URL } from "../../lib/env.js";
import { withRelay, connect, refused } from "../../lib/relay.js";
import { PORTS } from "../../lib/ports.js";
import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";

async function testRouting(ws, sk, pk) {
  console.log("Testing Event Routing...");
  const event = finalizeEvent(
    {
      kind: 23194,
      created_at: Math.floor(Date.now() / 1000),
      tags: [["p", pk]],
      content: "test routing",
    },
    sk,
  );

  ws.send(JSON.stringify(["EVENT", event]));

  return new Promise((resolve) => {
    const handler = (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "sub-1") {
        if (msg[2].id === event.id) {
          console.log("✅ Event routing passed.");
          ws.off("message", handler);
          ws.close();
          resolve();
        }
      }
    };
    ws.on("message", handler);
  });
}

export async function testRelay() {
  const ws = new WebSocket(RELAY_URL);

  const sk = generateSecretKey();
  const pk = getPublicKey(sk);
  let eventKind3;
  let badSigEvent;
  let eventNoPTag;

  return new Promise((resolve, reject) => {
    ws.on("open", async () => {
      console.log("Connected to relay.");

      console.log("Testing Stateless REQ...");
      ws.send(JSON.stringify(["REQ", "sub-1", { kinds: [23194], "#p": [pk] }]));

      console.log("Testing Signature Rejection...");
      // A real event with one signature byte flipped: the id still matches,
      // so only the signature check can refuse it.
      badSigEvent = finalizeEvent(
        { kind: 23194, created_at: Math.floor(Date.now() / 1000), tags: [["p", pk]], content: "invalid" },
        sk,
      );
      const lastByte = (parseInt(badSigEvent.sig.slice(-2), 16) ^ 1).toString(16).padStart(2, "0");
      badSigEvent.sig = badSigEvent.sig.slice(0, -2) + lastByte;
      ws.send(JSON.stringify(["EVENT", badSigEvent]));

      console.log("Testing P-tag Enforcement...");
      eventNoPTag = finalizeEvent(
        {
          kind: 23194,
          created_at: Math.floor(Date.now() / 1000),
          tags: [],
          content: "",
        },
        sk,
      );
      ws.send(JSON.stringify(["EVENT", eventNoPTag]));

      console.log("Testing Restricted Kinds (Kind 1)...");
      eventKind3 = finalizeEvent(
        {
          kind: 1,
          created_at: Math.floor(Date.now() / 1000),
          tags: [],
          content: "",
        },
        sk,
      );
      ws.send(JSON.stringify(["EVENT", eventKind3]));
    });

    let eoseReceived = false;
    let sigRejected = false;
    let pTagRejected = false;
    let kind3Rejected = false;
    let routingTested = false;

    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      console.log(
        "Received:",
        msg[0],
        msg[1] || "",
        msg[2] !== undefined ? msg[2] : "",
      );

      if (msg[0] === "EOSE" && msg[1] === "sub-1") {
        eoseReceived = true;
        console.log("✅ Stateless REQ passed.");
      }

      if (msg[0] === "OK") {
        if (eventKind3 && msg[1] === eventKind3.id && msg[2] === false) {
          kind3Rejected = true;
          console.log("✅ Restricted kind rejection passed.");
        }

        if (badSigEvent && msg[1] === badSigEvent.id) {
          if (msg[2] !== false || msg[3] !== "invalid: signature verification failed") {
            reject(new Error(`bad signature answered ${JSON.stringify(msg)}`));
            return;
          }
          sigRejected = true;
          console.log("✅ Bad signature rejected.");
        }

        if (eventNoPTag && msg[1] === eventNoPTag.id) {
          if (msg[2] !== false || msg[3] !== "invalid: missing p") {
            reject(new Error(`request without p answered ${JSON.stringify(msg)}`));
            return;
          }
          pTagRejected = true;
          console.log("✅ Request without a p tag rejected.");
        }
      }

      if (eoseReceived && sigRejected && pTagRejected && kind3Rejected && !routingTested) {
        routingTested = true;
        testRouting(ws, sk, pk).then(resolve).catch(reject);
      }
    });

    ws.on("error", reject);
    setTimeout(() => {
      if (!routingTested) reject(new Error("Timeout"));
    }, 5000);
  });
}

export async function testNwcFlow() {
  console.log("\n--- Testing Full NWC Flow (2 Clients: App & Wallet) ---");

  const walletWs = new WebSocket(RELAY_URL);
  const appWs = new WebSocket(RELAY_URL);

  const walletSk = generateSecretKey();
  const walletPk = getPublicKey(walletSk);

  const appSk = generateSecretKey();
  const appPk = getPublicKey(appSk);

  return new Promise((resolve, reject) => {
    let walletEose = false;
    let appEose = false;

    const checkStart = () => {
      if (walletEose && appEose) {
        startFlow();
      }
    };

    walletWs.on("open", () => {
      console.log("Wallet connected.");
      walletWs.send(
        JSON.stringify([
          "REQ",
          "wallet-requests",
          { kinds: [23194], "#p": [walletPk] },
        ]),
      );
    });

    appWs.on("open", () => {
      console.log("App connected.");
      appWs.send(
        JSON.stringify([
          "REQ",
          "app-subs",
          { kinds: [23195, 23196, 23197], "#p": [appPk] },
        ]),
      );
    });

    let requestReceived = false;
    let responseReceived = false;
    let notificationReceived = false;

    const startFlow = () => {
      console.log("Step 1: App sending NWC Request (kind 23194) to Wallet...");
      const reqEvent = finalizeEvent(
        {
          kind: 23194,
          created_at: Math.floor(Date.now() / 1000),
          tags: [["p", walletPk]],
          content: '{"method":"pay_invoice","params":{"invoice":"..."}}',
        },
        appSk,
      );
      appWs.send(JSON.stringify(["EVENT", reqEvent]));
    };

    walletWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EOSE" && msg[1] === "wallet-requests") {
        walletEose = true;
        checkStart();
      }
      if (msg[0] === "EVENT" && msg[1] === "wallet-requests") {
        const event = msg[2];
        if (event.kind === 23194) {
          console.log("✅ Wallet received Request (23194) from App.");
          requestReceived = true;

          console.log(
            "Step 3: Wallet sending Response (23195) & Notification (23197)...",
          );

          const resEvent = finalizeEvent(
            {
              kind: 23195,
              created_at: Math.floor(Date.now() / 1000),
              tags: [
                ["p", appPk],
                ["e", event.id],
              ],
              content: '{"result":{"preimage":"..."}}',
            },
            walletSk,
          );
          walletWs.send(JSON.stringify(["EVENT", resEvent]));

          const notifyEvent = finalizeEvent(
            {
              kind: 23197,
              created_at: Math.floor(Date.now() / 1000),
              tags: [["p", appPk]],
              content: '{"type":"payment_sent","payload":{"invoice":"..."}}',
            },
            walletSk,
          );
          walletWs.send(JSON.stringify(["EVENT", notifyEvent]));
        }
      }
    });

    appWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EOSE" && msg[1] === "app-subs") {
        appEose = true;
        checkStart();
      }
      if (msg[0] === "EVENT" && msg[1] === "app-subs") {
        const event = msg[2];
        if (event.kind === 23195) {
          console.log("✅ App received Response (23195).");
          responseReceived = true;
        } else if (event.kind === 23196 || event.kind === 23197) {
          console.log(`✅ App received Notification (${event.kind}).`);
          notificationReceived = true;
        }

        if (requestReceived && responseReceived && notificationReceived) {
          console.log("✅ All NWC Flow steps completed.");
          walletWs.close();
          appWs.close();
          resolve();
        }
      }
    });

    setTimeout(() => {
      const status = `Eoses: W=${walletEose}, A=${appEose} | Req: ${requestReceived}, Res: ${responseReceived}, Notify: ${notificationReceived}`;
      reject(new Error(`NWC Flow Timeout. Status: ${status}`));
    }, 10000);
  });
}

export async function testStrictValidation() {
  console.log("\n--- Testing Strict NIP-47 Validation ---");
  const ws = new WebSocket(RELAY_URL);

  return new Promise((resolve, reject) => {
    const sk = generateSecretKey();
    const pk = getPublicKey(sk);
    /** Event id → the exact refusal it must get. */
    const expected = new Map();

    ws.on("open", () => {
      console.log("Step 1: Testing rejection of broad NIP-47 REQ...");
      ws.send(JSON.stringify(["REQ", "broad-sub", { kinds: [23194] }]));

      console.log("Step 2: Testing rejection of kind 23195 missing tags...");
      const invalid23195_noE = finalizeEvent(
        {
          kind: 23195,
          created_at: Math.floor(Date.now() / 1000),
          tags: [["p", pk]],
          content: "",
        },
        sk,
      );
      const invalid23195_noP = finalizeEvent(
        {
          kind: 23195,
          created_at: Math.floor(Date.now() / 1000),
          tags: [["e", "123"]],
          content: "",
        },
        sk,
      );
      expected.set(invalid23195_noE.id, "invalid: missing e");
      expected.set(invalid23195_noP.id, "invalid: missing p");
      ws.send(JSON.stringify(["EVENT", invalid23195_noE]));
      ws.send(JSON.stringify(["EVENT", invalid23195_noP]));

      console.log(
        "Step 3: Testing rejection of kind 23196/23197 missing p-tag...",
      );
      const invalid23196 = finalizeEvent(
        {
          kind: 23196,
          created_at: Math.floor(Date.now() / 1000),
          tags: [],
          content: "",
        },
        sk,
      );
      const invalid23197 = finalizeEvent(
        {
          kind: 23197,
          created_at: Math.floor(Date.now() / 1000),
          tags: [],
          content: "",
        },
        sk,
      );
      expected.set(invalid23196.id, "invalid: missing p");
      expected.set(invalid23197.id, "invalid: missing p");
      ws.send(JSON.stringify(["EVENT", invalid23196]));
      ws.send(JSON.stringify(["EVENT", invalid23197]));
    });

    let broadRejected = false;
    const rejected = new Set();

    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());

      if (msg[0] === "CLOSED" && msg[1] === "broad-sub") {
        console.log("✅ Broad REQ rejected.");
        broadRejected = true;
      }

      if (msg[0] === "OK" && expected.has(msg[1])) {
        const want = expected.get(msg[1]);
        if (msg[2] !== false || msg[3] !== want) {
          reject(new Error(`expected OK false "${want}", got ${JSON.stringify(msg)}`));
          return;
        }
        rejected.add(msg[1]);
      }

      if (broadRejected && rejected.size === expected.size) {
        console.log("✅ All malformed NIP-47 events rejected.");
        ws.close();
        resolve();
      }
    });

    setTimeout(() => {
      reject(
        new Error(
          `Strict Validation Timeout. Broad: ${broadRejected}, Rejections: ${rejected.size}/${expected.size}`,
        ),
      );
    }, 5000);
  });
}

export async function testMultiClientIsolation() {
  console.log(
    "\n--- Testing Multi-Client Isolation (Cross-Talk Prevention) ---",
  );

  const w1Ws = new WebSocket(RELAY_URL);
  const w2Ws = new WebSocket(RELAY_URL);
  const a1Ws = new WebSocket(RELAY_URL);

  const w1Sk = generateSecretKey();
  const w1Pk = getPublicKey(w1Sk);
  const w2Sk = generateSecretKey();
  const w2Pk = getPublicKey(w2Sk);
  const a1Sk = generateSecretKey();
  const a1Pk = getPublicKey(a1Sk);

  return new Promise((resolve, reject) => {
    let w1Ready = false,
      w2Ready = false,
      a1Ready = false;

    const checkReady = () => {
      if (w1Ready && w2Ready && a1Ready) startTest();
    };

    w1Ws.on("open", () => {
      w1Ws.send(
        JSON.stringify(["REQ", "w1", { kinds: [23194], "#p": [w1Pk] }]),
      );
    });
    w2Ws.on("open", () => {
      w2Ws.send(
        JSON.stringify(["REQ", "w2", { kinds: [23194], "#p": [w2Pk] }]),
      );
    });
    a1Ws.on("open", () => {
      a1Ready = true;
      checkReady();
    });

    let w1Received = false;
    let w2Received = false;

    w1Ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EOSE") {
        w1Ready = true;
        checkReady();
      }
      if (msg[0] === "EVENT") w1Received = true;
    });

    w2Ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EOSE") {
        w2Ready = true;
        checkReady();
      }
      if (msg[0] === "EVENT") w2Received = true;
    });

    const startTest = () => {
      console.log("App 1 sending Request to Wallet 1...");
      const req = finalizeEvent(
        {
          kind: 23194,
          created_at: Math.floor(Date.now() / 1000),
          tags: [["p", w1Pk]],
          content: "test",
        },
        a1Sk,
      );
      a1Ws.send(JSON.stringify(["EVENT", req]));

      setTimeout(() => {
        if (w1Received && !w2Received) {
          console.log(
            "✅ Multi-Client Isolation passed. Wallet 2 did not receive Wallet 1's request.",
          );
          w1Ws.close();
          w2Ws.close();
          a1Ws.close();
          resolve();
        } else {
          reject(
            new Error(`Isolation failed. W1: ${w1Received}, W2: ${w2Received}`),
          );
        }
      }, 1000);
    };

    setTimeout(() => reject(new Error("Isolation test timeout")), 5000);
  });
}

export async function testEdgeCases() {
  console.log("\n--- Testing NWC Edge Cases (Performance & Protocol) ---");
  const ws = new WebSocket(RELAY_URL);
  const sk = generateSecretKey();
  const pk = getPublicKey(sk);

  await new Promise((resolve, reject) => {
    ws.on("open", async () => {
      console.log("Step 1: Testing reference counting with multiple subscriptions...");
      ws.send(JSON.stringify(["REQ", "sub-a", { kinds: [23194], "#p": [pk] }]));
      ws.send(JSON.stringify(["REQ", "sub-b", { kinds: [23194], "#p": [pk] }]));

      console.log("Step 2: Testing signature verification cache...");
      const event = finalizeEvent({
        kind: 23194,
        created_at: Math.floor(Date.now() / 1000),
        tags: [["p", pk]],
        content: "cache-test"
      }, sk);

      ws.send(JSON.stringify(["EVENT", event]));
      ws.send(JSON.stringify(["EVENT", event]));

      resolve();
    });

    let okCount = 0;
    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "OK" && msg[2] === true) {
        okCount++;
        if (okCount === 2) {
          console.log("✅ Signature reuse and multiple subs handled.");
          ws.close();
        }
      }
    });

    setTimeout(() => reject(new Error("Edge case test timeout")), 5000);
  });
}

export async function testMultiConnectionRouting() {
  console.log("\n--- Testing Multi-Connection Routing (every subscriber receives) ---");

  const walletSk = generateSecretKey();
  const walletPk = getPublicKey(walletSk);
  const appSk = generateSecretKey();

  const wallet1Ws = new WebSocket(RELAY_URL);
  await new Promise(r => wallet1Ws.on("open", r));
  console.log("Wallet 1 connected.");
  wallet1Ws.send(JSON.stringify(["REQ", "w1", { kinds: [23194], "#p": [walletPk] }]));
  await new Promise(r => wallet1Ws.on("message", (data) => {
    if (JSON.parse(data.toString())[0] === "EOSE") r();
  }));

  const wallet2Ws = new WebSocket(RELAY_URL);
  await new Promise(r => wallet2Ws.on("open", r));
  console.log("Wallet 2 connected.");
  wallet2Ws.send(JSON.stringify(["REQ", "w2", { kinds: [23194], "#p": [walletPk] }]));
  await new Promise(r => wallet2Ws.on("message", (data) => {
    if (JSON.parse(data.toString())[0] === "EOSE") r();
  }));

  const appWs = new WebSocket(RELAY_URL);
  await new Promise(r => appWs.on("open", r));

  return new Promise((resolve, reject) => {
    let wallet1Received = false;
    let wallet2Received = false;

    const finishIfDone = () => {
      if (wallet1Received && wallet2Received) {
        console.log("✅ Both connections received the request.");
        wallet1Ws.close();
        wallet2Ws.close();
        appWs.close();
        resolve();
      }
    };

    console.log("Sending request from App...");
    const event = finalizeEvent({
      kind: 23194,
      created_at: Math.floor(Date.now() / 1000),
      tags: [["p", walletPk]],
      content: "routing-test"
    }, appSk);
    appWs.send(JSON.stringify(["EVENT", event]));

    wallet1Ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "w1") {
        console.log("✅ Wallet 1 received request.");
        wallet1Received = true;
        finishIfDone();
      }
    });

    wallet2Ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "w2") {
        console.log("✅ Wallet 2 received request.");
        wallet2Received = true;
        finishIfDone();
      }
    });

    setTimeout(
      () => reject(new Error(
        `Multi-connection routing failed. W1: ${wallet1Received}, W2: ${wallet2Received}`
      )),
      5000
    );
  });
}

export async function testRealisticNwcFlow() {
  console.log("\n--- Realistic NWC Flow: Wallet + App via #p discovery ---");

  const walletSk = generateSecretKey();
  const walletPk = getPublicKey(walletSk);
  const appSk = generateSecretKey();
  const appPk = getPublicKey(appSk);

  const TIMEOUT = 10000;

  // Step 1: Wallet connects, publishes info, subscribes for NWC requests
  const walletReady = new Promise((resolve, reject) => {
    const ws = new WebSocket(RELAY_URL);
    const sentinel = setTimeout(() => { ws.close(); reject(new Error("Wallet setup timeout")); }, TIMEOUT);
    ws.on("open", () => {
      const info = finalizeEvent({
        kind: 13194,
        created_at: Math.floor(Date.now() / 1000),
        tags: [["encryption", "nip44_v2"]],
        content: "pay_invoice make_invoice get_balance get_info",
      }, walletSk);
      ws.send(JSON.stringify(["EVENT", info]));
      ws.send(JSON.stringify(["REQ", "wallet-nwc", { kinds: [23194], "#p": [walletPk] }]));
    });
    let haveInfoOk = false;
    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "OK" && msg[2] === true) {
        haveInfoOk = true;
      }
      if (msg[0] === "EOSE" && msg[1] === "wallet-nwc" && haveInfoOk) {
        console.log("  ✅ Wallet: info published + NWC subscription active.");
        clearTimeout(sentinel);
        resolve(ws);
      }
    });
    ws.on("error", (e) => { clearTimeout(sentinel); reject(e); });
  });

  const walletWs = await walletReady;

  // Step 2: App connects, subscribes for info + responses, discovers wallet
  const appWs = new WebSocket(RELAY_URL);

  const appDiscovered = new Promise((resolve, reject) => {
    const sentinel = setTimeout(() => { appWs.close(); reject(new Error("App discovery timeout")); }, TIMEOUT);
    appWs.on("open", () => {
      // Subscribe for info event discovery AND response subscription upfront
      appWs.send(JSON.stringify(["REQ", "app-info", { kinds: [13194], authors: [walletPk] }]));
      appWs.send(JSON.stringify(["REQ", "app-resp", { kinds: [23195], "#p": [appPk] }]));
    });
    appWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      // Handle info event discovery — send NWC request
      if (msg[0] === "EVENT" && msg[1] === "app-info" && msg[2].kind === 13194) {
        clearTimeout(sentinel);
        console.log("  ✅ App: discovered wallet via authors filter.");
        const req = finalizeEvent({
          kind: 23194,
          created_at: Math.floor(Date.now() / 1000),
          tags: [["p", walletPk]],
          content: '{"method":"pay_invoice","params":{"invoice":"lnbc1..."}}',
        }, appSk);
        appWs.send(JSON.stringify(["EVENT", req]));
        console.log("  ✅ App: sent NWC request (kind 23194).");
        resolve();
      }
    });
    appWs.on("error", (e) => { clearTimeout(sentinel); reject(e); });
  });

  // Step 3: Wallet receives NWC request, sends response
  await appDiscovered;
  await new Promise((resolve, reject) => {
    const sentinel = setTimeout(() => reject(new Error("Wallet: no NWC request received")), TIMEOUT);
    walletWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "wallet-nwc" && msg[2].kind === 23194) {
        const reqEvent = msg[2];
        clearTimeout(sentinel);
        console.log("  ✅ Wallet: received NWC request from App.");
        const resp = finalizeEvent({
          kind: 23195,
          created_at: Math.floor(Date.now() / 1000),
          tags: [["p", appPk], ["e", reqEvent.id]],
          content: '{"result":{"preimage":"abc123"}}',
        }, walletSk);
        walletWs.send(JSON.stringify(["EVENT", resp]));
        console.log("  ✅ Wallet: sent NWC response (kind 23195).");
        resolve();
      }
    });
  });

  // Step 4: App receives the response on the "app-resp" subscription
  await new Promise((resolve, reject) => {
    const sentinel = setTimeout(() => reject(new Error("App: no NWC response received")), TIMEOUT);
    appWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "app-resp" && msg[2].kind === 23195) {
        clearTimeout(sentinel);
        console.log("  ✅ App: received NWC response (kind 23195).");
        resolve();
      }
    });
  });

  appWs.close();
  walletWs.close();
  console.log("✅ Realistic NWC flow completed successfully.");
}

export async function testRealisticPaymentFlow() {
  console.log("\n--- Realistic Payment Flow: send (pay_invoice) + receive (make_invoice) ---");

  const walletSk = generateSecretKey();
  const walletPk = getPublicKey(walletSk);
  const aliceSk = generateSecretKey();
  const alicePk = getPublicKey(aliceSk);
  const bobSk = generateSecretKey();
  const bobPk = getPublicKey(bobSk);

  const TIMEOUT = 10000;

  // Step 1: Wallet — publish info, subscribe for NWC requests
  const walletReady = new Promise((resolve, reject) => {
    const ws = new WebSocket(RELAY_URL);
    const sentinel = setTimeout(() => { ws.close(); reject(new Error("Wallet setup timeout")); }, TIMEOUT);
    ws.on("open", () => {
      const info = finalizeEvent({
        kind: 13194, created_at: Math.floor(Date.now() / 1000),
        tags: [["encryption", "nip44_v2"]],
        content: "pay_invoice make_invoice get_balance get_info",
      }, walletSk);
      ws.send(JSON.stringify(["EVENT", info]));
      ws.send(JSON.stringify(["REQ", "wallet-req", { kinds: [23194], "#p": [walletPk] }]));
    });
    let haveOk = false;
    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "OK" && msg[2] === true) haveOk = true;
      if (msg[0] === "EOSE" && msg[1] === "wallet-req" && haveOk) {
        clearTimeout(sentinel); resolve(ws);
      }
    });
    ws.on("error", (e) => { clearTimeout(sentinel); reject(e); });
  });
  const walletWs = await walletReady;
  console.log("  ✅ Wallet: info published + request subscription active.");

  // Connect an app, discover wallet via #p, send NWC request
  // Returns { ws, subId, response, notification } with response/notification
  // as promises that resolve when the respective EVENT arrives.
  async function connectApp(appSk, appPk, method, params) {
    const ws = new WebSocket(RELAY_URL);
    const subId = `sub-${method}`;

    let resolveResp, resolveNotify;
    const response = new Promise(r => { resolveResp = r; });
    const notification = new Promise(r => { resolveNotify = r; });

    const setup = new Promise((resolve, reject) => {
      const sentinel = setTimeout(() => { ws.close(); reject(new Error(`${method} setup timeout`)); }, TIMEOUT);
      ws.on("open", () => {
        ws.send(JSON.stringify(["REQ", `info-${method}`, { kinds: [13194], authors: [walletPk] }]));
        ws.send(JSON.stringify(["REQ", subId, { kinds: [23195, 23196, 23197], "#p": [appPk] }]));
      });
      ws.on("message", (data) => {
        const msg = JSON.parse(data.toString());
        if (msg[0] === "EVENT" && msg[1] === subId) {
          if (msg[2].kind === 23195) resolveResp(msg[2]);
          if (msg[2].kind === 23197) resolveNotify(msg[2]);
        }
        if (msg[0] === "EVENT" && msg[1] === `info-${method}` && msg[2].kind === 13194) {
          clearTimeout(sentinel);
          const req = finalizeEvent({
            kind: 23194, created_at: Math.floor(Date.now() / 1000),
            tags: [["p", walletPk]],
            content: JSON.stringify({ method, params }),
          }, appSk);
          ws.send(JSON.stringify(["EVENT", req]));
          console.log(`  ✅ ${method}: discovered wallet → sent request.`);
          resolve();
        }
      });
      ws.on("error", (e) => { clearTimeout(sentinel); reject(e); });
    });
    await setup;
    return { ws, subId, response, notification };
  }

  // ---- SEND PAYMENT: Alice pays an invoice ----
  console.log("\n  --- Send Payment (pay_invoice) ---");
  const alice = await connectApp(aliceSk, alicePk, "pay_invoice", { invoice: "lnbc1n1p_test_invoice" });

  // Wallet processes Alice's request
  let aliceReqId;
  await new Promise((resolve, reject) => {
    const sentinel = setTimeout(() => reject(new Error("Wallet: no pay_invoice request")), TIMEOUT);
    walletWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "wallet-req" && msg[2].kind === 23194) {
        const event = msg[2];
        aliceReqId = event.id;
        clearTimeout(sentinel);

        const preimage = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        const resp = finalizeEvent({
          kind: 23195, created_at: Math.floor(Date.now() / 1000),
          tags: [["p", alicePk], ["e", event.id]],
          content: JSON.stringify({ result: { preimage } }),
        }, walletSk);
        walletWs.send(JSON.stringify(["EVENT", resp]));

        const notify = finalizeEvent({
          kind: 23197, created_at: Math.floor(Date.now() / 1000),
          tags: [["p", alicePk]],
          content: JSON.stringify({ type: "payment_sent", payload: { preimage } }),
        }, walletSk);
        walletWs.send(JSON.stringify(["EVENT", notify]));

        console.log("  ✅ Wallet: processed pay_invoice → response + notification sent.");
        resolve();
      }
    });
  });

  // Verify Alice's response
  const aliceResp = await alice.response;
  if (!aliceResp.tags.some(t => t[0] === "e" && t[1] === aliceReqId)) {
    alice.ws.close(); walletWs.close();
    throw new Error("Alice pay_invoice response missing e-tag");
  }
  console.log("  ✅ Alice: received pay_invoice response with valid e-tag.");

  // Verify Alice's notification
  const aliceNotify = await alice.notification;
  if (aliceNotify.kind !== 23197) {
    alice.ws.close(); walletWs.close();
    throw new Error("Alice notification has wrong kind");
  }
  console.log("  ✅ Alice: received payment notification (kind 23197).");

  // ---- RECEIVE PAYMENT: Bob requests an invoice ----
  console.log("\n  --- Receive Payment (make_invoice) ---");
  const bob = await connectApp(bobSk, bobPk, "make_invoice", { amount: 21000 });

  let bobReqId;
  await new Promise((resolve, reject) => {
    const sentinel = setTimeout(() => reject(new Error("Wallet: no make_invoice request")), TIMEOUT);
    walletWs.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg[0] === "EVENT" && msg[1] === "wallet-req" && msg[2].kind === 23194) {
        const event = msg[2];
        bobReqId = event.id;
        clearTimeout(sentinel);
        const resp = finalizeEvent({
          kind: 23195, created_at: Math.floor(Date.now() / 1000),
          tags: [["p", bobPk], ["e", event.id]],
          content: JSON.stringify({ result: { invoice: "lnbc210n1p_test_invoice", payment_hash: "abcdef0123456789abcdef0123456789" } }),
        }, walletSk);
        walletWs.send(JSON.stringify(["EVENT", resp]));
        console.log("  ✅ Wallet: processed make_invoice → response sent.");
        resolve();
      }
    });
  });

  const bobResp = await bob.response;
  if (!bobResp.tags.some(t => t[0] === "e" && t[1] === bobReqId)) {
    alice.ws.close(); bob.ws.close(); walletWs.close();
    throw new Error("Bob make_invoice response missing e-tag");
  }
  console.log("  ✅ Bob: received make_invoice response with valid e-tag.");

  alice.ws.close();
  bob.ws.close();
  walletWs.close();
  console.log("✅ Realistic payment flow completed successfully.");
}
