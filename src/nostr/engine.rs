use super::limits::MAX_SUB_ID_LENGTH;
use super::nip_01::event_id_of;
use super::quota_budget::{FrameEnd, QuotaBudget};
use super::read_meter::ReadMeter;
use super::wallet_info_cache::CacheOutcome;
use super::wallet_registry::{Storage, WalletRegistry};
use super::{ClientMessage, Event, Filter, Limits, RelayError, RelayMessage, Tag};
use crate::util::{short, LOG_TEXT_BYTES};
use crate::{log_debug, log_error, log_info};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

/// A message the transport must deliver after the engine handles a frame. The
/// recipient's socket may be hibernating or gone; finding that out is the
/// transport's job.
#[derive(Debug, PartialEq, Eq)]
pub struct EngineResponse {
    pub recipient_id: u32,
    pub message: RelayMessage,
}

impl EngineResponse {
    /// Convenience constructor for a delivery action.
    pub fn send(recipient_id: u32, message: RelayMessage) -> Self {
        Self {
            recipient_id,
            message,
        }
    }
}

/// Relay state machine: validates decoded NIP-01 messages, routes events to
/// matching subscriptions through the [`WalletRegistry`], and maintains the
/// wallet-service info cache. Transport-agnostic — the Durable Object
/// transport decodes WebSocket frames and feeds them in.
pub struct NostrEngine<S: Storage> {
    registry: WalletRegistry<ReadMeter<S>>,
    /// Rows read through the registry's storage, charged per frame.
    rows_read: Rc<Cell<u64>>,
    limits: Limits,
    clock: fn() -> u64,
    /// Connections that had a `REQ` refused, in memory only. See
    /// [`Self::would_miss_response`].
    refused_req: HashSet<u32>,
    /// What the frame being handled leaves for the transport.
    frame: FrameOutcome,
}

/// What a frame leaves for the transport to act on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FrameOutcome {
    /// Units to keep in the socket's attachment.
    pub budget: FrameEnd,
    /// The client's quota share is spent: its socket is to be closed.
    pub spent: bool,
    /// The connection's subscriptions, after a `REQ` or `CLOSE` changed them.
    pub subscriptions: Option<u32>,
}

impl<S: Storage> NostrEngine<S> {
    /// Builds an engine over the given storage; `clock` supplies the current
    /// Unix time (injectable so tests can pin it).
    pub fn new_with_storage(storage: S, limits: Limits, clock: fn() -> u64) -> Self {
        let rows_read = Rc::new(Cell::new(0));
        let storage = ReadMeter::new(storage, Rc::clone(&rows_read));
        Self {
            registry: WalletRegistry::new(storage, limits, clock),
            rows_read,
            limits,
            clock,
            refused_req: HashSet::new(),
            frame: FrameOutcome::default(),
        }
    }

    /// What the last frame left for the transport.
    pub fn end_frame(&mut self) -> FrameOutcome {
        FrameOutcome {
            budget: self.registry.budget.end_frame(),
            ..std::mem::take(&mut self.frame)
        }
    }

    /// The daily quota budget, which has to know whose frame comes next.
    pub fn quota_budget(&self) -> &QuotaBudget<ReadMeter<S>> {
        &self.registry.budget
    }

    /// Handles one NIP-01 text frame from `conn_id`: an `EVENT` is checked and
    /// answered with `OK` before anything it causes, a `REQ` subscribes, a
    /// `CLOSE` unsubscribes. A `REQ` whose filters do not parse, or use a field
    /// the relay does not apply, gets `CLOSED`. Any other frame that does not
    /// parse gets `OK false` when its event id can be read, and a `NOTICE`
    /// otherwise.
    ///
    /// A client whose quota share is spent has every frame but `CLOSE`
    /// refused, and the rows a frame reads are charged to it once it is done.
    pub async fn handle_frame(&mut self, conn_id: u32, text: &str) -> Vec<EngineResponse> {
        self.rows_read.set(0);
        self.frame = FrameOutcome::default();
        let message = ClientMessage::from_json(text);
        let changes_subscriptions = matches!(
            message,
            Ok(ClientMessage::Req(..) | ClientMessage::Close(_))
        );
        let refusal = self.budget_refusal(conn_id, &message, text).await;
        let refused = refusal.is_some();
        let responses = match refusal {
            Some(refusal) => vec![refusal],
            None => self.dispatch(conn_id, message, text).await,
        };
        if changes_subscriptions && !refused {
            let count = self.registry.subscription_count(conn_id);
            self.frame.subscriptions = Some(u32::try_from(count).unwrap_or(u32::MAX));
        }
        self.registry
            .budget
            .charge_frame(self.rows_read.take())
            .await;
        responses
    }

