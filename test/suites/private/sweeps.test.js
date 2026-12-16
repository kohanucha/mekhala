import { WebSocket } from "ws";
import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";
import { check } from "../../lib/assert.js";
import { now } from "../../lib/nostr.js";
import { PORTS } from "../../lib/ports.js";
import { waitForEose, waitForMessage } from "../../lib/ws.js";
import { withRelay, withStateDir, connect, closedWithin, refused, wait } from "../../lib/relay.js";

/** A subscription filter the relay accepts (it needs `authors` or a tag). */
const WALLET_FILTER = { kinds: [13194], authors: ["0".repeat(64)] };

export async function testIdleConnectionSweep() {
  console.log("\n--- Testing the idle connection sweep ---");

  const vars = { CONN_IDLE_TIMEOUT_SECONDS: 2, CONN_SWEEP_SECONDS: 1 };

  await withRelay({ port: PORTS.idleSweep, vars }, async ({ wsURL }) => {
    const idle = await connect(wsURL);
    check(
      await closedWithin(idle, 8000),
      "an idle connection with no subscription should have been closed",
    );
    console.log("✅ Idle connection closed.");

    // The alarm is one-shot: a second idle socket only closes if the sweep
    // re-armed itself.
    const idleAgain = await connect(wsURL);
    check(
      await closedWithin(idleAgain, 8000),
      "the sweep should have kept running after it fired",
    );
    console.log("✅ Sweep re-armed itself.");

    const wallet = await connect(wsURL);
    wallet.send(JSON.stringify(["REQ", "idle-wallet", WALLET_FILTER]));
    await waitForEose(wallet, "idle-wallet");
    await wait(4000);
    check(
      wallet.readyState === WebSocket.OPEN,
      "a connection holding a subscription must not be swept",
    );
    wallet.close();
    console.log("✅ A connection with a subscription survives the sweep.");
  });
}

/**
 * A deploy drops every socket without a close event, so the relay never
 * cleans those connections up on its own. Killing the relay with sockets open
 * and restarting it on the same storage reproduces that.
 *
 * Two clean-ups are checked separately, so they cannot race for the same
 * connection: an event for a dead subscriber removes it at once, and the
 * alarm removes the one no event ever reaches.
 */
export async function testOrphanedConnectionCleanup() {
  console.log("\n--- Testing clean-up of connections lost without a close ---");
  const walletSk = generateSecretKey();
  const wallet = getPublicKey(walletSk);
  const port = PORTS.orphans;

  await withStateDir("orphans", async (persistTo) => {
    await withRelay({ port, persistTo }, async ({ wsURL }) => {
      const app = await connect(wsURL);
      app.send(JSON.stringify(["REQ", "replies", { kinds: [23195], authors: [wallet] }]));
      await waitForEose(app, "replies");
      const idle = await connect(wsURL);
      idle.send(JSON.stringify(["REQ", "cold", { kinds: [23195], authors: ["f".repeat(64)] }]));
      await waitForEose(idle, "cold");
      console.log("Two subscribers saved; stopping the relay with their sockets open.");
    });

    await withRelay({ port, persistTo, vars: { CONN_ORPHAN_SWEEP_SECONDS: 0 } }, async ({ wsURL, log }) => {
      const ws = await connect(wsURL);
      for (let i = 0; i < 3; i++) {
        const reply = finalizeEvent({
          kind: 23195,
          created_at: now(),
          tags: [["p", getPublicKey(generateSecretKey())], ["e", "a".repeat(64)]],
          content: "reply",
        }, walletSk);
        ws.send(JSON.stringify(["EVENT", reply]));
        await waitForMessage(ws, (msg) => msg[0] === "OK" && msg[1] === reply.id, 5000, "OK for the reply");
      }
      // The Worker's console reaches wrangler's output on its own schedule:
      // wait for the first clean-up line, then a moment for any duplicate.
      const cleanups = () => log().split("\n").filter((line) => line.includes("has no socket: removing its state"));
      const deadline = Date.now() + 10_000;
      while (cleanups().length === 0 && Date.now() < deadline) {
        await wait(250);
      }
      await wait(500);
      const removed = cleanups();
      check(removed.length === 1, `expected one immediate clean-up, saw ${removed.length}`);
      const deadId = removed[0].match(/conn=(\d+)/)[1];
      check(!log().includes(`→ conn=${deadId} SEND`), "an event was sent to a connection that no longer exists");
      console.log("✅ The first event for a dead subscriber removed it; nothing was sent to it.");
      ws.close();
    });

    const vars = { CONN_IDLE_TIMEOUT_SECONDS: 120, CONN_SWEEP_SECONDS: 1, CONN_ORPHAN_SWEEP_SECONDS: 1 };
    await withRelay({ port, persistTo, vars }, async ({ wsURL, log }) => {
      const ws = await connect(wsURL); // arms the alarm
      const deadline = Date.now() + 8000;
      while (!log().includes("orphan sweep: removed state of 1 connection(s)") && Date.now() < deadline) {
        await wait(250);
      }
      check(
        log().includes("orphan sweep: removed state of 1 connection(s)"),
        "the alarm did not remove the subscriber no event reaches",
      );
      console.log("✅ The alarm removed the dead subscriber no event reaches.");
      ws.close();
    });
  });
}

/**
 * `CONN_IDLE_TIMEOUT_SECONDS=0` turns off the idle sweep only: the alarm still
 * runs its other jobs, here the info-cache trim, and an idle socket stays open.
 */
export async function testAlarmRunsWithoutIdleSweep() {
  console.log("\n--- Testing that the alarm runs with the idle sweep off ---");
  const vars = {
    CONN_IDLE_TIMEOUT_SECONDS: 0,
    CONN_SWEEP_SECONDS: 1,
    WALLET_INFO_CACHE_MAX_UNPINNED: 0,
    WALLET_INFO_CACHE_TTL_SECONDS: 1,
    WALLET_INFO_CACHE_SWEEP_SECONDS: 0,
  };

  await withRelay({ port: PORTS.alarmWithoutIdleSweep, vars }, async ({ wsURL, log }) => {
    const ws = await connect(wsURL); // arms the alarm; holds no subscription
    const info = finalizeEvent(
      { kind: 13194, created_at: now() - 60, tags: [], content: "pay_invoice" },
      generateSecretKey(),
    );
    ws.send(JSON.stringify(["EVENT", info]));
    await waitForMessage(ws, (msg) => msg[0] === "OK" && msg[1] === info.id, 5000, "OK for the info event");

    const deadline = Date.now() + 10_000;
    while (!log().includes("info cache trimmed") && Date.now() < deadline) {
      await wait(250);
    }
    check(log().includes("info cache trimmed"), "the alarm did not run with the idle sweep off");
    console.log("✅ The alarm trimmed the expired info event.");
    check(ws.readyState === WebSocket.OPEN, "an idle connection was closed with the idle sweep off");
    console.log("✅ The idle connection stayed open.");
    ws.close();
  });
}
