use crate::cloudflare::config::CloudflareConfig;
use crate::cloudflare::connection::{
    admit, attachment_of, is_open, message_limit, reserve_id_block, Admission, AdmissionLimits,
    Attachment, ConnectionRegistry,
};
use crate::cloudflare::create_cors_response;
use crate::cloudflare::identity::{self, ClientIdentity};
use crate::log_debug;
use crate::log_error;
use crate::log_info;
use crate::log_warn;
use crate::nostr::engine::{EngineResponse, FrameOutcome, NostrEngine};
use crate::nostr::wallet_registry::Storage;
use crate::nostr::RelayError;
use futures::lock::Mutex;
use js_sys::{Object, Reflect};
use serde::Serialize;
use serde_wasm_bindgen::Serializer;
use std::cell::RefCell;
use std::collections::HashSet;
use wasm_bindgen::JsValue;
use worker::{
    durable_object, DurableObject, Env, Error, ListOptions, Request, Response, Result,
    ScheduledTime, State, WebSocket, WebSocketIncomingMessage, WebSocketPair,
};

/// How often a socket's attachment is refreshed with its last-seen time.
/// The attachment is the only record a hibernated socket leaves behind, so a
/// connection may be closed as idle up to this much early.
const ATTACHMENT_REFRESH_SECONDS: u64 = 30;

/// How long a connection must have been idle before it may be closed for a new
/// one from the same address: enough to send a first `REQ` after connecting.
/// Shorter than `CONN_EVICT_MIN_IDLE_SECONDS`, which can affect other clients.
const ADDRESS_EVICT_MIN_IDLE_SECONDS: u64 = 2;

/// Largest text frame the relay reads; a larger one gets a `NOTICE`.
const MAX_FRAME_BYTES: usize = 128 * 1024;

pub struct CloudflareStorage {
    storage: worker::Storage,
}

#[async_trait::async_trait(?Send)]
impl Storage for CloudflareStorage {
    async fn get(
        &self,
        key: &str,
    ) -> Result<Option<serde_json::Value>, crate::nostr::StorageError> {
        self.storage
            .get(key)
            .await
            .map_err(|e| crate::nostr::StorageError::from(e.to_string()))
    }
    async fn get_batch(
        &self,
        keys: Vec<String>,
    ) -> Result<std::collections::HashMap<String, serde_json::Value>, crate::nostr::StorageError>
    {
        let map = self
            .storage
            .get_multiple(keys)
            .await
            .map_err(|e| crate::nostr::StorageError::from(e.to_string()))?;
        let mut values = std::collections::HashMap::new();
        map.for_each(&mut |value, key| {
            let Some(key) = key.as_string() else {
                return;
            };
            // `Null` like `list_page`: readers treat it as an empty list.
            let value =
                serde_wasm_bindgen::from_value::<serde_json::Value>(value).unwrap_or_else(|_| {
                    log_warn!("get_batch: unreadable '{}'", key);
                    serde_json::Value::Null
                });
            values.insert(key, value);
        });
        Ok(values)
    }
    async fn put_batch(
        &self,
        entries: std::collections::HashMap<String, serde_json::Value>,
    ) -> Result<(), crate::nostr::StorageError> {
        // See docs/put_multiple_raw.md for why we use put_multiple_raw + Object.
        // A value that cannot be converted fails the whole put: skipping it
        // would commit the other entries and lose this one without a word.
        // An integer past 2^53 - 1 is one such value.
        let obj = Object::new();
        for (k, v) in &entries {
            let val = v
                .serialize(&Serializer::json_compatible())
                .map_err(|e| crate::nostr::StorageError::from(format!("'{k}': {e}")))?;
            if !Reflect::set(&obj, &JsValue::from(k.as_str()), &val).unwrap_or(false) {
                return Err(crate::nostr::StorageError::from(format!("'{k}': not set")));
            }
        }
        self.storage
            .put_multiple_raw(obj)
            .await
            .map_err(|e| crate::nostr::StorageError::from(e.to_string()))?;
        Ok(())
    }
    async fn delete_batch(&self, keys: Vec<String>) -> Result<(), crate::nostr::StorageError> {
        self.storage
            .delete_multiple(keys)
            .await
            .map_err(|e| crate::nostr::StorageError::from(e.to_string()))?;
        Ok(())
    }
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, serde_json::Value)>, crate::nostr::StorageError> {
        // `start` is inclusive; a trailing NUL is the first key after it.
        let start = start_after.map(|key| format!("{key}\0"));
        let mut options = ListOptions::new().prefix(prefix).limit(limit);
        if let Some(start) = start.as_deref() {
            options = options.start(start);
        }
        let map = self
            .storage
            .list_with_options(options)
            .await
            .map_err(|e| crate::nostr::StorageError::from(e.to_string()))?;

        let mut entries = Vec::new();
        let iterator = map.entries();
        while let Ok(step) = iterator.next() {
            if step.done() {
                break;
            }
            let pair: js_sys::Array = step.value().into();
            let Some(key) = pair.get(0).as_string() else {
                continue;
            };
            // Kept as `Null` rather than skipped: a short page would read as the
            // last one, and callers treat `Null` as unreadable and delete it.
            let value = serde_wasm_bindgen::from_value::<serde_json::Value>(pair.get(1))
                .unwrap_or_else(|_| {
                    log_warn!("list_page('{}'): unreadable '{}'", prefix, key);
                    serde_json::Value::Null
                });
            entries.push((key, value));
        }
        Ok(entries)
    }
}