    /// The answer to a frame from a client over its share, if it is. `CLOSE`
    /// always runs: refusing it would keep the subscription stored.
    async fn budget_refusal(
        &mut self,
        conn_id: u32,
        message: &Result<ClientMessage, String>,
        text: &str,
    ) -> Option<EngineResponse> {
        if matches!(message, Ok(ClientMessage::Close(_))) {
            return None;
        }
        let error = self.registry.budget.check().await.err()?;
        self.frame.spent = matches!(error, RelayError::RateLimited(_));
        let reason = error.to_string();
        log_info!("✗ conn={} frame refused: {}", conn_id, reason);
        let refusal = match message {
            Ok(ClientMessage::Req(sub_id, _) | ClientMessage::BadReq(sub_id, _)) => {
                self.refused_req.insert(conn_id);
                RelayMessage::Closed(sub_id.clone(), reason)
            }
            // An `EVENT`, or a frame that does not parse but names an event.
            _ => match event_id_of(text) {
                Some(id) => RelayMessage::Ok(id, false, reason),
                None => RelayMessage::Notice(reason),
            },
        };
        Some(EngineResponse::send(conn_id, refusal))
    }

    async fn dispatch(
        &mut self,
        conn_id: u32,
        message: Result<ClientMessage, String>,
        text: &str,
    ) -> Vec<EngineResponse> {
        match message {
            Ok(ClientMessage::Event(event)) => self.handle_event(conn_id, event).await,
            Ok(ClientMessage::Req(sub_id, filters)) => {
                log_info!(
                    "← conn={} RECV REQ sub={} filters={}",
                    conn_id,
                    short(&sub_id, 16),
                    filters.len()
                );
                let responses = self.handle_req(conn_id, sub_id, filters).await;
                if let [EngineResponse {
                    message: RelayMessage::Closed(..),
                    ..
                }] = responses[..]
                {
                    self.refused_req.insert(conn_id);
                }
                responses
            }
            Ok(ClientMessage::BadReq(sub_id, reason)) => {
                log_info!("✗ REQ refused: {}", short(&reason, LOG_TEXT_BYTES));
                self.refused_req.insert(conn_id);
                let message = RelayMessage::Closed(sub_id, reason);
                vec![EngineResponse::send(conn_id, message)]
            }
            Ok(ClientMessage::Close(sub_id)) => {
                log_info!("← conn={} RECV CLOSE sub={}", conn_id, short(&sub_id, 16));
                self.process_close(conn_id, sub_id).await
            }
            Err(e) => {
                log_info!("✗ parse failed: {}", short(&e, LOG_TEXT_BYTES));
                let message = match event_id_of(text) {
                    Some(id) => RelayMessage::Ok(id, false, format!("invalid: parse failed: {e}")),
                    None => RelayMessage::Notice(format!("parse failed: {e}")),
                };
                vec![EngineResponse::send(conn_id, message)]
            }
        }
    }

    async fn handle_event(&mut self, conn_id: u32, event: Event) -> Vec<EngineResponse> {
        log_info!(
            "← conn={} RECV EVENT kind={} pk={} id={}",
            conn_id,
            event.kind,
            short(&event.pubkey, 8),
            short(&event.id, 8)
        );
        match self.validate_event(&event) {
            Ok(()) => {
                let event_id = event.id.clone();
                if self.would_miss_response(conn_id, &event).await {
                    log_info!("✗ NWC request refused id={}", short(&event_id, 8));
                    let reason = "error: request not sent to the wallet, \
                                  no subscription would receive its response"
                        .to_string();
                    let error = RelayMessage::Ok(event_id, false, reason);
                    return vec![EngineResponse::send(conn_id, error)];
                }
                let routed = match self.route_verified_event(event).await {
                    Ok(routed) => routed,
                    Err(e) => {
                        let error = RelayMessage::Ok(event_id, false, e.to_string());
                        return vec![EngineResponse::send(conn_id, error)];
                    }
                };
                log_debug!("✓ EVENT accepted id={}", short(&event_id, 8));
                let ok = RelayMessage::Ok(event_id, true, String::new());
                let mut responses = vec![EngineResponse::send(conn_id, ok)];
                responses.extend(routed);
                responses
            }
            Err((event_id, error)) => {
                log_info!("✗ EVENT rejected id={}: {}", short(&event_id, 8), error);
                vec![EngineResponse::send(
                    conn_id,
                    RelayMessage::Ok(event_id, false, error),
                )]
            }
        }
    }

