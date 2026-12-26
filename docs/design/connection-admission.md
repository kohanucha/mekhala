# Connection admission

How the relay decides which WebSocket upgrades it accepts, and how it removes connections that are idle or gone.

Every WebSocket upgrade passes four gates in
`CloudflareTransport::accept_new_connection`, in this order:

1. `CONN_MAX_PER_ASN` — connections sharing one autonomous system.
2. The daily quota share: an address or network that has used it gets 429
   (503 when the usage cannot be read), before it may close an idle
   connection of its own (see `quota-budget.md`).
3. `CONN_MAX_PER_IP` — connections sharing one address tag. An IPv6 tag covers
   the /64, since one client can use every address in it. On reaching it, the
   longest-idle connection **of that address** that holds no subscription is
   closed, once idle for 2 s; with none the upgrade gets 429. Alby Go opens a
   connection on every wallet switch and leaves the old one open, so refusing
   locked the user out until the idle sweep ran.
4. `CONN_MAX_TOTAL` — the relay total. On reaching it, the longest-idle
   connection **that holds no subscription** is closed to free a slot (only
   when it has been idle at least `CONN_EVICT_MIN_IDLE_SECONDS`); with no such
   connection the upgrade gets 429. A connection whose stored state cannot be
   read counts as subscribed, for eviction and the idle sweep alike: closing
   a hibernated wallet would delete its `conn:`, while a full relay only
   costs the newcomer a 429.

   Only open sockets count here. One the relay closed stays in
   `get_websockets()` as closing until the client answers, which a client
   that lost its network never does: counting it would keep its slot, and
   eviction would pick it again instead of a client that can be closed. The
   first two caps do count closing sockets. The network cap is checked before
   an address may close one of its own, so one client cannot pile them up;
   with `CONN_MAX_PER_ASN=0` nothing bounds them.
   Frames from a closing socket are dropped, so it cannot use the relay above
   the cap.

The identity is decided in the Worker, not in the Durable Object: `connect()`
reads `cf.asn()` and `CF-Connecting-IP`, hashes the address into a fixed-length
tag, then sets `x-mekhala-client-ip-tag` / `x-mekhala-client-asn` on the
forwarded request after deleting any client-supplied value under those names
(`src/cloudflare/identity.rs`). Per-address counting is therefore only as
trustworthy as `CF-Connecting-IP`; `asn` is edge-derived and is the
rotation-resistant backstop.

Identity and a last-seen timestamp ride on the WebSocket attachment
(`serialize_attachment`), so they survive hibernation at no storage cost; the
timestamp is refreshed at most every 30 s. `CONN_IDLE_TIMEOUT_SECONDS` closes
connections that hold no subscription and have been silent that long, driven
by the Durable Object alarm (`alarm()`), which re-arms itself every
`CONN_SWEEP_SECONDS` while sockets exist. An idle timeout of 0 skips only this
sweep: the alarm keeps running the orphan and info cache sweeps.
`CONN_SWEEP_SECONDS=0` turns the alarm off, and the Durable Object logs a
warning when it starts.

When a client closes, `websocket_close` answers with 1000. The runtime does not
do it for a hibernatable socket, and the client would wait 10 s and see 1006.

## Connections lost without a close

A deploy, an eviction or a crash drops every socket of the old instance, and
the new instance never gets a close event for them. Their `conn:` state and
`pk:`/`eid:`/`etag:` memberships would otherwise stay forever: `load_indexed`
only prunes ids whose `conn:` is missing, and here it is present. Two paths
remove them:

- **On the next delivery** (`process_responses`): a recipient whose socket is
  not in `get_websockets()` gets `on_terminate`, and any later send to that id
  is skipped. Hibernated sockets stay listed, so a missing one is really gone.
  An event that shares only a routing key with the subscription, not its
  filter, delivers nothing and leaves the connection to the alarm.
- **On the alarm** (`WalletRegistry::prune_orphaned_connections`): compares the
  `conn:` keys with the live socket ids and removes the rest, for subscribers
  no event ever reaches. A full pass runs at most once per
  `CONN_ORPHAN_SWEEP_SECONDS` (one `get` of `orphan_sweep_at` otherwise) and removes
  at most 128; a pass cut short by that limit is not recorded, so the next
  alarm continues. The sweep holds the engine lock, so a new connection cannot
  save state between reading the sockets and comparing them with storage.

Trade-offs: per-address caps put CGNAT and corporate NAT users in one bucket,
so keep them generous (or disable them) where that matters; a wallet that is
merely idle keeps its subscription and is never swept.