const ID_COUNTER_KEY: &str = "id_counter";

struct IdCounterState {
    current_id: u32,
    id_limit: u32,
}

#[durable_object]
/// Durable Object that carries the relay: every WebSocket connection is
/// upgraded to this object, which routes client requests to the wallet
/// and replies back. A single instance, named `"GLOBAL"`, serves every client.
///
/// Holds the `NostrEngine` (relay logic, subscription registry, and
/// state persistence), the live `ConnectionRegistry`, and the connection
/// ID counter.
pub struct CloudflareTransport {
    config: CloudflareConfig,
    state: State,
    engine: Mutex<NostrEngine<CloudflareStorage>>,
    connections: RefCell<ConnectionRegistry>,
    id_counter: Mutex<IdCounterState>,
}

impl DurableObject for CloudflareTransport {
    fn new(state: State, env: Env) -> Self {
        let config = CloudflareConfig::from_env(&env);
        for name in &config.unparsed {
            log_warn!("{}: not a number, using its default", name);
        }
        if crate::auth::AccessPolicy::new(config.relay_secret.clone()).is_public() {
            log_warn!("public relay: AUTH_RELAY_SECRET is not set, anyone can connect");
        }
        if config.connection_sweep_seconds == 0 {
            log_warn!(
                "CONN_SWEEP_SECONDS=0: no alarm, so no idle, orphan or info cache sweep runs"
            );
        }
        if config.orphan_sweep_seconds == 0 {
            log_warn!(
                "CONN_ORPHAN_SWEEP_SECONDS=0: closed connections keep their info events pinned"
            );
        }
        let storage = CloudflareStorage {
            storage: state.storage(),
        };
        let engine = NostrEngine::new_with_storage(storage, config.limits, crate::util::now);
        // After a hibernation, the attachments hold what memory lost.
        for client in state.get_websockets().iter().filter_map(attachment_of) {
            if client.unsaved > 0 {
                engine.quota_budget().restore_unsaved(
                    client.ip_tag.as_deref(),
                    client.asn,
                    client.unsaved,
                );
            }
        }

        Self {
            config,
            state,
            engine: Mutex::new(engine),
            connections: RefCell::new(ConnectionRegistry::new()),
            id_counter: Mutex::new(IdCounterState {
                current_id: 0,
                id_limit: 0,
            }),
        }
    }