    /// Whether `event` is an NWC request whose response cannot reach the
    /// client, because a `REQ` of the connection was refused and no other one
    /// covers it. Alby's js-sdk ignores the `CLOSED` and sends the request
    /// anyway: the wallet would pay, and the app would report a timeout and
    /// invite a second payment.
    async fn would_miss_response(&mut self, conn_id: u32, event: &Event) -> bool {
        if event.kind != 23194 || !self.refused_req.contains(&conn_id) {
            return false;
        }
        let Some(wallet) = event.tags.iter().find_map(Tag::pubkey) else {
            return false;
        };
        let response = Event {
            id: String::new(),
            pubkey: wallet.to_string(),
            created_at: (self.clock)().max(event.created_at),
            kind: 23195,
            tags: vec![
                Tag::P(event.pubkey.clone(), vec![]),
                Tag::E(event.id.clone(), vec![]),
            ],
            content: String::new(),
            sig: String::new(),
        };
        !self.registry.receives(conn_id, &response).await
    }

    /// Validate an event without routing it. Returns `Ok(event_id)` if
    /// accepted, or `Err((event_id, error_message))` if rejected.
    pub fn validate_event(&self, event: &Event) -> Result<(), (String, String)> {
        event
            .verify((self.clock)(), &self.limits)
            .map_err(|e| (event.id.clone(), e.to_string()))
    }

    /// Routes a pre-verified event. Does NOT send `OK`: the caller answers with
    /// it, or with the error when an info event could not be saved or deleted.
    pub async fn route_verified_event(
        &mut self,
        event: Event,
    ) -> Result<Vec<EngineResponse>, RelayError> {
        if event.kind == 13194 {
            match self.registry.info.cache(event.clone()).await {
                CacheOutcome::Current => {
                    log_info!("info cached: pk={}", short(&event.pubkey, 8));
                }
                CacheOutcome::Superseded => return Ok(Vec::new()),
                CacheOutcome::Refused(e) => return Err(e),
                CacheOutcome::Failed => {
                    let reason = "could not save info event".to_string();
                    return Err(RelayError::Generic(reason));
                }
            }
        } else if event.kind == 5 {
            if let Err(e) = self.registry.info.apply_deletion(&event).await {
                log_error!("info not deleted: pk={}: {}", short(&event.pubkey, 8), e);
                let reason = "could not delete info event".to_string();
                return Err(RelayError::Generic(reason));
            }
        }
        Ok(self.route_event(event).await)
    }

    /// Handles a `REQ`: rejects oversized subscriptions and overly broad
    /// filters with `CLOSED`, then subscribes and replays matching cached
    /// wallet info events followed by `EOSE`.
    pub async fn handle_req(
        &mut self,
        id: u32,
        sub_id: String,
        filters: Vec<Filter>,
    ) -> Vec<EngineResponse> {
        if let Some(reason) = self.req_refusal(&sub_id, &filters) {
            return vec![EngineResponse::send(
                id,
                RelayMessage::Closed(sub_id, reason),
            )];
        }
        self.process_req(id, sub_id, filters).await
    }

    /// Why a `REQ` is refused before anything is stored, if it is.
    fn req_refusal(&self, sub_id: &str, filters: &[Filter]) -> Option<String> {
        let limits = &self.limits;
        if sub_id.len() > MAX_SUB_ID_LENGTH {
            return Some(format!(
                "invalid: subscription id too long (max {MAX_SUB_ID_LENGTH} bytes)"
            ));
        }
        if filters.len() > limits.max_filters_per_req {
            return Some(format!(
                "invalid: too many filters (max {})",
                limits.max_filters_per_req
            ));
        }
        if filters.iter().any(|f| f.exceeds_item_limit(limits)) {
            return Some(format!(
                "invalid: filter too large (max {} values per field)",
                limits.max_filter_items
            ));
        }
        if !filters.iter().all(Filter::has_hex_values) {
            return Some(
                "invalid: filter values of ids, authors, #p and #e take 64 lowercase hex characters"
                    .to_string(),
            );
        }
        if !filters.iter().all(Filter::is_valid) {
            return Some("invalid: filter too broad".to_string());
        }
        None
    }

