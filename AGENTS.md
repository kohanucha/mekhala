# Mekhala Agent Context

## Overview
Cloudflare Worker (Rust/WASM) implementing Nostr Wallet Connect (NIP-47) relay with WebSocket Hibernation.

The relay only validates and routes events. It never decrypts NIP-47 content
and holds no wallet credentials. Lightning Address lives in a separate
self-hosted service (manee) that connects to this relay as an ordinary NWC
client. **Do not add Lightning Address, LNURL, wallet-session or NWC-client
code here**: anything that needs a wallet's secret belongs on the client side.

This file is the only agent instruction file in the repository.

## Key Commands
| Action | Command | Notes |
|--------|---------|-------|
| Build WASM | `./scripts/build.sh` | Requires Rust + wasm32 target + worker-build |
| Dev server | `test/node_modules/.bin/wrangler dev` | Local on port 8787; the pinned wrangler (`cd test && npm ci` first) |
| Unit tests | `cargo test` | Rust-only tests |
| Format | `cargo fmt --all -- --check` | rustfmt defaults, no `rustfmt.toml`; CI fails on drift |
| Integration tests | `./scripts/test.sh` | Full pipeline: test → build → wrangler → node |
| All CI gates | `./scripts/ci-local.sh [gate ...]` | Every step of `pr.yml` plus mutants, one log per gate; keep in sync with the workflow |
| Post-deploy smoke | `AUTH_RELAY_SECRET=<secret> node test/smoke.js <host>` | By hand after a deploy: NIP-11, private mode, an NWC round trip, and delivery after a silence long enough to hibernate |

## Build Requirements
- `worker-build` is pinned in `scripts/build.sh`, which installs that
  version when a different one is on the `PATH`; both workflows key their
  cache on that file. Bump the version there, not in the workflows. The
  toolchain installs itself from `rust-toolchain.toml`.
- wrangler is pinned in `test/package.json`, which the integration tests
  run, and in `wranglerVersion` of `build-and-deploy.yml`; bump both together.
- Deploys run one at a time in push order (`concurrency: deploy` in
  `build-and-deploy.yml`), so an older commit cannot finish last and stay live.

## Rust style
`rustfmt` and `clippy::pedantic` (`-D warnings` in CI) enforce formatting and
lints. The conventions they cannot check are in `docs/rust-style.md`; read it
before writing Rust here.

## Required Env Vars
A numeric variable whose value does not parse keeps its default, and the
Durable Object logs `<NAME>: not a number, using its default` when it starts.

- `AUTH_RELAY_SECRET` - optional password (set via Cloudflare dashboard). Set,
  the relay is private to `wss://host/<secret>` and any other path gets 404.
  Unset or empty, the relay is public at `wss://host/`, and the Durable Object
  logs `public relay: AUTH_RELAY_SECRET is not set` when it starts, so a secret
  that was meant to be set shows up in the log
- `DO_REGION` - optional: a Durable Object location hint such as `apac`,
  `weur` or `wnam` (default: apac). It applies only when the `GLOBAL` object is
  first created: changing it later does not move an existing object
- `LOG_INFO` - optional, default: off. `1` or `true` adds info and debug lines
  to the log; without it only warnings and errors are written, so routine
  lines cannot use up the Workers Logs daily quota. A refused frame (one that
  does not parse, an invalid event, a rejected `REQ`) is an info line too, so
  set it to see why a client is refused. The test harness sets it.
- `CONN_MAX_TOTAL` - optional, default: 100; `0` refuses every connection, it
  does not disable the cap
- `CONN_MAX_PER_IP` - optional, default: 10, `0` disables (see
  `docs/design/connection-admission.md`)
- `CONN_MAX_PER_ASN` - optional, default: 20, `0` disables
- `CONN_MAX_MESSAGES_PER_MINUTE` - optional, default: 120, `0` disables;
  each subscription of the connection adds 20 (see
  `docs/design/message-budget.md`)
- `CONN_IDLE_TIMEOUT_SECONDS` - optional, default: 120, `0` disables the idle
  sweep only (connections idle longer than this *and* holding no subscription
  are closed)
- `CONN_SWEEP_SECONDS` - optional, default: 60: how often the alarm runs the
  idle, orphan and info cache sweeps. `0` turns the alarm off, and with it all
  three; the Durable Object logs a warning when it starts
- `CONN_EVICT_MIN_IDLE_SECONDS` - optional, default: 10: minimum idle time before a
  subscription-less connection may be closed to free a slot
- `CONN_ORPHAN_SWEEP_SECONDS` - optional, default: 3600, `0` disables: how often the
  alarm removes the stored state of connections whose socket is gone (see
  `docs/design/connection-admission.md`)
