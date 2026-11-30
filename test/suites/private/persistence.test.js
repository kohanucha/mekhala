// Restart-based persistence test: proves the Durable Object storage adapter
// (`CloudflareStorage`) keeps the cached wallet-info registry across a full
// `wrangler dev` process restart. Rust unit tests use an in-memory
// `MockStorage`; this is the only test that exercises the real workerd
// storage backend end to end.
//
// What survives a restart (and is asserted here):
//   - `info:<pubkey>`      → the cached kind 13194 event
//   - `infoid:<event id>`  → kind 5 deletion by `e` tag
//   - republishing reads the previous event from storage and drops stale ids
//   - a `p` tag on an info event creates no discovery alias
//
// Connection-scoped routing (`conn:`/`pk:`/`eid:`/`etag:`) is NOT asserted:
// a process restart kills every WebSocket, and reconnect allocates a new
// connection ID, so old subscription state is unreachable by design. The test
// does assert that fresh subscriptions still index and route after the
// restart, next to the recovered state.
//
// Runs only locally: it spawns its own relay on port 8790 with a dedicated
// `--persist-to` directory so it cannot clobber the main `.wrangler` state.

import { finalizeEvent, generateSecretKey, getPublicKey } from "nostr-tools/pure";
import { check as assert } from "../../lib/assert.js";
import { now } from "../../lib/nostr.js";
import { PORTS } from "../../lib/ports.js";
import { connect, publish, query, waitForMessage } from "../../lib/ws.js";
import { withRelay, withStateDir } from "../../lib/relay.js";

// A relay with no secret is public; this one keeps a secret like production.
const SECRET = "restart-test-secret";

// A cold start of a second relay on the same storage can be slow.
const START_TIMEOUT_MS = 120_000;

const EVENT_TIMEOUT_MS = 10_000;

export async function testRestartPersistence() {
  console.log("\n--- Persistence across a wrangler dev restart ---");

  await withStateDir("restart", async (persistTo) => {
    console.log(`  state dir: ${persistTo}`);
    const relay = { port: PORTS.restart, secret: SECRET, persistTo, startTimeoutMs: START_TIMEOUT_MS };
    const walletSk = generateSecretKey();
    const walletPk = getPublicKey(walletSk);
    const appPk = getPublicKey(generateSecretKey());

    // ---- Phase 1: populate durable state ----
    let info1;
    await withRelay(relay, async ({ wsURL }) => {
      const phase1 = await connect(wsURL);
      info1 = finalizeEvent(
        {
          kind: 13194,
          created_at: now(),
          tags: [
            ["encryption", "nip44_v2"],
            ["notifications", "payment_received"],
            ["p", appPk],
          ],
          content: "get_info get_balance",
        },
        walletSk,
      );
      await publish(phase1, info1);

      // Leave a connection-scoped subscription behind (the socket is killed,
      // not closed, so shutdown behaviour does not affect the assertions).
      phase1.send(
        JSON.stringify([
          "REQ",
          "wallet-requests",
          { kinds: [23194], authors: [appPk], "#p": [walletPk] },
        ]),
      );
      await waitForMessage(phase1, (m) => m[0] === "EOSE" && m[1] === "wallet-requests", EVENT_TIMEOUT_MS, "phase-1 EOSE");
      console.log("  ✅ Phase 1: info event cached and subscription persisted.");
    });

    // ---- Restart against the same persistence directory ----
    console.log("  ↻ relay stopped; restarting with the same --persist-to dir...");
    await withRelay(relay, async ({ wsURL }) => {
      const ws = await connect(wsURL);
      try {
        // 1. `info:<pubkey>` survived: authors replay.
        const byAuthor = await query(ws, "after-authors", {
          kinds: [13194],
          authors: [walletPk],
        });
        assert(byAuthor.length === 1, `authors replay after restart: ${byAuthor.length} event(s)`);
        assert(byAuthor[0].id === info1.id, "authors replay returned a different event");
        console.log("  ✅ Cached info event survived the restart (authors filter).");

        // 2. A `#p`-only subscription (the wallet-auth flow) replays nothing:
        //    info events are cached by author only, so the app pubkey in the
        //    event's `p` tag addresses no cached event.
        const byPTag = await query(ws, "after-ptag", {
          kinds: [13194],
          "#p": [appPk],
        });
        assert(byPTag.length === 0, `#p-only replay after restart: ${byPTag.length} event(s)`);
        console.log("  ✅ #p-only discovery replayed nothing after the restart.");

        // 3. Republishing reads the previous event from storage and drops the
        //    stale event id mapping it no longer carries.
        const app2Pk = getPublicKey(generateSecretKey());
        const info2 = finalizeEvent(
          {
            kind: 13194,
            created_at: now(),
            tags: [["encryption", "nip44_v2"], ["p", app2Pk]],
            content: "get_info list_transactions",
          },
          walletSk,
        );
        await publish(ws, info2);

        const latest = await query(ws, "after-republish-authors", {
          kinds: [13194],
          authors: [walletPk],
        });
        assert(
          latest.length === 1 && latest[0].id === info2.id,
          `republished info not served as latest: got ${latest.length} event(s) ` +
            `${latest.map((e) => `${e.id.slice(0, 8)}(created_at=${e.created_at})`).join(",")}; ` +
            `want ${info2.id.slice(0, 8)}(created_at=${info2.created_at})`,
        );

        const freshAlias = await query(ws, "after-republish-new-ptag", {
          kinds: [13194],
          "#p": [app2Pk],
        });
        assert(freshAlias.length === 0, "a p tag must not create a discovery alias");
        console.log("  ✅ Republish replaced the event and created no discovery alias.");

        // 4. Kind 5 by e tag resolves `infoid:` from storage after the restart.
        const deletion = finalizeEvent(
          { kind: 5, created_at: now(), tags: [["e", info2.id]], content: "" },
          walletSk,
        );
        await publish(ws, deletion);

        const afterDelete = await query(ws, "after-delete-authors", {
          kinds: [13194],
          authors: [walletPk],
        });
        assert(afterDelete.length === 0, `info survived deletion: ${afterDelete.length} event(s)`);
        console.log("  ✅ Delete by e tag survived the restart (infoid mapping).");

        // 5. Fresh routing still works next to the recovered state.
        const liveAppSk = generateSecretKey();
        const liveAppPk = getPublicKey(liveAppSk);
        const delivery = new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(new Error("fresh subscription got no event after restart")), EVENT_TIMEOUT_MS);
          const onMessage = (data) => {
            const msg = JSON.parse(data.toString());
            if (msg[0] === "EVENT" && msg[1] === "after-restart-fresh") {
              clearTimeout(timer);
              ws.off("message", onMessage);
              resolve(msg[2]);
            }
          };
          ws.on("message", onMessage);
        });
        ws.send(
          JSON.stringify([
            "REQ",
            "after-restart-fresh",
            { kinds: [23194], authors: [liveAppPk], "#p": [walletPk] },
          ]),
        );
        await waitForMessage(ws, (m) => m[0] === "EOSE" && m[1] === "after-restart-fresh", EVENT_TIMEOUT_MS, "fresh EOSE");
        const request = finalizeEvent(
          { kind: 23194, created_at: now(), tags: [["p", walletPk]], content: "get_balance" },
          liveAppSk,
        );
        await publish(ws, request);
        const delivered = await delivery;
        assert(delivered.id === request.id, "fresh subscription delivered the wrong event");
        console.log("  ✅ New subscriptions index and route after the restart.");
      } finally {
        ws.close();
      }
    });

    console.log("✅ Restart persistence: all checks passed.");
  });
}
