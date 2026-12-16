// Bounds on the cached wallet-info family (`info:`, `infoid:`).
//
// Rust unit tests cover the eviction and expiry logic against `MockStorage`.
// These two scenarios exercise the piece those cannot: `Storage::list_page`
// against real Durable Object storage, and the alarm-driven sweep that keeps
// the cache from growing without anyone reading it.
//
// Each scenario runs its own relay with a private `--persist-to` directory, so
// leftover cache entries from other tests or earlier runs cannot decide what
// is "oldest".

import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";
import { check } from "../../lib/assert.js";
import { now } from "../../lib/nostr.js";
import { until } from "../../lib/poll.js";
import { PORTS } from "../../lib/ports.js";
import { publish, query, waitForEose } from "../../lib/ws.js";
import { withRelay, withStateDir, connect, wait } from "../../lib/relay.js";

/** Publishes a kind 13194 event and resolves once the relay accepted it. */
async function publishInfo(ws, sk, createdAt) {
  const event = finalizeEvent(
    { kind: 13194, created_at: createdAt, tags: [], content: "" },
    sk,
  );
  await publish(ws, event, 5000);
  return event;
}

/** Event ids the relay replays for `authors` before EOSE. */
async function fetchInfo(ws, subId, author) {
  const events = await query(ws, subId, { kinds: [13194], authors: [author] }, 5000);
  return events.map((event) => event.id);
}

export async function testInfoCacheCap() {
  console.log("\n--- Testing the info-cache size cap ---");

  await withStateDir("info-cap", async (persistTo) => {
    const vars = { WALLET_INFO_CACHE_MAX_UNPINNED: 2, WALLET_INFO_CACHE_TTL_SECONDS: 0 };

    await withRelay({ port: PORTS.infoCacheCap, vars, persistTo }, async ({ wsURL }) => {
      const publisher = await connect(wsURL);
      const base = now();
      const wallets = [];
      for (let i = 0; i < 3; i++) {
        const sk = generateSecretKey();
        wallets.push({ sk, pk: getPublicKey(sk), createdAt: base - (3 - i) });
      }
      for (const wallet of wallets) {
        await publishInfo(publisher, wallet.sk, wallet.createdAt);
      }
      console.log("Published 3 info events with a cap of 2.");

      const reader = await connect(wsURL);
      check(
        (await fetchInfo(reader, "newest", wallets[2].pk)).length === 1,
        "the newest wallet must still be cached",
      );
      check(
        (await fetchInfo(reader, "middle", wallets[1].pk)).length === 1,
        "the second wallet must still be cached",
      );
      check(
        (await fetchInfo(reader, "oldest", wallets[0].pk)).length === 0,
        "the oldest wallet should have been evicted",
      );
      console.log("✅ Cap kept the two newest info events and dropped the oldest.");

      // Eviction removes the event from storage and memory alike, so a second
      // request must not bring it back.
      check(
        (await fetchInfo(reader, "oldest-again", wallets[0].pk)).length === 0,
        "an evicted event must not come back on a second request",
      );
      console.log("✅ Evicted event stayed gone.");

      reader.close();
      publisher.close();
    });
  });
}

/// More events than one storage page (128), so the cap only holds if trimming
/// pages through real Durable Object storage. Pubkeys are random, so key order
/// has nothing to do with age.
export async function testInfoCacheCapAcrossPages() {
  console.log("\n--- Testing the info-cache cap across storage pages ---");

  await withStateDir("info-pages", async (persistTo) => {
    const vars = { WALLET_INFO_CACHE_MAX_UNPINNED: 200, WALLET_INFO_CACHE_TTL_SECONDS: 0, CONN_MAX_MESSAGES_PER_MINUTE: 0 };

    await withRelay({ port: PORTS.infoCacheCap, vars, persistTo }, async ({ wsURL }) => {
      const publisher = await connect(wsURL);
      const base = now() - 300;
      const wallets = [];
      for (let i = 0; i < 201; i++) {
        const sk = generateSecretKey();
        wallets.push({ sk, pk: getPublicKey(sk), createdAt: base + i });
      }
      for (const wallet of wallets) {
        await publishInfo(publisher, wallet.sk, wallet.createdAt);
      }
      console.log("Published 201 info events with a cap of 200.");

      // One over the cap trims back to 90% of it: the 21 oldest go.
      const reader = await connect(wsURL);
      for (const [i, cached] of [[0, false], [20, false], [21, true], [200, true]]) {
        const found = (await fetchInfo(reader, `w${i}`, wallets[i].pk)).length === 1;
        check(found === cached, `wallet ${i} should ${cached ? "stay cached" : "be evicted"}`);
      }
      console.log("✅ Cap evicted the oldest events across every page.");

      reader.close();
      publisher.close();
    });
  });
}