    async fn fetch(&self, req: Request) -> Result<Response> {
        let identity = identity::from_headers(&req);
        self.accept_new_connection(identity).await
    }

    /// Runs the idle sweep and keeps it scheduled. Alarms are one-shot, so
    /// every run arms the next one for as long as sockets exist.
    async fn alarm(&self) -> Result<Response> {
        log_debug!("→ alarm handler invoked");
        self.sweep_idle_connections().await;
        self.sweep_storage().await;
        self.rearm_sweep().await;
        Response::empty()
    }

    async fn websocket_message(
        &self,
        websocket: WebSocket,
        message: WebSocketIncomingMessage,
    ) -> Result<()> {
        log_debug!("→ websocket_message handler invoked");
        // A client may ignore the relay's close and keep sending.
        if !is_open(&websocket) {
            return Ok(());
        }
        if !self.admit_incoming_frame(&websocket) {
            return Ok(());
        }
        if let WebSocketIncomingMessage::String(text) = message {
            if text.len() > MAX_FRAME_BYTES {
                log_info!("message too large: {} bytes", text.len());
                let _ = websocket.send_with_str(
                    crate::nostr::RelayMessage::Notice("message too large".into()).to_json(),
                );
                return Ok(());
            }

            let mut engine = self.engine.lock().await;
            let Some(connection_id) = self.wake_up(&websocket) else {
                log_error!("connection not found for incoming message, sending reconnect notice");
                let _ = websocket.send_with_str(
                    crate::nostr::RelayMessage::Notice("connection lost: please reconnect".into())
                        .to_json(),
                );
                return Ok(());
            };

            let client = attachment_of(&websocket);
            engine.quota_budget().bill_to(
                client.as_ref().and_then(|client| client.ip_tag.as_deref()),
                client.as_ref().and_then(|client| client.asn),
            );
            let responses = engine.handle_frame(connection_id, &text).await;
            let frame = engine.end_frame();
            self.record_frame(&websocket, frame);
            self.process_responses(responses, &mut engine).await?;
            if frame.spent {
                // Refusing frame by frame would still spend a request on each.
                let _ = websocket.close(Some(1008), Some("daily quota share spent"));
            }

            Ok(())
        } else {
            let _engine = self.engine.lock().await;
            log_info!("binary message not supported");
            let _ = websocket.send_with_str(
                crate::nostr::RelayMessage::Notice("binary not supported".into()).to_json(),
            );
            Ok(())
        }
    }

    async fn websocket_close(
        &self,
        ws: WebSocket,
        code: usize,
        reason: String,
        was_clean: bool,
    ) -> Result<()> {
        log_debug!(
            "→ websocket_close handler invoked code={} reason={} clean={}",
            code,
            reason,
            was_clean
        );
        self.handle_disconnect(&ws).await;
        // The runtime does not answer the close of a hibernatable socket. The
        // client's code is not echoed: some, such as 1005, cannot be sent.
        if let Err(e) = ws.close(Some(1000), None::<&str>) {
            log_debug!("close reply failed: {}", e);
        }
        Ok(())
    }

    async fn websocket_error(&self, ws: WebSocket, error: Error) -> Result<()> {
        log_debug!("→ websocket_error handler invoked err={}", error);
        self.handle_disconnect(&ws).await;
        Ok(())
    }
}

impl CloudflareTransport {
    /// Charges one inbound frame against the connection's message budget.
    ///
    /// A `REQ` reads and writes every routing key it names and an `EVENT` pays
    /// a signature check, so without a budget one client could spend the time
    /// of the single Durable Object every connection shares.
    ///
    /// Returns `false` when the budget is spent and the socket has been asked
    /// to close, so the caller stops before parsing or storage work.
    fn admit_incoming_frame(&self, websocket: &WebSocket) -> bool {
        let Some(id) = self.connections.borrow().identify(websocket) else {
            return true;
        };
        let subscriptions = attachment_of(websocket).map_or(0, |client| client.subscriptions);
        let limit = message_limit(self.config.message_rate_limit_per_minute, subscriptions);
        let decision = self
            .connections
            .borrow_mut()
            .admit_message(id, crate::util::now(), limit);
        let crate::util::window::Admission::Limited { retry_after } = decision else {
            return true;
        };

        log_warn!(
            "conn={} exceeded {} messages in a window; closing it",
            id,
            limit
        );
        let _ = websocket.send_with_str(
            crate::nostr::RelayMessage::Notice(format!("rate limited, retry in {retry_after}s"))
                .to_json(),
        );
        let _ = websocket.close(Some(1008), Some("message rate limit"));
        false
    }