- `SUB_MAX_PER_CONN` - optional, default: 100. Also bounds pinned info events:
  each subscription pins at most one, so the cache can hold
  `CONN_MAX_TOTAL × SUB_MAX_PER_CONN` of them on top of `WALLET_INFO_CACHE_MAX_UNPINNED`
- `SUB_MAX_FILTER_VALUES` - optional, default: 10 (max values per filter field)
- `SUB_MAX_FILTERS` - optional, default: 10 (max filters per `REQ`, advertised
  as NIP-11 `max_filters`); `0` refuses every `REQ`, it does not disable the cap
- `SUB_MAX_ROUTING_KEYS` - optional, default: 1000
- `QUOTA_DAILY_PERCENT_PER_IP` - optional, default: 10, `0` disables: percent
  of the daily quota one client address may use per UTC day, up to 5 decimals
  (see `docs/design/quota-budget.md`; of 10,000,000 units a day, a row
  written is 100, a row read 2, a frame 5). A client past it is disconnected
  and refused at connect until 00:00 UTC. Replaces
  `WRITE_DAILY_ROWS_PER_IP`, which is no longer read
- `QUOTA_DAILY_PERCENT_PER_ASN` - optional, default: 20, `0` disables: the same
  for one autonomous system. Replaces `WRITE_DAILY_ROWS_PER_ASN`
- `EVENT_MAX_CONTENT_BYTES` - default: 98304 (96 KB, covers the 87,472-character NIP-44 ceiling)
- `EVENT_MAX_TAGS` - optional, default: 10
- `WALLET_INFO_CACHE_MAX_UNPINNED` - optional, default: 1000, `0` disables the cap:
  unpinned info events only (see `docs/design/info-cache.md`). The
  `WALLET_INFO_CACHE_*` names replace `INFO_CACHE_*`, which are no longer read
- `WALLET_INFO_CACHE_TTL_SECONDS` - optional, default: 2592000 (30 days), `0` disables
  expiry of unpinned info events
- `WALLET_INFO_CACHE_SWEEP_SECONDS` - optional, default: 3600: how often the alarm
  runs the info cache trim. Each run lists every
  `info:` and `conn:` key, so running it every minute would cost
  1,440 × (info events + connections) rows a day. `0` runs it on every alarm.
  The cap is also enforced on publish; only expiry waits for this sweep

## Wrangler Config
- `workers_dev = false` and `preview_urls = false`: the Worker is public only
  through the custom domain bound in the dashboard. Do not flip these on to
  "test" a deploy — preview URLs would expose unreleased code publicly.

## Design notes
Read the file before changing the behaviour it describes:
- `docs/design/connection-admission.md`: admission caps, identity tags, idle
  and orphan sweeps.
- `docs/design/info-cache.md`: kind 13194 cache bounds, replacement rule,
  author-only discovery.
- `docs/design/message-budget.md`: the per-connection frame budget.
- `docs/design/quota-budget.md`: the daily quota share per address and
  network, in units of the day: writes, reads and frames, and the disconnect
  of a spent client. Rows read are counted by `ReadMeter` around the engine's storage,
  so a new read path is charged without a change there.
- `docs/design/write-budget.md`: how writes are charged to that share. A new
  kind of client-triggered write has to be charged there.

## Common Gotchas

1. **Bounded REQs**: every value in a filter (`ids`, `authors`, `kinds`, `#p`, `#e`) becomes a persisted routing key: `sync()` reads and writes every key of the `REQ`, and `on_terminate` every key of the connection. That is why `Limits::max_filter_items` / `max_routing_keys_per_connection` and the `MAX_SUB_ID_LENGTH` check in `NostrEngine::handle_req` exist; removing them turns one `REQ` into tens of thousands of storage operations. The same check refuses more than `Limits::max_filters_per_req` filters, and any `ids`/`authors`/`#p`/`#e` value that is not 64 lowercase hex: each value becomes a storage key, so its length must be fixed. In memory, `WalletIndex` keeps each subscription once and the routing indexes hold a `SubHandle` (a number); giving every key its own copy of all the `REQ`'s filters made one frame cost hundreds of MB. A connection's stored state (`conn:<id>`, all its subscriptions) is capped at `MAX_CONN_STATE_BYTES` (64 KiB) and checked before saving: past the 2 MB Durable Object value limit every save would fail.
2. **Deliver to every connection**: a subscription is stored per connection, and a reconnecting client leaves its previous id behind until the old socket reports the close. `WalletRegistry::collect_matches` therefore sends to every recorded connection of a matching subscription — sending only to the newest id lets any later connection silence the others. One connection receives the same event for at most `MAX_DELIVERIES_PER_CONNECTION` (10) of its subscriptions, and `RelayMessage::Event` shares the event through an `Rc`: a copy per subscription let one 96 KB event use more than the Durable Object's 128 MB.
   A `REQ` answered with `CLOSED` also stops the NWC requests (23194) of that connection whose response no other subscription of it would receive (`NostrEngine::would_miss_response`): Alby's js-sdk ignores the `CLOSED`, so the wallet would pay and the app would report a timeout.