    /// Route event to subscribers without sending OK (caller already sent it).
    async fn route_event(&mut self, event: Event) -> Vec<EngineResponse> {
        let matches = self.registry.match_event(&event).await;
        log_debug!(
            "event kind={} pk={} → {} subscribers",
            event.kind,
            short(&event.pubkey, 8),
            matches.len()
        );
        let event = Rc::new(event);
        matches
            .into_iter()
            .map(|(id, sub_id)| {
                EngineResponse::send(id, RelayMessage::Event(sub_id, Rc::clone(&event)))
            })
            .collect()
    }

    async fn process_req(
        &mut self,
        id: u32,
        sub_id: String,
        filters: Vec<Filter>,
    ) -> Vec<EngineResponse> {
        let mut responses = Vec::new();
        if let Err(e) = self
            .registry
            .subscribe(id, sub_id.clone(), filters.clone())
            .await
        {
            log_info!(
                "sub rejected: conn={} sub={}: {}",
                id,
                short(&sub_id, 16),
                e
            );
            return vec![EngineResponse::send(
                id,
                RelayMessage::Closed(sub_id, e.to_string()),
            )];
        }

        // One read per wallet, however many filters name it, and none for a
        // filter whose kinds rule out info events. Each author has one cached
        // event, so distinct keys never replay the same event.
        let mut seen = HashSet::new();
        let pubkeys: Vec<String> = filters
            .iter()
            .filter(|filter| {
                filter
                    .kinds
                    .as_ref()
                    .is_none_or(|kinds| kinds.contains(&13194))
            })
            .flat_map(Filter::pubkeys)
            .filter(|pk| seen.insert(pk.clone()))
            .collect();
        let mut cached = Vec::new();
        for pk in pubkeys {
            if let Some(info_event) = self.registry.info.get(&pk).await {
                log_debug!("info hit: pk={} sub={}", short(&pk, 8), short(&sub_id, 16));
                cached.push(info_event);
            } else {
                log_debug!("info miss: pk={} sub={}", short(&pk, 8), short(&sub_id, 16));
            }
        }

        // NIP-01: newest first, and a `limit` counts only its own filter's
        // events. An event several filters pick is sent once.
        cached.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        let mut picked = HashSet::new();
        for filter in &filters {
            let limit = filter
                .limit
                .map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
            let matching = cached.iter().filter(|event| filter.matches(event));
            picked.extend(matching.take(limit).map(|event| event.id.clone()));
        }
        cached.retain(|event| picked.contains(&event.id));
        responses.extend(cached.into_iter().map(|event| {
            EngineResponse::send(id, RelayMessage::Event(sub_id.clone(), Rc::new(event)))
        }));

        responses.push(EngineResponse::send(id, RelayMessage::Eose(sub_id)));
        responses
    }

    /// Ends a subscription and persists the change; returns no responses.
    pub async fn process_close(&mut self, id: u32, sub_id: String) -> Vec<EngineResponse> {
        log_debug!("close conn={} sub={}", id, short(&sub_id, 16));
        self.registry.unsubscribe(id, sub_id).await;
        Vec::new()
    }

    /// Final teardown: removes live index entries and persisted state.
    pub async fn on_terminate(&mut self, id: u32) {
        log_debug!("terminate conn={}", id);
        self.refused_req.remove(&id);
        self.registry.on_terminate(id).await;
    }

    /// Runs the storage sweeps that are due and returns how many orphaned
    /// connections were removed. `live` holds the ids of the sockets that
    /// still exist.
    ///
    /// An `orphan_interval` of 0 disables the orphan sweep; an `info_interval`
    /// of 0 trims the info cache on every call.
    pub async fn run_maintenance(
        &mut self,
        live: &HashSet<u32>,
        orphan_interval: u64,
        info_interval: u64,
    ) -> usize {
        // Orphans first: a dead connection's stored subscriptions still pin
        // info events until its `conn:` state is gone.
        let orphans = self
            .registry
            .prune_orphaned_connections(live, orphan_interval)
            .await;
        self.registry.info.sweep(info_interval).await;
        orphans
    }

    /// Whether the connection holds at least one subscription right now,
    /// loading its persisted state first.
    pub async fn has_subscriptions(&mut self, conn_id: u32) -> bool {
        self.registry.has_subscriptions(conn_id).await
    }
}

#[cfg(test)]
#[path = "engine_test.rs"]
mod engine_test;
