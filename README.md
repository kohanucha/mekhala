# Mekhala - เมขลา ⚡️

**A private, stateless Nostr relay optimized for Nostr Wallet Connect (NIP-47) on Cloudflare Workers.**

> According to legend, the phenomena of lightning and thunder are produced by the flashing of Manimekhala's crystal ball.

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://opensource.org/licenses/MIT)
[![Rust: Wasm32](https://img.shields.io/badge/Rust-Wasm32-orange.svg)](https://www.rust-lang.org/)
[![Cloudflare: Durable Objects](https://img.shields.io/badge/Cloudflare-Durable%20Objects-7A3E9D.svg)](https://developers.cloudflare.com/durable-objects/)

---

## 📖 Overview

Mekhala is a specialized, ephemeral Nostr relay built in Rust and compiled to WebAssembly. It acts as a private communication bridge between Lightning wallet applications (e.g. Alby, Amethyst) and your wallet node:

- **No event history:** Events are validated, routed, and dropped. The only persisted state is subscription metadata plus cached wallet-service info events, kept so hibernated connections can resume.
- **Standard NIP-01 routing:** Events reach subscriptions addressed by `authors`/`#p`, by `ids`, or by `#e`, with every index persisted so routing still works after hibernation. Cached `13194` info events are replayed to filters that name the wallet's own pubkey (`authors`, or a `p` tag carrying that pubkey); they are not discoverable through an app's pubkey. A filter may use `ids`, `authors`, `kinds`, `#p`, `#e`, `since`, `until` and `limit`; a `REQ` with any other field gets `CLOSED` (`unsupported: filter field <name>`) rather than more events than it asked for.
- **Plain NWC only:** Connections are the standard `nostr+walletconnect://` kind, where the client already knows the wallet pubkey (Alby Go ↔ Alby Hub, or any app that accepts an NWC connection string). The wallet-auth / one-click Nostr flow, where a wallet announces itself to an app through a `p` tag on its info event, is not served: a `{kinds:[13194], "#p":[<app>]}` `REQ` replays no events. (A live publish still routes like any NIP-01 event; only the replay path is missing.)
- **WebSocket Hibernation:** Uses Cloudflare Durable Objects to hibernate idle connections, waking up seamlessly when new events arrive to save resources.
- **Strictly Specialized:** Only handles NWC-related event kinds (`5` for deleting cached wallet info, `13194`, `23194-23197`). Social and generic Nostr events are rejected.
- **Relay only:** It checks signatures and routes by tags, but never decrypts NIP-47 content and stores no wallet connection strings. A Lightning Address service that mints invoices through NWC runs separately and connects to the relay like any other NWC client.

---

## 📦 Quick Setup

1. **Fork & Deploy:**
   - Fork this repository to your GitHub account.
   - Connect it to your [Cloudflare Dashboard](https://dash.cloudflare.com/) via **Workers & Pages** -> **Create application** -> **Connect to Git** and deploy.
2. **Configure Private Path:**
   - Under your Worker's **Settings** -> **Variables and Secrets**, add a Secret named `AUTH_RELAY_SECRET`.
   - Set it to a long, secure, unique path identifier.
3. **Attach a Custom Domain:**
   - In **Workers & Pages** → your Worker → **Settings** → **Domains & Routes**, add a Custom Domain (e.g. `relay.example.com`).
   - `wrangler.toml` deploys with `workers_dev = false` and `preview_urls = false`, so the Worker is **not** reachable on `<worker>.<account>.workers.dev`. Set `workers_dev = true` if you cannot attach a domain yet.
4. **Connect Your Wallet:**
   - **Your Relay URL:** `wss://relay.example.com/<your-secret-path>`

---

## ⚙️ Configuration & Limits

Configurable via `wrangler.toml` or environment variables:

| Variable | Default | Description |
|---|---|---|
| `AUTH_RELAY_SECRET` | *None* | Secret path segment clients must use (`wss://host/<secret>`). Without it (or empty) the relay is public at `wss://host/`, and the Worker logs a warning. |
| `DO_REGION` | `apac` | Location hint for the Durable Object (`apac`, `weur`, `wnam`, ...). Used only when the object is first created; changing it later does not move it. |
| `CONN_MAX_TOTAL` | `100` | Max concurrent WebSocket connections per DO. When full, the longest-idle connection holding no subscription is closed to free a slot; `0` refuses every connection. |
| `CONN_MAX_PER_IP` | `10` | Max concurrent connections from one client address (an IPv6 /64 counts as one). At the limit, a new one takes the place of an idle one without subscriptions; `0` disables. |
| `CONN_MAX_PER_ASN` | `20` | Max concurrent connections from one autonomous system; `0` disables. |
| `CONN_MAX_MESSAGES_PER_MINUTE` | `120` | Frames a connection may send per minute before it is closed with a `NOTICE`, plus 20 for each subscription it holds; `0` disables. |
| `CONN_IDLE_TIMEOUT_SECONDS` | `120` | Close connections idle longer than this that hold no subscription; `0` disables this sweep only. |
| `CONN_SWEEP_SECONDS` | `60` | How often the alarm runs the idle, orphan and info cache sweeps; `0` disables all three. |
| `CONN_EVICT_MIN_IDLE_SECONDS` | `10` | Minimum idle time before a subscription-less connection may be closed to free a slot. |
| `CONN_ORPHAN_SWEEP_SECONDS` | `3600` | How often the alarm removes the stored state of connections dropped without a close (after a deploy); `0` disables. |
| `SUB_MAX_PER_CONN` | `100` | Max subscriptions one connection may hold. |
| `SUB_MAX_FILTERS` | `10` | Max filters in one `REQ` (NIP-11 `max_filters`). `0` refuses every `REQ`. |
| `SUB_MAX_FILTER_VALUES` | `10` | Max values in one filter field (`ids`, `authors`, `kinds`, `#p`, `#e`). |
| `SUB_MAX_ROUTING_KEYS` | `1000` | Max routing keys (`authors`/`#p`, `ids`, `#e` values) across all of a connection's subscriptions. |
| `QUOTA_DAILY_PERCENT_PER_IP` | `10` | Percent of the Free plan's daily quota one client address may use per UTC day, up to 5 decimals (`0.01`). Storage rows written (100 units each, removal included) and read (2 units each), and frames (5 units each) are counted: `10` is 10,000 rows written, 500,000 read or 200,000 frames. Past it the next frame but `CLOSE` is refused as `rate-limited:`, the connection is closed, and new connections get 429 until 00:00 UTC. An app whose `REQ` was refused gets its NWC requests refused too when no other subscription would receive the answer. `0` disables. Replaces `WRITE_DAILY_ROWS_PER_IP`, which is no longer read. At `10`, an Alby Hub gets about 4,500 transactions a day with 10 apps and 420 with 100 (see `docs/design/quota-budget.md`). |
| `QUOTA_DAILY_PERCENT_PER_ASN` | `20` | The same for one autonomous system; `0` disables. Replaces `WRITE_DAILY_ROWS_PER_ASN`. |
| `EVENT_MAX_TAGS` | `10` | Max tags on one event. |
| `EVENT_MAX_CONTENT_BYTES` | `98304` | Max event `content` size in bytes. Covers the largest NIP-44 payload (87,472 base64 chars) plus the JSON envelope. |
| `WALLET_INFO_CACHE_MAX_UNPINNED` | `1000` | Max cached wallet info events that no subscription waits on (each limited to 4 KiB); `0` disables. Events of wallets with a live subscription are kept regardless, one per subscription. |
| `WALLET_INFO_CACHE_TTL_SECONDS` | `2592000` | Age, measured from `created_at`, past which the alarm removes an unpinned wallet info event; `0` disables. |
| `WALLET_INFO_CACHE_SWEEP_SECONDS` | `3600` | How often the alarm removes expired wallet info events; `0` runs it on every alarm. |

The `WALLET_INFO_CACHE_*` variables were named `INFO_CACHE_*` before. The old names are not read, so a deployment that sets them must rename them.

---

## 🛠 For Developers

### Common Commands
- **Build WASM:** `./scripts/build.sh` (Requires Rust + `wasm32` target + `worker-build`)
- **Local Dev:** `test/node_modules/.bin/wrangler dev` after `cd test && npm ci` (runs locally on port `8787` with the pinned wrangler)
- **Unit Tests:** `cargo test`
- **Integration Tests:** `./scripts/test.sh` (Runs E2E compilation, DO setup, and Node.js checks)

### Coding Standards
Mekhala compiles with `panic = "abort"`. To prevent isolates from crashing:
- **No panics:** Never use `unwrap()` or `expect()`. Handle errors with `?` or `match`.
- **Safe indexing:** Use `.get()` for slice/array access instead of bracket notation.
- **Storage state:** Every subscription update must call `sync()` to ensure active filters survive DO hibernation.

---

## 📄 License

Mekhala is open-source software under the [MIT License](LICENSE).
