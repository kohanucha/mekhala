# Inbound message budget

The per-connection budget every client frame is charged against.

Every WebSocket frame a client sends is charged against a per-connection budget
(`CONN_MAX_MESSAGES_PER_MINUTE`, default 120, plus 20 for each subscription
the connection holds, so a wallet serving many apps is not cut off) before it
is parsed or allowed to touch storage. The subscription count is kept in the
socket's attachment and updated after each `REQ` and `CLOSE`. Past the budget the relay sends one `NOTICE` ("rate limited,
retry in Ns") and closes with 1008; the caller stops there, so nothing is
parsed, no signature is checked, and no storage operation is issued. Frames
that arrive after the close are dropped without a log line.

The window lives in memory on the Durable Object
(`ConnectionRegistry::admit_message`, using `util::window::WindowCounter`),
not in storage: persisting it would put
a write in front of every frame, and a socket that hibernates has been silent
long enough for a fresh window to be the right answer. A reconnect gets a new
id and a fresh window, so the admission caps — not this budget — are what bound
how often a client can start over; the budget bounds what one connection can
spend while it is here.

Why it exists: one `REQ` reads and writes every routing key its filters
reference (up to 400 under the default filter limits), and an `EVENT` pays a Schnorr
check, all inside the one Durable Object every connection of a region shares.
Without a budget, one client could keep that object busy and starve everyone
else. Two smaller rules go with it:

- A `CLOSE` for a subscription the connection does not have writes nothing
  (`WalletRegistry::unsubscribe` checks `WalletIndex::has_subscription`
  first). It costs the budget unit, and one read of `conn:<id>` when no
  subscription of the connection is in memory.
- A refused frame is not counted, so a client that backs off keeps the rest of
  its window.

Trade-off: the budget is per connection, and a client that reconnects starts a
fresh one. That is delegated to the admission caps. Storage writes have their
own budget, which follows the address (see `write-budget.md`).
