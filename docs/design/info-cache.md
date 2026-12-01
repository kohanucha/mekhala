# Info cache

How `kind` 13194 wallet info events are cached, bounded and replaced.

`kind` 13194 events are cached so a hibernated or freshly connected client can
still answer a wallet-discovery `REQ`. Each cached event occupies exactly two
keys, `info:<author>` (the event) and `infoid:<event id>` (reverse mapping).

Each event is limited to `MAX_INFO_EVENT_BYTES` (4 KiB of stored JSON,
`src/nostr/limits.rs`); a larger one gets `OK false` before its signature is
checked. A real info event is a method list and two short tags, well under
1 KiB, while the general content limit is 96 KiB for NIP-44 requests. Without
this cap, 1,000 cached events could hold ~128 MB, and the enumeration below
would exceed the Durable Object's memory on every alarm.

The number of events is bounded by two independent settings:

- `INFO_CACHE_MAX_EVENTS` caps how many events are kept. Enforced on publish
  (`cache_info`) because the publisher decides how many keys exist; one publish
  over the cap trims back to 90% of it so a burst pays for one enumeration
  rather than one per publish. Eviction drops the oldest `created_at` first,
  and takes the `infoid:` mapping with it.

  Because the publisher also controls how often that check runs, it may not
  cost a listing per publish: `WalletRegistry` keeps an in-memory `info_count`
  hint, and only an unknown hint (first publish after a wake) or a hint at the
  cap triggers the enumeration. The hint is reseeded by every enumeration and
  moved by every write and delete. A hint that drifts high only forces a
  redundant listing; one that drifts low would weaken the cap — which is why
  the alarm reseeds it instead of trusting it forever. A listing that fails on
  any page changes nothing: no eviction (part of the cache is not the cache)
  and the hint stays as it was. `Storage::list_page` returns `Err` for that,
  never an empty page.
- `INFO_CACHE_TTL_SECONDS` expires events, measured from the event's own
  `created_at`. Enforced on read (`get_info` treats an expired event as absent
  and deletes it) and on the Durable Object alarm, so a cache nobody reads
  still shrinks.

Both bounds run through `WalletRegistry::trim_info_cache`, which needs an
enumeration — `Storage::list_page("info:", ...)` — because the number of cached
wallets is not tracked anywhere that survives hibernation. It reads 128 entries
per page and keeps only each event's author, id and `created_at`, so memory is
one page however large the cache is. The same pass deletes events over the
size cap that were stored before it existed. `0` disables either bound;
setting both to `0` removes the enumeration entirely.

Kind 13194 is replaceable (NIP-01), so `cache_info` only replaces the cached
event with a newer one: a later `created_at` wins, and on a tie the lower id.
Anyone who saw an older info event can send it again with its valid
signature; without this rule it would roll the cache back to capabilities or
an encryption the wallet no longer uses. An event that does not replace the
cached one is still answered `OK true` and routed to live subscribers, but
not stored; sending the cached event again costs no write.

Known limitation: a deletion (kind `5`) leaves nothing behind, so the deleted
info event can be cached again by sending it once more, until it expires by
`INFO_CACHE_TTL_SECONDS`. A tombstone in `info:<author>` would close that, at
the cost of a second value shape in every reader of the family and a rule to
expire tombstones when both bounds are `0`; it was left out on purpose. A
wallet's own new info event is unaffected, since it is signed with a later
`created_at`.

Trade-off: TTL is measured against `created_at`, which the publisher controls.
A wallet that republishes keeps its entry; one that never republishes
disappears after 30 days and its discovery `REQ` simply returns nothing, which
is the same answer the relay gave before the event was ever published.

Trade-off: eviction drops the oldest `created_at`, and anyone may publish.
Fresh keys can publish `INFO_CACHE_MAX_EVENTS` info events dated up to 15
minutes ahead and push every real wallet out of the cache. Only discovery is
affected: an app that subscribes afterwards finds no info event until the
wallet publishes again, while NWC requests and responses never go through the
cache. Bounding who may publish would need per-address counters in storage;
the message budget and the connection caps are what limit it today.

`cache_info` writes the new event before it touches anything else: when the
write fails, memory, the hint and the previous event's `infoid:` mapping stay
as they were. When the cached event cannot be read, nothing is written: the
replaceable rule needs it, and without it a replayed older event would win.

## Scope: author-only discovery

The cache is keyed by author, so a `REQ` can only replay an event whose author is
one of the filter's values. `{kinds:[13194], "#p":[<app pubkey>]}` replays
nothing and just EOSEs, and `Filter::matches` still requires a real `p` tag, so
even `#p:[<wallet pubkey>]` matches only an info event that carries that tag.
That is deliberate: the wallet-auth / one-click Nostr flow, where a wallet
introduces itself to an app it has never met, is out of scope. Adding it back
means indexing `p` tags again, which the two-key layout above avoids (a single
alias key per app would let any publisher hide another wallet, and replaying
every announcement for an app multiplies the bytes one `REQ` can pull).

A live publish is unaffected: it is routed like any other NIP-01 event, so an
app already subscribed when the wallet publishes still receives it. Only
replay — the case where the app subscribes after the fact — has no path.

Keys written by the version that did index `p` tags (`info-p:`) are deleted by
`prune_retired_keys()`, which the alarm calls. The same sweep removes the
`rate:` counters of the Lightning Address callback limiter that used to live in
this relay. Nothing writes either family any more, so the sweep is a one-way
migration: at most 128 keys per pass across both families, and its "already
empty" case is one `list_page` per family. To retire another key family,
add its prefix to `RETIRED_KEY_PREFIXES` in `src/nostr/wallet_registry.rs`.
