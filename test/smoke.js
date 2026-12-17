// Post-deploy smoke test: checks the relay that is actually deployed, which
// local workerd cannot stand in for (real storage limits, real hibernation,
// the custom domain, the deployed secret).
//
//   AUTH_RELAY_SECRET=<secret> node test/smoke.js <host>
//
// Run it by hand after a deploy. It uses three connections from this machine
// and one throwaway wallet key, and deletes the info event it published.
// SMOKE_IDLE_SECONDS (default 30) sets how long the connections stay silent
// so the Durable Object can hibernate before the last round trip.

import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";
import { NWCClient, NWCWalletService, NWCWalletServiceKeyPair } from "@getalby/sdk/nwc";
import { check } from "./lib/assert.js";
import { now } from "./lib/nostr.js";
import { wait } from "./lib/poll.js";
import { connect, publish, query, waitForEose, waitForMessage } from "./lib/ws.js";

const CALL_TIMEOUT_MS = 30_000;
const ALIAS = "mekhala-smoke";

const host = (process.argv[2] ?? "")
  .replace(/^(https?|wss?):\/\//, "")
  .replace(/\/.*$/, "");
if (!host) {
  console.error("usage: AUTH_RELAY_SECRET=<secret> node test/smoke.js <host>");
  process.exit(2);
}
const secret = process.env.AUTH_RELAY_SECRET ?? "";
const idleSeconds = Number(process.env.SMOKE_IDLE_SECONDS ?? 30);
check(Number.isInteger(idleSeconds) && idleSeconds >= 0, "SMOKE_IDLE_SECONDS must be a whole number");

const local = host.startsWith("localhost") || host.startsWith("127.0.0.1");
const httpBase = `${local ? "http" : "https"}://${host}`;
const relayUrl = `${local ? "ws" : "wss"}://${host}/${secret}`;
const hexKey = (sk) => Buffer.from(sk).toString("hex");

async function withTimeout(promise, ms, label) {
  let timer;
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(`timeout: ${label}`)), ms);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

async function checkNip11() {
  const response = await fetch(`${httpBase}/${secret}`, {
    headers: { Accept: "application/nostr+json" },
  });
  check(
    response.status === 200,
    `NIP-11 answered ${response.status}; is AUTH_RELAY_SECRET the deployed secret?`,
  );
  const info = await response.json();
  check(info.supported_nips?.includes(47), `NIP-11 does not list NIP-47: ${JSON.stringify(info)}`);
  check(typeof info.limitation?.max_subscriptions === "number", "NIP-11 has no limitation block");
  console.log(`✅ NIP-11 answers as "${info.name ?? "unnamed"}"`);
}

async function checkAccessMode() {
  if (!secret) {
    console.log("⚠️  AUTH_RELAY_SECRET is not set: testing the relay as public");
    return;
  }
  const response = await fetch(`${httpBase}/`);
  check(response.status === 404, `the root path answered ${response.status}, expected 404 on a private relay`);
  console.log("✅ The root path answers 404, so the relay is private");
}

function infoEvent(walletSk) {
  return finalizeEvent(
    {
      kind: 13194,
      created_at: now(),
      tags: [
        ["encryption", "nip04 nip44_v2"],
        ["notifications", ""],
      ],
      content: "get_info",
    },
    walletSk,
  );
}

/** One event reaches at most 10 subscriptions of a connection. */
async function checkDeliveryCap(ws) {
  const target = getPublicKey(generateSecretKey());
  for (let i = 0; i < 11; i++) {
    const subId = `smoke-cap-${i}`;
    const eose = waitForEose(ws, subId, 10_000);
    ws.send(JSON.stringify(["REQ", subId, { kinds: [23194], "#p": [target] }]));
    await eose;
  }

  let delivered = 0;
  const count = (data) => {
    const [type, subId] = JSON.parse(data.toString());
    if (type === "EVENT" && subId.startsWith("smoke-cap-")) delivered += 1;
  };
  ws.on("message", count);
  const request = { kind: 23194, created_at: now(), tags: [["p", target]], content: "smoke" };
  await publish(ws, finalizeEvent(request, generateSecretKey()));
  // The relay answers in order, so this EOSE comes after every delivery.
  await query(ws, "smoke-barrier", { kinds: [13194], authors: [target] });
  ws.off("message", count);
  check(delivered === 10, `one event reached ${delivered} of 11 subscriptions, expected 10`);
  console.log("✅ One event reaches at most 10 subscriptions of a connection");
}

