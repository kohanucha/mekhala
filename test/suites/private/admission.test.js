import { WebSocket } from "ws";
import { RELAY_URL } from "../../lib/env.js";
import { withRelay, connect, refused, withStateDir, closedWithin, wait } from "../../lib/relay.js";
import { PORTS } from "../../lib/ports.js";
import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";
import { check } from "../../lib/assert.js";
import { now } from "../../lib/nostr.js";
import { waitForEose, waitForMessage } from "../../lib/ws.js";

export async function testMaxConnections() {
  console.log("\n--- Testing Max Connections (429 Too Many Requests) ---");

  // CONN_EVICT_MIN_IDLE_SECONDS keeps slot reclaiming out of the way: this test is
  // about the cap itself, not about freeing a slot.
  const vars = { CONN_MAX_TOTAL: 3, CONN_EVICT_MIN_IDLE_SECONDS: 3600 };

  await withRelay({ port: PORTS.maxConnections, vars, secret: "limit-test-secret" }, async ({ wsURL }) => {
    const connections = [];
    for (let i = 0; i < 3; i++) {
      connections.push(await connect(wsURL));
    }
    console.log("Opened 3 connections (max capacity reached).");

    if (!(await refused(wsURL))) {
      throw new Error("4th WebSocket connection should have been rejected but succeeded");
    }
    console.log("✅ 4th connection correctly rejected (429 Too Many Requests).");

    for (const ws of connections) {
      ws.close();
    }
  });
}

/** A subscription filter the relay accepts (it needs `authors` or a tag). */
const WALLET_FILTER = { kinds: [13194], authors: ["0".repeat(64)] };

export async function testPerAddressLimits() {
  console.log("\n--- Testing per-address and per-network connection limits ---");

  const vars = { CONN_MAX_PER_IP: 2, CONN_MAX_PER_ASN: 3 };

  await withRelay({ port: PORTS.perAddress, vars }, async ({ wsURL }) => {
    const addressA = { "CF-Connecting-IP": "203.0.113.9" };
    const addressB = { "CF-Connecting-IP": "203.0.113.10" };
    const addressC = { "CF-Connecting-IP": "203.0.113.11" };

    const first = await connect(wsURL, addressA);
    const second = await connect(wsURL, addressA);
    // Subscribed, so neither can be closed to make room.
    for (const ws of [first, second]) {
      ws.send(JSON.stringify(["REQ", "held", WALLET_FILTER]));
      await waitForEose(ws, "held");
    }
    check(
      await refused(wsURL, addressA),
      "a third connection from one address should have been refused",
    );
    console.log("✅ Address limit refused the third connection from the same address.");

    // A different address still fits, but it shares the network with A: the
    // network limit is what stops the next one.
    const third = await connect(wsURL, addressB);
    check(
      await refused(wsURL, addressC),
      "a fourth address in one network should have been refused",
    );
    console.log("✅ Network limit refused another address in the same network.");

    // The caps count live connections, they are not a permanent ban.
    for (const ws of [first, second, third]) ws.close();
    await wait(500);
    const again = await connect(wsURL, addressC);
    check(
      again.readyState === WebSocket.OPEN,
      "a client should be admitted again once its connections are gone",
    );
    again.close();
    console.log("✅ Limits release when the connections close.");
  });
}

/**
 * Alby Go leaves its old connection open on every wallet switch. Those hold no
 * subscription, so a full address gives up one of them instead of refusing.
 */
export async function testFullAddressClosesItsIdleConnection() {
  console.log("\n--- Testing that a full address closes its own idle connection ---");

  // The relay-wide minimum is out of reach, so only the address rule can act.
  const vars = { CONN_MAX_PER_IP: 3, CONN_EVICT_MIN_IDLE_SECONDS: 3600 };

  await withRelay({ port: PORTS.addressReclaim, vars }, async ({ wsURL }) => {
    const home = { "CF-Connecting-IP": "203.0.113.30" };
    const neighbour = await connect(wsURL, { "CF-Connecting-IP": "203.0.113.31" });
    const hub = await connect(wsURL, home);
    hub.send(JSON.stringify(["REQ", "hub", WALLET_FILTER]));
    await waitForEose(hub, "hub");
    const older = await connect(wsURL, home);
    await wait(2000);
    const newer = await connect(wsURL, home);
    check(
      older.readyState === WebSocket.OPEN,
      "an address below its limit must keep its idle connections",
    );
    await wait(3500);

    const first = await connect(wsURL, home);
    check(await closedWithin(older, 3000), "the longest-idle connection should have been closed");
    check(newer.readyState === WebSocket.OPEN, "only one connection should be closed per newcomer");

    const second = await connect(wsURL, home);
    check(await closedWithin(newer, 3000), "the next newcomer should take the other idle slot");
    check(
      await refused(wsURL, home),
      "with only a subscribed and fresh connections left, the address must be refused",
    );
    check(hub.readyState === WebSocket.OPEN, "a subscribed connection must never be closed");
    check(neighbour.readyState === WebSocket.OPEN, "another address must not be touched");
    console.log("✅ A full address gave up its idle connections, oldest first, and nothing else.");

    for (const ws of [neighbour, hub, first, second]) ws.close();
  });
}

