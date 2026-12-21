# Info cache

How `kind` 13194 wallet info events are cached, bounded and replaced.

`kind` 13194 events are cached so a hibernated or freshly connected client can
still answer a wallet-discovery `REQ`. Each cached event occupies one
key, `info:<author>`. An author has one info event, so a deletion by `e` tag
reads that key and compares the id. Earlier versions also wrote
`infoid:<event id>`; nothing reads or removes the keys they left.

Each event is limited to `MAX_INFO_EVENT_BYTES` (4 KiB of stored JSON,
`src/nostr/limits.rs`); a larger one gets `OK false` before its signature is
checked. A real info event is a method list and two short tags, well under
1 KiB, while the general content limit is 96 KiB for NIP-44 requests. Without
this cap, 1,000 cached events could hold ~128 MB, and the enumeration below
would exceed the Durable Object's memory on every alarm.

Clients need the cache, not only discovery. `@getalby/sdk` (8.x and 9.x)
asks for the wallet's info event before the first request of every
`NWCClient` to pick the encryption, and rejects after 10 s with "no info event
(kind 13194) returned from relay". A missing event therefore breaks every new
client of that wallet, and Alby Hub publishes its info events only at startup
and when an app changes, so a Hub that runs for months keeps old ones.

### Pinned and unpinned events

An info event is **pinned** while a stored subscription waits on its author.
Each subscription in `conn:<id>` pins at most one author: the first of its
`#p` values, then of its `authors` values, each in hex order, that has a
cached event (`subscription_pin` in `src/nostr/wallet_info_cache.rs`).

- A wallet service subscribes to requests addressed to it
  (`{kinds:[23194], "#p":[<wallet>]}`); Alby Hub keeps one such subscription
  per app, each with its own wallet key. That pins every app's info event.
- A client subscribes to its wallet's notifications
  (`{kinds:[23197], authors:[<wallet>], "#p":[<client>]}`). Its own key has no
  info event, so the wallet in `authors` is pinned.

Pins are read from `conn:` rather than from `pk:`: `conn:` holds what each
connection subscribes to now and survives hibernation, so a wallet whose
socket sleeps stays pinned. One pin per subscription bounds the pinned events
by `CONN_MAX_TOTAL × SUB_MAX_PER_CONN` (10,000 with the defaults) with no
setting of its own; ten `#p` values in one subscription still pin one wallet.

Pinned events are exempt from both bounds below. A kind `5` deletion still
removes one, since that is the author's own request.

### Bounds on unpinned events

- `WALLET_INFO_CACHE_MAX_UNPINNED` caps how many unpinned events are kept. Enforced
  on publish (`WalletInfoCache::cache`) because the publisher decides how many keys exist;
  one publish over the cap trims the unpinned events back to 90% of it, so a
  burst pays for one enumeration rather than one per publish. Eviction drops
  the oldest `created_at` first.

  Because the publisher also controls how often that check runs, it may not
  cost a listing per publish: `WalletInfoCache` keeps an in-memory `count`
  hint (every cached event) and `pinned_count` (pinned at the last
  enumeration), and only an unknown hint (first publish after a wake) or a
  count past `max + pinned` triggers the enumeration. The hint is reseeded by
  every enumeration and moved by every write and delete. A hint that drifts
  high only forces a redundant listing; one that drifts low would weaken the
  cap, which is why the alarm reseeds it instead of trusting it forever.
- `WALLET_INFO_CACHE_TTL_SECONDS` expires unpinned events, measured from the event's
  own `created_at`. Enforced on the Durable Object alarm, at most once per
  `WALLET_INFO_CACHE_SWEEP_SECONDS` (default: an hour, since each run lists every
  `info:` and `conn:` key), so a cache nobody reads still shrinks, and on read: `WalletInfoCache::get` deletes an expired event whose
  author was not pinned at the last enumeration. After a wake, and after a
  `REQ` that names a pubkey (it may pin one the last trim did not see), the
  pins are unknown until the next trim, so the event is served and that trim
  decides; a live wallet keeps working, at the cost of serving a stale
  event to a few reads.

### One enumeration

Both bounds run through `WalletInfoCache::trim`. It lists `info:`
128 entries per page, keeping only each event's author, id and `created_at`,
then lists `conn:` 32 states per page (a state may be 64 KiB) to find the
pins. The number of cached wallets is not tracked anywhere that survives
hibernation, so the listing is the only way to size the cache. The same pass
deletes events over the size cap that were stored before it existed. `0`
disables either bound; setting both to `0` removes the enumeration entirely,
and with it the pins, which nothing then needs.

