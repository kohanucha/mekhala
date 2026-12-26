# Daily quota budget

**Status: implemented.** `QuotaBudget` (`src/nostr/quota_budget.rs`): the
unit and the names (#144), writes (`write-budget.md`), rows read with the
count kept across hibernation (`ReadMeter`, `src/nostr/read_meter.rs`, #145),
and the frame price, the disconnect of a spent client and the
per-connection limit below. The open questions are not settled.

## Why

The Free plan gives the whole account, per UTC day: 100,000 rows written,
5,000,000 rows read and 100,000 Durable Object requests. Past any of them,
storage operations or requests fail for everyone until 00:00 UTC. The write
budget (#141) bounds only the first. Measured on local workerd and production
(December 2026):

- **Reads.** Every `p` and `e` tag of an event is a routing key read, and
  nothing is charged for it. Since #143 an NWC event carries at most one of
  each, so it reads at most 4 keys (author, `p`, `eid`, `e`); one address with
  10 connections at 120 frames a minute reads 4,800 rows a minute, the day's
  5M in about 17 hours. A kind 5 still takes 10 `p`/`e` tags: 12 routing keys
  plus the author's `info:` key, which a miss reads again every time
  (measured on local workerd: 13 reads each, 4 for a Hub-like `e` + `k`
  deletion, 12 when the author's info is cached in memory). That is about 15,600 rows a minute, 5M in
  about 5.3 hours. The same costliest `REQ` sent again reads 400 keys and is
  charged 3 rows.
- **Messages.** A frame the relay does not understand touches no storage (200
  of them on production: no storage operation). One address can still send 10
  × 120 × 1,440 = 1.73M frames a day. Cloudflare's pricing counts incoming
  WebSocket messages at 20:1 as requests; whether the Free plan's limit does
  too is not stated. At 20:1 one address uses 86% of the requests, at 1:1 the
  day is gone in about 1.4 hours.
- **Alby Hub.** A Hub sends every notification to each of its apps twice
  (23196 and 23197), on one connection. With 10 apps a transaction is 21
  frames, so 6 transactions in a minute close it (1008). A Hub with more than
  60 apps is closed as it connects (one `REQ` and one info event per app).
  Raising the per-connection limit alone would hand the same frames to an
  attacker; it is safe only once a daily budget bounds the total.

## The unit

One budget counts every quota in shares of the day. A day is 10,000,000 units:

| Use | Units | Because |
|---|---|---|
| Row written (deletes included) | 100 | 100,000 a day |
| Row read | 2 | 5,000,000 a day |
| Inbound frame | 5 | 2,000,000 a day at 20:1 (100 at 1:1) |

An address may spend 10% of the day (1,000,000 units) and a network 20%
(2,000,000), the shares the write budget uses today: 10,000 and 20,000 rows
are exactly those amounts at 100 units a row. Five networks are still needed
to spend a whole quota.

## What is charged, and when

- **Writes: before, as now.** A `REQ` and a stored info event are charged for
  their rows and the later removal before anything is written (see
  `write-budget.md`). Cleaning up is never refused.
- **Frames and reads: after.** Every admitted frame is checked at the door: if
  the client's address or network has used its share (at the limit counts),
  the frame is refused before any work (`OK false` for an `EVENT`, `CLOSED`
  for a `REQ`, `NOTICE` otherwise, each `rate-limited:`), except `CLOSE`,
  which always runs. It is parsed only to name the event or subscription in
  the answer. A frame that passes is charged 5 units plus 2 per row it read,
  when it is done. A key asked for counts as a
  row read whether or not it is found: Cloudflare does not say whether a miss
  is billed. A listing counts the rows it returns, at least one. The overshoot is at most one frame (the costliest `REQ` reads about
  600 rows, 1,200 units, 0.1% of an address's share).
- **Reads are counted by a wrapper around `Storage`**, charged to the client
  named by `bill_to` while its frame is handled and to nobody otherwise, so
  the alarm's sweeps are not billed to whoever spoke last, and a new read path
  cannot be forgotten.

## Keeping the count across hibernation

The relay hibernates after about 10 s of silence and loses memory. A count kept
only there lets a client start over by pausing; saving it with every frame
would write a row per frame. The draft:

1. Each socket's attachment carries `unsaved`: the units its frames have used
   since the usage was last saved. The attachment survives hibernation and
   costs no storage. It must be updated on every charged frame (today it is
   refreshed at most every 30 s), since the last frames before a pause are the
   ones a pause would erase. Measured on local workerd (5,000 frames, five
   runs, baseline and per-frame write alternated twice): 100.2 and 100.9 µs a
   frame without, 101.9 and 103.9 with, so about 2 to 3 µs, inside the runs'
   own spread. Production CPU per frame is 0.1 to 5 ms.
2. After a wake, the transport hands each live socket's `unsaved` to the
   budget, which adds it per address and network to the stored usage. A relay
   asleep across midnight counts what the attachments held as today's, which
   only errs on the high side.
3. The usage is saved (one row, charged 100 units): with every write charge
   (as today), when an account's unsaved units pass 50,000, and when a socket
   with unsaved units closes (cleaning up is never refused). After a save, or
   at midnight, every attachment's `unsaved` goes back to 0.

A socket that disappears without a close event loses its unsaved units; the
orphan sweep only knows its id. That is bounded by 50,000 units per socket.

## A spent client is disconnected

A refused frame still counts as a Durable Object request, so refusing frame
by frame would let a client over its share keep spending the shared quota: 10
connections at 120 frames a minute are 1.73M frames a day, 86% of the
requests at 20:1. The first frame refused at the door is answered, then the
socket is closed with 1008, and a new connection from an address or network
over its share gets 429 before it is accepted. That check reads the usage
once per wake. Reconnecting in a loop still costs a request per attempt;
only a Cloudflare rate limiting rule in front of the Worker bounds that.

## The per-connection limit

With the daily share bounding totals, the per-minute limit only has to stop
short bursts. It grows with the connection's subscriptions:
`CONN_MAX_MESSAGES_PER_MINUTE + 20 × subscriptions`. The count is kept in
the socket's attachment, updated after each `REQ` and `CLOSE`, so it
survives hibernation without a read. A Hub with 10 apps gets 320 frames a minute, enough for 15
transactions; one with 100 apps, 2,120. An attacker can buy subscriptions
(3 to 5 rows, 300 to 500 units, each), but whatever they send is still
charged to the daily share.

## What users get

Per address and day (1,000,000 units), from the measured costs:

| Use | Units | Per day |
|---|---|---|
| One Alby Go payment (5 frames, 13 reads, 5 rows) | 551 | about 1,800 |
| One Hub transaction with 10 apps (21 frames, about 63 reads) | 231 | about 4,300 |
| Hub start with 10 apps (20 frames, 10 `REQ`, 10 info events) | about 8,300 | — |
| Attacker: unknown frames at the full rate | 6,000 a minute | spent in 2.8 hours |
| Attacker: kind 23194 with one `p` and one `e` (4 reads, 13 units) | 15,600 a minute | spent in 64 minutes |
| Attacker: kind 5 with 10 `p`/`e` tags (13 reads, 31 units) | 37,200 a minute | spent in 27 minutes |

"At the full rate" is 10 connections at 120 frames a minute, 1,200 frames.

People behind one address share its share, as with the write budget.

## How many apps one Hub can serve

Measured on `wrangler dev` at 1d4ad04 (2026-12-26), default limits. Alby
Hub keeps one socket with a `REQ` per app plus one legacy `REQ`, publishes
an info event per app at start, and sends every app two notifications
(23196 and 23197) per transaction. Its 23195 responses were not simulated,
and no real Hub has confirmed these numbers yet.

- **At most 99 apps per Hub socket:** the app `REQ`s plus the legacy one
  must fit in `SUB_MAX_PER_CONN` (100).
- **Per minute, not a limit in practice.** The limit is
  `120 + 20 × (apps + 1)`, so about `10 + 70 / apps` transactions a minute
  fit. Gaps of more than about 10 s let the relay hibernate, which starts a
  new window.
- **Per day, the real limit.** A notification costs 11 units (5 for the
  frame and 3 rows read), so a transaction costs `22 × apps` and each Hub
  start about `830 × apps`. At the default 10% share, an address gets about
  `(1,000,000 − 830 × apps) / (22 × apps)` transactions a day:

  | Apps | Transactions a day |
  |---|---|
  | 1 | about 45,000 |
  | 10 | about 4,500 |
  | 60 | about 720 |
  | 100 | about 420 |

  Every restart takes its start cost again. The share belongs to the
  address, so anything else on that IP uses it too. Once it is spent, the
  Hub is cut off until 00:00 UTC.

## Decisions (2026-12-25)

1. **A frame is priced at 20:1 (5 units),** the only rule Cloudflare
   publishes. If the Free plan turns out to count 1:1, the price becomes 100
   and nothing else changes.
2. **The old names are dropped.** `QUOTA_DAILY_PERCENT_PER_IP` (default 10)
   and `QUOTA_DAILY_PERCENT_PER_ASN` (default 20), `0` disables, replace
   `WRITE_DAILY_ROWS_PER_IP` / `_PER_ASN`, which are no longer read. A share
   takes up to 5 decimals (`0.01` is 1,000 units), read as fixed point.
3. **Wallet events are not exempt.** A wallet behind an address or network
   over its share has its responses refused until 00:00 UTC: exempting a kind
   would let an attacker send that kind instead.
4. **A spent client is disconnected (2026-12-26),** and refused at connect,
   rather than refused frame by frame (see above).

## Open questions

1. **Kind 5 tags.** #143 limits NWC kinds to one `p` and one `e`; a kind 5
   still reads up to 13 keys. With the budget it costs its sender its share in
   27 minutes and cannot pass it, so a limit there only saves share, not quota.
   A deletion needs no `p` tag and Alby Hub sends one `e`.

## Tests it would need

- A frame over the share is refused before parsing; `CLOSE` still runs.
- Reads made while a frame is handled are charged to its client; sweep reads
  are not.
- Usage survives a simulated hibernation through the attachments, and a socket
  closed with unsaved units saves them.
- The per-connection limit grows with subscriptions and survives a wake.
- Each refusal fails when its check is removed.