export async function testConnectionEviction() {
  console.log("\n--- Testing connection slot reclaiming ---");

  const vars = { CONN_MAX_TOTAL: 4, CONN_EVICT_MIN_IDLE_SECONDS: 2 };

  await withRelay({ port: PORTS.eviction, vars }, async ({ wsURL }) => {
    // Quiet wallets idle longer than the client that can be closed: they must
    // not hide it.
    const wallets = [];
    for (let i = 0; i < 3; i++) {
      const wallet = await connect(wsURL);
      wallet.send(JSON.stringify(["REQ", "evict-wallet", WALLET_FILTER]));
      await waitForEose(wallet, "evict-wallet");
      wallets.push(wallet);
    }

    const idle = await connect(wsURL);
    await wait(3500);

    // The relay is full; reclaiming an idle slot is what lets a real client
    // in instead of turning it away.
    const newcomer = await connect(wsURL);
    check(
      newcomer.readyState === WebSocket.OPEN,
      "a full relay should reclaim an idle slot instead of refusing",
    );
    check(
      await closedWithin(idle, 3000),
      "the idle connection should be the one that was closed",
    );
    check(
      wallets.every((wallet) => wallet.readyState === WebSocket.OPEN),
      "a connection holding a subscription must never be evicted",
    );
    console.log("✅ Full relay reclaimed an idle slot and kept the subscribed wallets.");

    newcomer.close();
    wallets.forEach((wallet) => wallet.close());
  });
}

/**
 * A client that lost its network never answers the close, so its socket stays
 * listed. It must not keep the slot, nor be picked again in place of a client
 * that can still be closed.
 */
export async function testSilentClientFreesItsSlot() {
  console.log("\n--- Testing eviction of a client that never answers the close ---");

  const vars = { CONN_MAX_TOTAL: 2, CONN_EVICT_MIN_IDLE_SECONDS: 3 };

  await withRelay({ port: PORTS.evictionSilentClient, vars }, async ({ wsURL, log }) => {
    const silent = await connect(wsURL);
    silent.pause();
    await wait(1500);
    const idle = await connect(wsURL);
    await wait(4000);

    const first = await connect(wsURL);
    check(idle.readyState === WebSocket.OPEN, "the silent client was idle the longest, so it goes first");
    const second = await connect(wsURL);
    check(await closedWithin(idle, 3000), "the second newcomer should take the idle client's slot");
    check(
      await refused(wsURL),
      "two fresh connections fill the relay, so a third must be refused",
    );
    check(first.readyState === WebSocket.OPEN, "a fresh connection must keep its slot");
    console.log("✅ A silent client gave up its slot and did not block the next newcomer.");

    // It can still send. Serving it would let it use the relay above the cap.
    silent.send(JSON.stringify(["REQ", "ghost", WALLET_FILTER]));
    first.send(JSON.stringify(["REQ", "alive", WALLET_FILTER]));
    const deadline = Date.now() + 10_000;
    while (!log().includes("RECV REQ sub=alive") && Date.now() < deadline) {
      await wait(250);
    }
    check(log().includes("RECV REQ sub=alive"), "the open client's REQ was not logged");
    await wait(1500);
    check(!log().includes("RECV REQ sub=ghost"), "an evicted client must not be served");
    console.log("✅ An evicted client's frames are dropped.");

    silent.terminate();
    first.close();
    second.close();
  });
}

/**
 * When the relay is full, the connection idle the longest is the one closed;
 * a more recently active one keeps its slot.
 */
export async function testEvictionPicksTheLongestIdle() {
  console.log("\n--- Testing that eviction picks the longest-idle connection ---");

  const vars = { CONN_MAX_TOTAL: 2, CONN_EVICT_MIN_IDLE_SECONDS: 1 };

  await withRelay({ port: PORTS.evictionOrder, vars }, async ({ wsURL }) => {
    const older = await connect(wsURL);
    await wait(2000);
    const newer = await connect(wsURL);
    await wait(1500);

    const newcomer = await connect(wsURL);
    check(await closedWithin(older, 3000), "the longest-idle connection should have been closed");
    check(newer.readyState === WebSocket.OPEN, "the more recently active connection must keep its slot");
    console.log("✅ Eviction closed the longest-idle connection.");

    newer.close();
    newcomer.close();
  });
}

/**
 * The address tag the Durable Object counts comes from the Worker, never from
 * the client: the Worker replaces whatever the client sent under that name.
 * Two clients at different addresses that forge the same tag must still count
 * as two, or a client could lock others out by naming their tag.
 *
 * wrangler dev reports the same ASN for every local connection, so only the
 * address half can be checked here.
 */
export async function testIdentityHeadersCannotBeForged() {
  console.log("\n--- Testing that clients cannot set their own identity headers ---");

  const vars = { CONN_MAX_PER_IP: 1 };
  const forgedTag = { "x-mekhala-client-ip-tag": "forged-tag" };

  await withRelay({ port: PORTS.forgedIdentity, vars }, async ({ wsURL }) => {
    const first = await connect(wsURL, { ...forgedTag, "CF-Connecting-IP": "203.0.113.20" });
    const second = await connect(wsURL, { ...forgedTag, "CF-Connecting-IP": "203.0.113.21" });
    check(
      first.readyState === WebSocket.OPEN && second.readyState === WebSocket.OPEN,
      "two addresses forging the same tag should both be admitted",
    );
    first.close();
    second.close();
    console.log("✅ A forged address tag was replaced by the Worker's own.");
  });
}
