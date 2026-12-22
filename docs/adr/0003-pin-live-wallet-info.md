# ADR 0003: Pin the Info Events of Live Wallets

## Status
Accepted

## Context
Anyone may publish a kind 13194 info event, and the cache keeps at most
`INFO_CACHE_MAX_EVENTS` (1000), evicting the oldest `created_at` first. Fresh
keys could therefore push every real wallet out of the cache, and expiry
(30 days) removed the event of a wallet that is online but has not
republished. Alby Hub publishes at startup and when an app changes, so a Hub
that runs for months is that case.

That was documented as "only discovery is affected", which is wrong:
`@getalby/sdk` asks for the info event before the first request of every
`NWCClient` to choose the encryption, and fails after 10 s without it. Alby
Go creates a new client on every start, so a missing event breaks the wallet
for every new session.

## Decision
An info event is pinned while a stored subscription waits on its author, and
pinned events are exempt from the size cap and from expiry.

- Pins come from `conn:<id>`: each subscription pins the first of its `#p`
  values, then its `authors` values, in hex order, that has a cached event.
  One pin per subscription, so the pinned set is bounded by
  `CONN_MAX_TOTAL × SUB_MAX_PER_CONN` with no setting of its own.
- `INFO_CACHE_MAX_EVENTS` becomes `INFO_CACHE_MAX_UNPINNED` and caps only
  unpinned events. A publish trims when the count passes `max + pinned`.
- `get_info` deletes an expired event only when its author was unpinned at the
  last enumeration. The pins are unknown after a wake and after a `REQ` that
  names a pubkey, since it may pin one the last trim did not see; until the
  next trim the event is served.
- The alarm runs the orphan sweep before the info trim.
- A kind 5 deletion still removes a pinned event.

Rejected:

- `pk:` membership as the signal. An orphaned id stays in `pk:` up to an hour
  after a deploy, a `REQ` for the info event is itself in `pk:` by the time
  the replay reads it, and a per-connection budget counted across `pk:` pages
  depends on key order, which publishers choose.
- The in-memory index. A hibernated wallet is not in it, and those are the
  wallets that most need the event kept.
- A separate `INFO_CACHE_PINS_PER_CONN`. Alby Hub uses one subscription per
  app, so any value under `SUB_MAX_PER_CONN` would leave some apps of a large
  Hub unpinned; tying pins to subscriptions needs no second limit.
- A switch to turn pinning off. Off, the relay is open to the flood again; a
  revert is the rollback.

## Consequences
- A live wallet keeps its event through a flood and past 30 days.
- The cache can hold up to 1,000 unpinned plus 10,000 pinned events, about
  44 MiB at the 4 KiB ceiling, and each trim lists `conn:` as well as `info:`.
  Amended 2026-12-13: the alarm trims at most once per
  `INFO_CACHE_SWEEP_SECONDS` (default 3600) rather than on every alarm, which
  cost 1,440 × (info events + connections) rows read a day. The cap is still
  enforced on publish; expiry may wait up to that interval.
  Amended 2026-12-16: every `INFO_CACHE_*` setting is now named
  `WALLET_INFO_CACHE_*`; the old names are not read.
  Amended 2026-12-21: `get_info` no longer checks the age. Only the trim
  expires events, so the pins are not kept between trims, and an expired event
  is served until the next one.
- `INFO_CACHE_MAX_EVENTS` is no longer read; a deployment that set it in the
  dashboard must rename it.
- Right after a wake or a `REQ` that names a pubkey, an expired event of a
  wallet that is gone may be served until the next trim.
- A deleted info event that is sent again stays cached while its author is
  pinned (no tombstone, as before).