    /// `None` when the block of ids cannot be read or saved: guessing would
    /// hand out an id a hibernated socket still holds.
    async fn allocate_id(&self) -> Option<u32> {
        let mut counter = self.id_counter.lock().await;
        if counter.current_id < counter.id_limit {
            counter.current_id += 1;
            return Some(counter.current_id);
        }

        let storage = self.state.storage();
        let stored = match storage.get::<u32>(ID_COUNTER_KEY).await {
            Ok(stored) => stored,
            Err(e) => {
                log_error!("id_counter read failed: {}", e);
                return None;
            }
        };
        let Some(block) = reserve_id_block(stored, crate::util::now()) else {
            log_error!("id_counter exhausted: stored={:?}", stored);
            return None;
        };
        if let Err(e) = storage.put(ID_COUNTER_KEY, block.limit).await {
            log_error!("id_counter save failed: {}", e);
            return None;
        }
        counter.current_id = block.first;
        counter.id_limit = block.limit;
        Some(block.first)
    }

    /// Records activity on a socket that may have been hibernating; returns its
    /// connection id.
    fn wake_up(&self, ws: &WebSocket) -> Option<u32> {
        let Some(id) = self.connections.borrow().identify(ws) else {
            log_warn!("wake_up: identify failed for ws");
            return None;
        };

        self.connections
            .borrow_mut()
            .touch(ws, id, crate::util::now(), ATTACHMENT_REFRESH_SECONDS);
        self.connections.borrow_mut().insert_active(id, ws.clone());
        log_debug!("↻ wake conn={}", id);
        Some(id)
    }

    async fn accept_new_connection(&self, identity: ClientIdentity) -> Result<Response> {
        let limits = AdmissionLimits {
            total: self.config.max_connections,
            per_ip: self.config.max_connections_per_ip,
            per_asn: self.config.max_connections_per_asn,
        };
        let now = crate::util::now();
        let sockets = self.state.get_websockets();
        // The address and network caps count closing sockets too, so a client
        // cannot pile them up; only an open one holds a slot of the total.
        let existing: Vec<Attachment> = sockets.iter().filter_map(attachment_of).collect();
        let open = sockets.iter().filter(|ws| is_open(ws)).count();
        let candidate = Attachment {
            id: 0,
            ip_tag: identity.ip_tag,
            asn: identity.asn,
            last_seen: now,
            unsaved: 0,
            subscriptions: 0,
        };

        let admission = admit(&existing, open, &candidate, &limits);
        if admission == Admission::AsnAtCapacity {
            log_warn!(
                "✗ connection rejected: network limit {} reached",
                limits.per_asn
            );
            return Response::error("Too Many Requests", 429);
        }

        if let Some(refusal) = self.quota_refusal(&candidate).await {
            return refusal;
        }

        // Before taking an id, so a refused client costs no storage write.
        if admission == Admission::IpAtCapacity
            && !self
                .reclaim_idle_slot(
                    now,
                    ADDRESS_EVICT_MIN_IDLE_SECONDS,
                    candidate.ip_tag.as_deref(),
                )
                .await
        {
            log_warn!(
                "✗ connection rejected: address limit {} reached",
                limits.per_ip
            );
            return Response::error("Too Many Requests", 429);
        }

        // Before reclaiming another client's slot, so a failed reservation
        // evicts no one.
        let Some(connection_id) = self.allocate_id().await else {
            return Response::error("Service Unavailable", 503);
        };

        let min_idle = u64::try_from(self.config.evict_min_idle_seconds).unwrap_or(u64::MAX);
        if admission == Admission::Full && !self.reclaim_idle_slot(now, min_idle, None).await {
            log_warn!(
                "✗ connection rejected: max={} connections reached",
                limits.total
            );
            return Response::error("Too Many Requests", 429);
        }

        let WebSocketPair { client, server } = WebSocketPair::new()?;
        let attachment = Attachment {
            id: connection_id,
            ..candidate
        };

        {
            let mut connections = self.connections.borrow_mut();
            // Re-read the live count: an await above may have admitted
            // another connection.
            if self.open_sockets().len() >= limits.total {
                log_warn!(
                    "✗ connection rejected: max={} connections reached",
                    limits.total
                );
                return Response::error("Too Many Requests", 429);
            }
            connections.accept_and_register(&self.state, &attachment, &server);
        }

        log_info!(
            "+ conn={} accepted count={}/{}",
            connection_id,
            self.open_sockets().len(),
            limits.total
        );

        self.arm_sweep().await;

        Response::from_websocket(client)
    }

