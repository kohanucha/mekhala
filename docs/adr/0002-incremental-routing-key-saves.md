# ADR 0002: Incremental Routing-Key Saves

## Status
Accepted

## Context
`sync()` re-read and rewrote every `pk:`/`eid:`/`etag:` key of a connection on
each `REQ` and `CLOSE`. At `SUB_MAX_ROUTING_KEYS` (1000) one small `REQ` cost
about 1000 rows read and 1001 written on a SQLite-backed Durable Object, which
bills per row, and the message budget allows 120 frames a minute per
connection. Removing memberships was already incremental
(`leave_dropped_keys`).

## Decision
A save writes `conn:<id>` plus the routing keys of the change only:

- `subscribe` adds the connection to every key the new subscription's filters
  reference, including keys it already belonged to. All of them are read, and
  the ones whose stored list lacks the connection are written. Checking the
  list, not what the connection referenced before, lets a repeated `REQ`
  restore a membership that was lost, and costs no write when none was.
- `unsubscribe` writes `conn:<id>` only; `leave_dropped_keys` removes the keys
  no remaining subscription references.

Invariant: the connection is a member of every key its stored subscriptions
reference. Only `on_terminate` (and the orphan sweep through it), the removal
delta (`leave_dropped_keys`, also on rollback) and `load_indexed` (when
`conn:<id>` is confirmed missing) remove a membership. A removal that fails
leaves an extra membership, which costs a read but never misroutes: delivery
still matches the filters.

## Consequences
- A `REQ` costs the keys it references (at most what the filter limits allow),
  not the connection's total; a `CLOSE` costs the keys it drops plus `conn:`.
- A membership lost some other way is restored only by a `REQ` that
  references that key again, not by any later `REQ` of the connection.
- `SUB_MAX_ROUTING_KEYS` stays: memory and `on_terminate` still scale with the
  connection's keys.
