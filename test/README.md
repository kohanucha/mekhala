# Integration suite

Run it with `./scripts/test.sh`: unit tests, WASM build, a shared `wrangler dev`, then every test in `run-all.js`.

```
test/
  run-all.js        the ordered test list: SHARED, then PRIVATE (local only)
  smoke.js          post-deploy check of the live relay, run by hand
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
- **Smoke test** (`smoke.js`): run by hand after a deploy,
  `AUTH_RELAY_SECRET=<secret> node test/smoke.js <host>`. Local workerd does
  not enforce the storage batch limit, does not hibernate a Durable Object
  that still holds sockets, and has no custom domain or deployed secret, so
  only the live relay can show those work. It checks NIP-11, that the root
  path answers 404 when a secret is set, an `@getalby/sdk` `get_info` round
  trip, that a raw connection with a subscription still receives a
  request after `SMOKE_IDLE_SECONDS` (default 30) of silence, a deletion by
  address, the cap on deliveries of one event, and the answer to a close. It
  opens three
  connections from your IP and deletes the info event it published. The run
  over `run-all.js` against a remote host is not a substitute: it publishes
  many events and pushes on the limits.
- `test/lib/`: the helpers every file shares — `assert.js` (`check`),
  `poll.js` (`wait`, `until` with a deadline), `ws.js` (`connect`, `refused`,
  `closedWithin`, `waitForMessage`, `publish`, `query`, `waitForEose`,
  `closedReason`), `nostr.js` (`now`) and `ports.js`. Every private relay's
  port is in `PORTS`; a new scenario takes the next free one there, and
  `scripts/test.sh` frees 8788–8810 before and after a run. The shared relay
  `scripts/test.sh` starts also uses a fresh state directory.