    /// Sockets that are still open, without those closing (see [`is_open`]).
    fn open_sockets(&self) -> Vec<WebSocket> {
        let mut sockets = self.state.get_websockets();
        sockets.retain(is_open);
        sockets
    }

    /// Closes the longest-idle connection that holds no subscription to make
    /// room for a new one; returns whether a slot was freed. With an `ip_tag`,
    /// only connections of that address are considered.
    ///
    /// A connection with subscriptions is never evicted: that is exactly the
    /// client the relay exists for. Candidates are considered oldest first
    /// and only past `min_idle` seconds, so a client that just connected still
    /// has time to subscribe.
    ///
    /// Every candidate may be checked: a subscribed one is read from storage
    /// only the first time after a wake, then answered from memory.
    async fn reclaim_idle_slot(&self, now: u64, min_idle: u64, ip_tag: Option<&str>) -> bool {
        let candidates = self.idle_candidates(now, min_idle, ip_tag);
        for (seen, id) in candidates {
            let mut engine = self.engine.lock().await;
            if engine.has_subscriptions(id).await {
                continue;
            }

            // Another newcomer may have taken this slot while the lock was held.
            let Some(ws) = self.open_socket(id) else {
                continue;
            };
            self.end_connection(&mut engine, id).await;
            drop(engine);

            let _ = ws.close(Some(1000), Some("connection slot reclaimed"));
            log_info!(
                "- conn={} evicted: idle {}s with no subscriptions",
                id,
                now.saturating_sub(seen)
            );
            return true;
        }

        false
    }

    /// Closes every connection that has been idle longer than
    /// `CONN_IDLE_TIMEOUT_SECONDS` and holds no subscription, then cleans up its
    /// state. A disabled timeout (`0`) skips the work entirely.
    async fn sweep_idle_connections(&self) {
        let idle_timeout = u64::try_from(self.config.idle_timeout_seconds).unwrap_or(u64::MAX);
        if idle_timeout == 0 {
            return;
        }

        let now = crate::util::now();
        let mut closed = 0usize;

        for (seen, id) in self.idle_candidates(now, idle_timeout, None) {
            let Some(ws) = self.open_socket(id) else {
                continue;
            };
            let mut engine = self.engine.lock().await;
            if engine.has_subscriptions(id).await {
                continue;
            }

            self.end_connection(&mut engine, id).await;
            drop(engine);

            log_info!(
                "- conn={} idle {}s with no subscriptions: closing",
                id,
                now.saturating_sub(seen)
            );
            if let Err(e) = ws.close(Some(1000), Some("idle timeout")) {
                log_warn!("close failed for conn={}: {}", id, e);
            }
            closed += 1;
        }

        if closed > 0 {
            log_info!("idle sweep closed {} connection(s)", closed);
        }
    }