export async function testInfoCacheExpiry() {
  console.log("\n--- Testing the info-cache time to live ---");

  await withStateDir("info-ttl", async (persistTo) => {
    // The sweep is driven by the alarm, which only runs while the connection
    // sweep is enabled; the idle timeout stays generous so the sockets this
    // test holds open are not closed mid-check.
    const vars = {
      WALLET_INFO_CACHE_MAX_UNPINNED: 0,
      WALLET_INFO_CACHE_TTL_SECONDS: 2,
      WALLET_INFO_CACHE_SWEEP_SECONDS: 0,
      CONN_IDLE_TIMEOUT_SECONDS: 120,
      CONN_SWEEP_SECONDS: 1,
    };

    await withRelay({ port: PORTS.infoCacheTtl, vars, persistTo }, async ({ wsURL, log }) => {
      const sk = generateSecretKey();
      const pk = getPublicKey(sk);
      const publisher = await connect(wsURL);
      await publishInfo(publisher, sk, now());

      const reader = await connect(wsURL);
      check(
        (await fetchInfo(reader, "fresh", pk)).length === 1,
        "a freshly published info event must be served",
      );
      console.log("✅ Fresh info event served.");

      // An open subscription on the author pins its event and keeps it past
      // the lifetime, so the reader is done with it before it expires.
      reader.send(JSON.stringify(["CLOSE", "fresh"]));

      await wait(4000);

      check(
        (await fetchInfo(reader, "expired", pk)).length === 0,
        "an info event past its lifetime must not be served",
      );
      console.log("✅ Expired info event withheld.");

      // The alarm sweep must also have dropped it on its own, without waiting
      // for a reader: that is the only thing keeping an unread cache bounded.
      // Log lines reach wrangler's output late: wait for it with a deadline.
      await until(() => log().includes("info cache trimmed"), 10_000, "the alarm sweep to trim the expired entry");
      console.log("✅ Alarm sweep trimmed the expired entry.");

      reader.close();
      publisher.close();
    });
  });
}

/**
 * The alarm runs every second here, but the trim lists every `info:` and
 * `conn:` key, so it runs at most once per `WALLET_INFO_CACHE_SWEEP_SECONDS`: the
 * first alarm trims, the next ones leave a second expired event alone.
 */
export async function testInfoSweepWaitsForItsInterval() {
  console.log("\n--- Testing that the info trim waits for its interval ---");
  const vars = {
    WALLET_INFO_CACHE_MAX_UNPINNED: 0,
    WALLET_INFO_CACHE_TTL_SECONDS: 1,
    WALLET_INFO_CACHE_SWEEP_SECONDS: 3600,
    CONN_IDLE_TIMEOUT_SECONDS: 120,
    CONN_SWEEP_SECONDS: 1,
  };

  await withRelay({ port: PORTS.infoSweepInterval, vars }, async ({ wsURL, log }) => {
    const ws = await connect(wsURL); // arms the alarm
    const trims = () => log().split("\n").filter((line) => line.includes("info cache trimmed")).length;

    await publishInfo(ws, generateSecretKey(), now() - 60);
    await until(() => trims() === 1, 10_000, "the first alarm to trim the expired event");

    await publishInfo(ws, generateSecretKey(), now() - 60);
    await wait(5000); // five more alarms
    check(trims() === 1, `the trim ran again within its interval (${trims()} trims)`);
    console.log("✅ The trim ran once; later alarms waited for its interval.");
    ws.close();
  });
}

/// A wallet that keeps a subscription open is pinned: a flood of newer info
/// events evicts an unpinned wallet of the same age but not the live one.
/// This is the case the SDK cannot survive, since it reads the info event
/// before every new client's first request.
export async function testInfoCachePinsLiveWallet() {
  console.log("\n--- Testing that a live wallet keeps its info through a flood ---");

  await withStateDir("info-pin", async (persistTo) => {
    const vars = { WALLET_INFO_CACHE_MAX_UNPINNED: 10, WALLET_INFO_CACHE_TTL_SECONDS: 0, CONN_MAX_MESSAGES_PER_MINUTE: 0 };

    await withRelay({ port: PORTS.infoCachePin, vars, persistTo }, async ({ wsURL }) => {
      const liveSk = generateSecretKey();
      const live = getPublicKey(liveSk);
      const goneSk = generateSecretKey();
      const gone = getPublicKey(goneSk);

      // The wallet service waits for requests addressed to it, as Alby Hub does.
      const wallet = await connect(wsURL);
      wallet.send(JSON.stringify(["REQ", "nwc", { kinds: [23194], "#p": [live] }]));
      await waitForEose(wallet, "nwc", 5000);

      const publisher = await connect(wsURL);
      const base = now() - 1000;
      await publishInfo(publisher, liveSk, base);
      await publishInfo(publisher, goneSk, base);
      for (let i = 0; i < 30; i++) {
        await publishInfo(publisher, generateSecretKey(), base + 100 + i);
      }
      console.log("Published 2 old info events, then 30 newer ones, with a cap of 10.");

      const reader = await connect(wsURL);
      check(
        (await fetchInfo(reader, "live", live)).length === 1,
        "the subscribed wallet's info event must survive the flood",
      );
      check(
        (await fetchInfo(reader, "gone", gone)).length === 0,
        "an equally old wallet with no subscription should be evicted",
      );
      console.log("✅ The live wallet kept its info event; the unpinned one was evicted.");

      reader.close();
      publisher.close();
      wallet.close();
    });
  });
}