3. **DO state**: Use `self.state.storage()`
4. **WebSocket tags**: Use `utils::HibernationState` trait
5. **Panic = Abort**: The project uses `panic = "abort"`. **NEVER** use `unwrap()` or `expect()`. Use `?`, `.get()` for indexing, and checked math to prevent isolate crashes.
6. **`sync()` required for persistence**: Every `subscribe()`/`unsubscribe()` must call `sync()`. The in-memory index is lost on DO hibernation — only `state.storage()` survives. Removing `sync()` breaks event routing after wake. Regression test: `test_hibernation_contract`. `sync()` writes `conn:<id>` plus the routing keys of the change only, not every key of the connection (ADR 0002): `subscribe` passes all keys of the new filters, `unsubscribe` none, since `leave_dropped_keys` does the removals. It reads those keys through `get_all` and writes through `put_all`; both, and `delete_all`, split the keys into calls of at most `MAX_STORAGE_BATCH` (128, the Durable Object limit) and start them together. Local workerd does not enforce that limit, so only `MockStorage`, which refuses a larger get or put and ignores a larger delete, catches a regression. A routing key that cannot be read fails the save instead of counting as empty, which would overwrite the other connections listed there. If saving fails, the client is told `CLOSED` (`error: could not save subscription`; the storage error goes to the log only), so `subscribe` puts everything back as it was before the `REQ`: the live index, the connection's membership in routing keys only the new filters added, and `conn:<id>`. Part of the save may have committed, and nothing else would ever remove those keys. Regression test: `test_failed_save_leaves_storage_as_it_was`.
7. **Routing index families**: A subscription can be indexed under `pk:` (`authors`/`#p`), `eid:` (`ids`) or `etag:` (`#e`); `sync()`, `load_indexed()`, `subscribe()` (when a `REQ` replaces a `sub_id`), `unsubscribe()` and `on_terminate()` must treat all three the same or routing silently degrades to "accepted, EOSE, no event", or the persisted index keeps a membership the live connection no longer has (leaks storage and resurrects dead subscriptions). Cached info events follow the same rule as any other event: they reach a `#p` filter only through a real `p` tag, and only the author key (`info:<author>`) is comparable, so an app's pubkey resolves to nothing.
8. **Alarms are one-shot**: the idle sweep re-arms itself inside `alarm()` and the accept path arms it when none is pending. Dropping either half leaves connections that are accepted once and never swept — the case this sweep exists to close. `CONN_SWEEP_SECONDS=0` switches the alarm off, and with it the orphan and info cache sweeps; `CONN_IDLE_TIMEOUT_SECONDS=0` skips only the idle sweep. The functional test suite sets both to 0 so its own sockets are not swept mid-test.
9. **Info cache is bounded on purpose**: `WALLET_INFO_CACHE_MAX_UNPINNED` / `WALLET_INFO_CACHE_TTL_SECONDS` bound the unpinned `info:` events and the subscription limits bound the pinned ones (one per subscription in `conn:`, ADR 0003); together they are the only thing keeping the family from growing forever, since anyone may publish a `kind` 13194 event. All of it runs in one `WalletInfoCache::trim` pass (paged `list_page("info:", ...)`, then `list_page("conn:", ...)` for the pins), so a new bound must go there rather than into a separate pass. A failed listing of either evicts nothing. Do not take pins from `pk:` or from memory: see the ADR for why. Unit tests set `info_ttl_seconds: 0` (`test_limits()`) because fixtures publish `created_at: 1000` against a pinned clock of 1_700_000_000 — leaving the default TTL on would expire every fixture. Tests that mean to test expiry set the TTL and `set_test_time` explicitly.

## Agent skills

### Issue tracker

GitHub Issues through the GitHub MCP tools, never `gh`. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default labels, each named after its role. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

## Pull requests and merging

- An agent may merge a PR it opened once the required checks (`Tests`,
  `MSRV`) have passed: squash, through the GitHub MCP tools. Never on a
  failed or pending check; report it instead.
- Opening a PR, committing and pushing still need the user's ask.
- After the merge, wait for `build-and-deploy.yml` on `main` to succeed, then
  run the smoke test (`node test/smoke.js <host>`).