    /// Runs the orphan sweep and the info cache trim
    /// (see `NostrEngine::run_maintenance`).
    async fn sweep_storage(&self) {
        // Holding the engine lock keeps a new connection from saving state
        // between reading the live sockets and comparing them with storage.
        let mut engine = self.engine.lock().await;
        let live: HashSet<u32> = self
            .state
            .get_websockets()
            .iter()
            .filter_map(attachment_of)
            .map(|attachment| attachment.id)
            .collect();
        let removed = engine
            .run_maintenance(
                &live,
                self.config.orphan_sweep_seconds,
                self.config.info_sweep_seconds,
            )
            .await;
        if removed > 0 {
            log_info!(
                "orphan sweep: removed state of {} connection(s) with no socket",
                removed
            );
        }
    }

    /// Open connections idle for at least `min_idle` seconds, longest idle
    /// first (see [`ConnectionRegistry::idle_candidates`]).
    fn idle_candidates(&self, now: u64, min_idle: u64, ip_tag: Option<&str>) -> Vec<(u64, u32)> {
        let attachments: Vec<Attachment> = self
            .open_sockets()
            .iter()
            .filter_map(attachment_of)
            .collect();
        self.connections
            .borrow()
            .idle_candidates(&attachments, now, min_idle, ip_tag)
    }

    /// The open socket of connection `id`, if it still has one.
    fn open_socket(&self, id: u32) -> Option<WebSocket> {
        self.open_sockets()
            .into_iter()
            .find(|ws| attachment_of(ws).is_some_and(|attachment| attachment.id == id))
    }

    /// Removes the connection's stored state and forgets its socket.
    async fn end_connection(&self, engine: &mut NostrEngine<CloudflareStorage>, id: u32) {
        engine.on_terminate(id).await;
        self.connections.borrow_mut().remove(id);
    }

    /// Arms the alarm if it is enabled and not already scheduled.
    async fn arm_sweep(&self) {
        let Some(interval_ms) = self.sweep_interval_ms() else {
            return;
        };
        let storage = self.state.storage();
        match storage.get_alarm().await {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(e) => {
                log_warn!("get_alarm failed, re-arming anyway: {}", e);
            }
        }
        if let Err(e) = storage.set_alarm(ScheduledTime::from(interval_ms)).await {
            log_warn!("set_alarm failed: {}", e);
        }
    }

    /// Arms the next sweep, unless there is nothing left to sweep — the next
    /// accepted connection arms the loop again.
    async fn rearm_sweep(&self) {
        let Some(interval_ms) = self.sweep_interval_ms() else {
            return;
        };
        if self.state.get_websockets().is_empty() {
            return;
        }
        if let Err(e) = self
            .state
            .storage()
            .set_alarm(ScheduledTime::from(interval_ms))
            .await
        {
            log_warn!("set_alarm failed: {}", e);
        }
    }

    /// Delay between alarms, or `None` when `CONN_SWEEP_SECONDS=0` switches
    /// the alarm off. An idle timeout of 0 skips only the idle sweep.
    fn sweep_interval_ms(&self) -> Option<i64> {
        if self.config.connection_sweep_seconds == 0 {
            return None;
        }
        let seconds = i64::try_from(self.config.connection_sweep_seconds).unwrap_or(i64::MAX);
        Some(seconds.saturating_mul(1000))
    }

    async fn handle_disconnect(&self, ws: &WebSocket) {
        let mut engine = self.engine.lock().await;
        let Some(id) = self.connections.borrow().identify(ws) else {
            log_warn!("disconnect: identify failed for ws");
            return;
        };
        log_info!("- conn={} disconnected", id);
        // No attachment will hold these units once the socket is gone.
        if let Some(client) = attachment_of(ws).filter(|client| client.unsaved > 0) {
            let budget = engine.quota_budget();
            budget.bill_to(client.ip_tag.as_deref(), client.asn);
            budget.save_for_close().await;
            let frame = FrameOutcome {
                budget: budget.end_frame(),
                ..FrameOutcome::default()
            };
            self.record_frame(ws, frame);
        }
        self.end_connection(&mut engine, id).await;
    }