/** Deletes `info` by its address, next to an `e` tag that names another event. */
async function checkDeletion(ws, info, walletSk) {
  const isCached = async () => {
    const left = await query(ws, "smoke-cleanup", { kinds: [13194], authors: [info.pubkey] });
    return left.length > 0;
  };
  const remove = (tags) =>
    publish(ws, finalizeEvent({ kind: 5, created_at: now(), tags, content: "" }, walletSk));

  await remove([
    ["e", "0".repeat(64)],
    ["a", `13194:${info.pubkey}:`],
  ]);
  if (await isCached()) {
    await remove([["e", info.id]]);
    const after = (await isCached()) ? "and by its id" : "but not by its id";
    throw new Error(`the smoke info event survived a deletion by its address ${after}`);
  }
  console.log("✅ The smoke test's info event was deleted by its address");
}

/** The relay must answer a close; without that the client waits and sees 1006. */
async function checkClose(ws) {
  const closed = new Promise((resolve) => ws.once("close", resolve));
  ws.close(1000);
  const code = await withTimeout(closed, 5_000, "the relay's answer to a close");
  check(code === 1000, `the connection closed with ${code}, expected 1000`);
  console.log("✅ The relay answers a close with 1000");
}

async function run() {
  console.log(`Smoke test against ${httpBase} (${secret ? "private" : "public"})\n`);
  await checkNip11();
  await checkAccessMode();

  const walletSk = generateSecretKey();
  const walletPk = getPublicKey(walletSk);
  const appSk = generateSecretKey();
  const appPk = getPublicKey(appSk);

  const observer = await connect(relayUrl);
  let observerClosed = false;
  observer.on("close", () => {
    observerClosed = true;
  });
  const walletService = new NWCWalletService({ relayUrls: [relayUrl] });
  const client = new NWCClient({ relayUrls: [relayUrl], secret: hexKey(appSk), walletPubkey: walletPk });
  let info;
  let calls = 0;

  try {
    info = infoEvent(walletSk);
    await publish(observer, info);

    const unsubscribe = await withTimeout(
      walletService.subscribe(new NWCWalletServiceKeyPair(hexKey(walletSk), appPk), {
        getInfo: async () => {
          calls += 1;
          return { result: { alias: ALIAS, methods: ["get_info"] }, error: undefined };
        },
      }),
      CALL_TIMEOUT_MS,
      "wallet subscribe",
    );

    const discovered = await withTimeout(client.getWalletServiceInfo(), CALL_TIMEOUT_MS, "info discovery");
    check(discovered.capabilities.includes("get_info"), `info event not found: ${JSON.stringify(discovered)}`);
    console.log("✅ The wallet's info event is found by its author");

    const first = await withTimeout(client.getInfo(), CALL_TIMEOUT_MS, "first get_info");
    check(first.alias === ALIAS, `first get_info answered ${JSON.stringify(first)}`);
    console.log("✅ get_info goes from the app to the wallet and back");

    // A subscription on a raw socket: the SDK reconnects silently, so only
    // this socket shows whether a connection survived the silence.
    observer.send(JSON.stringify(["REQ", "smoke-requests", { kinds: [23194], "#p": [walletPk] }]));
    await waitForEose(observer, "smoke-requests", 10_000);

    console.log(`… all connections silent for ${idleSeconds}s so the relay can hibernate`);
    await wait(idleSeconds * 1000);
    check(!observerClosed, "the relay closed a connection that holds a subscription while it was silent");

    const seen = waitForMessage(
      observer,
      (msg) => msg[0] === "EVENT" && msg[1] === "smoke-requests",
      CALL_TIMEOUT_MS,
      "the request on the connection that stayed open",
    );
    const second = await withTimeout(client.getInfo(), CALL_TIMEOUT_MS, "get_info after the silence");
    check(second.alias === ALIAS, `get_info after the silence answered ${JSON.stringify(second)}`);
    await seen;
    check(calls === 2, `the wallet answered ${calls} requests, expected 2`);
    console.log("✅ After the silence, requests still reach the connections that stayed open");

    unsubscribe();
  } finally {
    client.close();
    await wait(250);
    walletService.close();
  }

  // Before the other checks, so a failure there leaves nothing behind.
  await checkDeletion(observer, info, walletSk);
  await checkDeliveryCap(observer);
  await checkClose(observer);
}

try {
  await run();
  console.log("\n✅ Smoke test passed");
  process.exit(0);
} catch (err) {
  // The SDK may put the relay URL, with its secret, into an error message.
  const message = secret ? String(err?.message ?? err).replaceAll(secret, "<secret>") : String(err?.message ?? err);
  console.error(`\n❌ Smoke test failed: ${message}`);
  process.exit(1);
}