- `main` requires `Tests` and `MSRV`; if job names in `pr.yml` change, the
  required checks in GitHub settings must change too.

## Testing Conventions

### Test file layout
- Each source file has a sibling `*_test.rs` wired via `#[cfg(test)] #[path = "..."] mod xxx_test;` — **no `mod tests { }` blocks in source files**.
- The only `#[cfg(test)]` item in a source file is the `mod xxx_test;` declaration. All test code (functions, helpers, impls) lives in the test file.

### Shared test utilities
- `MockStorage`, `simulate_hibernation`, and similar cross-module test helpers live in `src/common/test_helpers.rs`.
  Import with `use crate::common::test_helpers::*;`.
- `src/common/signing.rs`: `wallet_sk`, `key(seed)`, `signed_event` and
  `signed_event_at` build events that pass `Event::verify`.
- `src/common/storage_doubles.rs`: storage wrappers around `MockStorage` that
  count calls (`CountingStorage`), record `info:` reads (`InfoReads`), or fail
  part of a save (`PartialFailure`) or a listing (`ListFailure`). Add a new
  double here rather than inside one test file.

### Async tests
- Use `futures::executor::block_on(async { ... })` inside `#[test]` functions.

### Private field access
- Test files are child modules of the source file they test, so they can access private fields directly.
- Prefer **standalone functions** over inherent methods for test helpers (e.g. `fn new_engine()` instead of `impl NostrEngine<MockStorage> { pub fn new() }`).

### Time mocking
- `TEST_TIME` thread_local, `test_now()`, and `set_test_time()` live in
  `src/common/test_helpers.rs`; import them from there.

### Integration suite (`test/`)
Layout, shared vs private suites and the relay harness: `test/README.md`.
Keep the order in `test/run-all.js`; a new private relay takes the next
free port in `test/lib/ports.js`.

## Coverage Gate
- Measure **production code only**: test files (`*_test.rs`) and `cloudflare/`
  are excluded. Test files would otherwise count their own ~99% coverage into
  the denominator; `cloudflare/` needs a live workerd and is covered by the
  integration suite instead.
- Thresholds: **95% lines / 90% regions / 80% functions**
- Run:
  ```
  cargo llvm-cov --locked --ignore-filename-regex '(cloudflare/|_test\.rs$)' \
    --fail-under-lines 95 --fail-under-regions 90 --fail-under-functions 80
  ```

> All worker-dependent modules live under `cloudflare/`. The core relay logic (`nostr/*`, `auth.rs`, `util/*`) has zero `worker` crate dependency and is fully testable.

## Mutation Testing
- Coverage says the code was *executed*; mutation testing proves the tests
  *fail* when behaviour changes. Run it on demand before a release, not in CI.
- Use the wrapper — it picks the right flags for each phase:
  ```
  cargo install cargo-mutants --locked   # once
  ./scripts/mutants.sh            # mutants in lines changed vs main (~2-3 min)
  ./scripts/mutants.sh --iterate  # ... skipping mutants caught last run (~0s)
  ./scripts/mutants.sh --full     # whole configured scope, parallel (release)
  ```
  Two flag facts drive the script: `--in-diff` takes a *diff file*, not a git
  ref, and `-j`/`--jobs` cannot be combined with `--in-place`. Without
  `--in-place` cargo-mutants works on its own copy of the tree — safe for
  parallel jobs and interrupted runs — and the baseline build is ~20s because
  dependency artifacts are cached. Measured here: 411 mutants single-threaded
  with `--in-place` took ~25 min; full scope with `-j 8` took 6 min, and the
  60 diff-only mutants took ~2 min.
- Scope and documented equivalent mutants live in `.cargo/mutants.toml`.
  `src/cloudflare/connection.rs`, `identity.rs` and `config.rs` are in scope
  for their pure functions; their functions that need a `WebSocket`, `State`,
  `Request` or `Env` are excluded there and covered by the integration suite.
  A new pure function in those files is in scope automatically; a new
  workerd-only one needs its name added to that exclusion.
  `exclude_re` patterns are matched against `file:line:col: description`, so
  prefer matching the description over line numbers, which shift.
- `--iterate` matches mutants by `file:line:col: description`; clear
  `mutants.out/` before a release run so a stale result cannot hide a line
  whose behaviour changed.
- The run must end with `0 missed` and no timeouts. Survivors are listed in
  `mutants.out/missed.txt`; fix the test (assert the exact error/edge) rather
  than widening the exclusion.
- If a run is interrupted, `git status` may show a mutated source file (only
  possible when `--in-place` was used); restore it with
  `git checkout -- <file>` before doing anything else.