    /// A client whose quota share is spent gets 429 instead of a socket, so
    /// it pays one request per attempt rather than one per frame.
    async fn quota_refusal(&self, client: &Attachment) -> Option<Result<Response>> {
        let engine = self.engine.lock().await;
        let budget = engine.quota_budget();
        budget.bill_to(client.ip_tag.as_deref(), client.asn);
        let checked = budget.check().await;
        budget.bill_to(None, None);
        match checked {
            Ok(()) => None,
            Err(RelayError::RateLimited(_)) => Some(Response::error("Too Many Requests", 429)),
            Err(_) => Some(Response::error("Service Unavailable", 503)),
        }
    }

    /// Keeps in the socket's attachment the units a frame left unsaved and
    /// the subscriptions it left. After a save, every attachment's units are
    /// counted and go back to 0.
    fn record_frame(&self, ws: &WebSocket, frame: FrameOutcome) {
        let Some(own) = attachment_of(ws) else {
            return;
        };
        let end = frame.budget;
        if end.saved {
            for other in self.state.get_websockets() {
                let Some(mut attachment) = attachment_of(&other) else {
                    continue;
                };
                if attachment.unsaved > 0 && attachment.id != own.id {
                    attachment.unsaved = 0;
                    serialize(&other, &attachment);
                }
            }
        }
        let kept = if end.saved { 0 } else { own.unsaved };
        let updated = Attachment {
            unsaved: kept.saturating_add(end.unsaved),
            subscriptions: frame.subscriptions.unwrap_or(own.subscriptions),
            ..own.clone()
        };
        if updated != own {
            serialize(ws, &updated);
        }
    }

    async fn process_responses(
        &self,
        responses: Vec<EngineResponse>,
        engine: &mut NostrEngine<CloudflareStorage>,
    ) -> Result<()> {
        let mut gone = HashSet::new();
        for EngineResponse {
            recipient_id: id,
            message,
        } in responses
        {
            if gone.contains(&id) {
                continue;
            }
            let ws = self.connections.borrow().find_ws_by_id(&self.state, id);
            let Some(ws) = ws else {
                // Hibernated sockets are still listed, so a missing one was
                // dropped without a close event (a deploy or an eviction).
                log_info!("- conn={} has no socket: removing its state", id);
                self.end_connection(engine, id).await;
                gone.insert(id);
                continue;
            };

            log_info!("→ conn={} SEND {}", id, message.log_summary());
            let mut connections = self.connections.borrow_mut();
            connections.touch(&ws, id, crate::util::now(), ATTACHMENT_REFRESH_SECONDS);
            let _ = ws.send_with_str(message.to_json());
            connections.insert_active(id, ws);
        }
        Ok(())
    }
}

fn serialize(ws: &WebSocket, attachment: &Attachment) {
    if let Err(e) = ws.serialize_attachment(attachment) {
        log_warn!(
            "serialize_attachment failed for conn={}: {}",
            attachment.id,
            e
        );
    }
}

pub async fn connect(req: Request, env: &Env) -> Result<Response> {
    let config = CloudflareConfig::from_env(env);
    // Admission limits are enforced inside the Durable Object, which cannot
    // read the edge's view of the client, so stamp it on the forwarded
    // request here — replacing anything the client sent under those names.
    // Headers of a request that arrived from the network are immutable, so the
    // request is re-created before it is touched.
    let mut req = req.clone_mut()?;
    identity::stamp(&mut req)?;
    crate::cloudflare::get_durable_stub(env, config.wallet_region.as_deref())?
        .fetch_with_request(req)
        .await
}

pub fn create_response(info: &serde_json::Value, content_type: &str) -> Result<Response> {
    let mut response = create_cors_response(Response::from_json(info)?)?;
    response.headers_mut().set("Content-Type", content_type)?;
    Ok(response)
}
