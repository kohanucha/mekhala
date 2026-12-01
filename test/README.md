# Integration suite

Run it with `./scripts/test.sh`: unit tests, WASM build, a shared `wrangler dev`, then every test in `run-all.js`.

```
test/
  run-all.js        the ordered test list: SHARED, then PRIVATE (local only)
  lib/              env.js, relay.js (withRelay), ws.js, poll.js, assert.js,
                    nostr.js, ports.js
  suites/shared/    tests against the relay named on the command line
  suites/private/   tests that start their own `wrangler dev`
```
- `test/run-all.js` lists every test in the order it runs and prints each
  test's name and time. Remote runs (`node run-all.js host`) skip `PRIVATE`
  via `isLocal`. Some shared tests leave state that later ones build on, so
  keep the order when adding one.
- **Shared suites** (`suites/shared/`): `http` (auth, NIP-11, headers),
  `websocket`, `nwc-flow` (validation, routing, end-to-end flows),
  `info-events`, `filters`, `deletion`, `validation`, `subscriptions`, and
  `conformance`, which drives the **real `@getalby/sdk`** (`NWCClient` /
  `NWCWalletService`) end-to-end with canned wallet handlers — no Lightning
  node. Keep it aligned with the exact version pinned in `test/package.json`;
  its filters/tags are what Alby Go/Hub send.
- **Private suites** (`suites/private/`), one relay per scenario: `admission`
  (connection caps, slot reclaiming, eviction order, forged identity),
  `sweeps` (idle sweep, orphaned connections), `budget`, `auth-modes`,
  `info-cache`, and `persistence`, which runs two relays in a row on one state
  directory and asserts the DO storage keys survive the restart (`info:`,
  `infoid:`, delete-by-e-tag).
- `test/lib/relay.js` (`withRelay`) starts a private `wrangler dev`, and its
  `QUIET_LIMITS` switch the connection gates off unless a scenario turns one
  on. Each relay runs in its own process group, and shutdown signals the
  group, waits for the exit, and returns only once the port is released:
  `wrangler dev` is npx → node → workerd, so a layer that outlives the signal
  keeps the port bound, and a start that cannot bind hangs instead of
  failing. Scenarios reuse ports, so the harness also clears the port before
  every start. Each relay gets a fresh temporary state directory unless the
  scenario passes `persistTo` (`withStateDir` makes one to share across
  restarts).
- `test/lib/`: the helpers every file shares — `assert.js` (`check`),
  `poll.js` (`wait`, `until` with a deadline), `ws.js` (`connect`, `refused`,
  `closedWithin`, `waitForMessage`, `publish`, `query`, `waitForEose`,
  `closedReason`), `nostr.js` (`now`) and `ports.js`. Every private relay's
  port is in `PORTS`; a new scenario takes the next free one there, and
  `scripts/test.sh` frees 8788–8810 before and after a run. The shared relay
  `scripts/test.sh` starts also uses a fresh state directory.
