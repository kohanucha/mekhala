# Daily write budget

How many storage rows one client may make the relay write per UTC day.

The Free plan allows 100,000 rows written a day for the whole relay, deletes
included; past that, storage operations fail for everyone until 00:00 UTC. A
`REQ` with 400 new routing keys writes 801 rows with its removal, so inside
its message budget one connection could use up the day in about a minute.

`WriteBudget` (`src/nostr/write_budget.rs`) limits each client address
(`WRITE_DAILY_ROWS_PER_IP`, default 10,000) and each network
(`WRITE_DAILY_ROWS_PER_ASN`, default 20,000). The identity is the one on the
socket's attachment (see `connection-admission.md`), so a reconnect does not
start over.

## What is charged

| Frame | Rows charged |
|---|---|
| `REQ` | 2 × (1 + routing keys the connection did not have) + 1 |
| Kind 13194 that is stored | 2 + 1 |
| Anything else | 0 |

Every row is charged twice, when it is added: once for the write and once for
its removal by a later `CLOSE`, disconnect, deletion or sweep. Removing is
therefore never refused, and a client over its budget cannot leave state
behind. The `+ 1` is the row that saves the usage. An NWC request or response
writes nothing and is not charged.

Over the budget a `REQ` gets `CLOSED` and an info event `OK false`, both with
a `rate-limited:` reason.

A refused `REQ` is handled like any other: the connection's NWC requests
(kind 23194) whose response no other subscription of it would receive get
`OK false` (`NostrEngine::would_miss_response`). Alby's js-sdk ignores the
`CLOSED` and sends the request anyway, so without this the wallet would pay
and the app would report a timeout. What a wallet sends (responses,
notifications) writes nothing and always passes.

The first refusal of each account is logged as a warning.

## How usage is kept

Usage is saved with every charge under one key, `write_budget`, for every
client together: one row, paid by the charge. Memory alone would not do: the
relay hibernates after about 10 s of silence and forgets it, so a client could
start over by pausing (measured on local workerd). A save delayed by a timer
would keep the Durable Object awake and billed for duration instead.

A save that fails refuses the charge with `error:` and keeps it counted in
memory, so the next save includes it.

If the stored usage cannot be read, the charge is refused with `error:`:
counting from zero would save over the real usage.

## Limits of this

- Clients in five networks or more can still use up the day together.
- Users behind one address or mobile network share its budget. A wallet and
  an app with ten payments wrote 9 rows and are charged 13, so an address
  has several hundred such sessions a day.
- The saved usage holds every address and network seen that day, and each
  save rewrites all of it.
- Connection id blocks and the alarm are not charged.