A listing that fails on any page, `info:` or `conn:`, changes nothing: no
eviction (part of the cache is not the cache, and part of the connections
could leave a live wallet unpinned) and the hints stay as they were.
`Storage::list_page` returns `Err` for that, never an empty page.

`NostrEngine::run_maintenance`, which the alarm calls, runs the orphan sweep
before the trim, so a connection dropped
without a close (a deploy) stops pinning once its state is removed. Until
then, at most `CONN_ORPHAN_SWEEP_SECONDS`, it still pins; with that sweep off
(`0`) it pins until an event wakes it, and the Durable Object logs a warning
at startup.

Cost at the default limits, with every event at the 4 KiB ceiling: 1,000
unpinned plus 10,000 pinned events is about 44 MiB, and a trim reads 11,000
`info:` rows (86 pages) plus 100 `conn:` rows. Reaching that needs every
connection slot (at least 10 addresses across 5 networks) holding 100
subscriptions; real info events are under 1 KiB.

Kind 13194 is replaceable (NIP-01), so `cache` only replaces the cached
event with a newer one: a later `created_at` wins, and on a tie the lower id.
Anyone who saw an older info event can send it again with its valid
signature; without this rule it would roll the cache back to capabilities or
an encryption the wallet no longer uses. An older event is still answered
`OK true`, but it is neither stored nor sent to live subscribers, who would be
rolled back the same way. Sending the cached event again costs no write.

Known limitation: a deletion (kind `5`) leaves nothing behind, so the deleted
info event can be cached again by sending it once more. It then stays until it
expires by `WALLET_INFO_CACHE_TTL_SECONDS`, and never expires while a subscription
pins its author. A tombstone in `info:<author>` would close that, at the cost of a second value shape in every reader of the family and a rule to
expire tombstones when both bounds are `0`; it was left out on purpose. A
wallet's own new info event is unaffected, since it is signed with a later
`created_at`: a deletion by `e` tag must name the cached event's id, and one
by `a` or `k` tag (or neither) removes only an event no later than its own
`created_at` (NIP-09), so replaying an old deletion leaves it in place. A
deletion whose `a` and `k` tags name only other events leaves it too. Next to
`e` tags, an `a` tag still counts, but a `k` tag only describes the ids.

Trade-off: TTL is measured against `created_at`, which the publisher controls.
A wallet that republishes or stays subscribed keeps its entry; one that does
neither disappears after 30 days and its `REQ` simply returns nothing, which
is the same answer the relay gave before the event was ever published.

Trade-off: eviction drops the oldest `created_at`, and anyone may publish.
Fresh keys can publish `WALLET_INFO_CACHE_MAX_UNPINNED` info events dated up to 15
minutes ahead and push every unpinned wallet out of the cache. A wallet with a
live subscription is pinned and keeps its event; one that is offline loses it
and is found again when it next publishes, which Alby Hub does at startup.
Pinning costs whoever wants it a subscription slot, which the connection caps
and `SUB_MAX_PER_CONN` already bound. See ADR 0003.

`cache` writes the new event before it touches anything else: when the
write fails, memory and the hint stay as they were. When the cached event cannot be read, nothing is written: the
replaceable rule needs it, and without it a replayed older event would win.
Either way the wallet gets `OK false` (`error: could not save info event`), so
it knows to send the event again, and the event is not routed.

A deletion follows the same rule. When storage cannot read or remove the info
event, the author gets `OK false` (`error: could not delete info event`), the
event stays cached and the deletion is not routed.

## Scope: author-only discovery

The cache is keyed by author, so a `REQ` can only replay an event whose author is
one of the filter's values. `{kinds:[13194], "#p":[<app pubkey>]}` replays
nothing and just EOSEs, and `Filter::matches` still requires a real `p` tag, so
even `#p:[<wallet pubkey>]` matches only an info event that carries that tag.
That is deliberate: the wallet-auth / one-click Nostr flow, where a wallet
introduces itself to an app it has never met, is out of scope. Adding it back
means indexing `p` tags again, which the single key above avoids (a single
alias key per app would let any publisher hide another wallet, and replaying
every announcement for an app multiplies the bytes one `REQ` can pull).

A live publish is unaffected: it is routed like any other NIP-01 event, so an
app already subscribed when the wallet publishes still receives it. Only
replay — the case where the app subscribes after the fact — has no path.

Keys from earlier versions (`info-p:` aliases of the version that indexed `p`
tags, `rate:` counters of the Lightning Address limiter) were removed by an
alarm sweep, dropped in 2026-12 once production had run it long enough.
Nothing reads either prefix, so a key that remains only takes up space.
