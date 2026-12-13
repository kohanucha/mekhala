use crate::log_debug;
use crate::log_error;
use crate::log_info;
use crate::log_warn;
use crate::nostr::limits::{MAX_CONN_STATE_BYTES, MAX_INFO_EVENT_BYTES};
use crate::nostr::{Event, Filter, Limits, StorageError};
use crate::util::short;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Key families written by earlier versions and by nothing current:
///
/// - `info-p:` — aliases from the version that replayed a cached info event to
///   `#p`-only subscriptions (up to ten per cached event).
/// - `rate:` — per-source counters of the Lightning Address callback limiter,
///   which moved out of the relay.
const RETIRED_KEY_PREFIXES: [&str; 2] = ["info-p:", "rate:"];

/// How many retired keys one sweep removes, across every family.
///
/// A deployed relay can hold thousands of them. Bounding one pass keeps the
/// Durable Object alarm short; the next alarm continues where this one stopped.
const RETIRED_KEY_SWEEP_LIMIT: usize = 128;

/// Most entries one storage call may carry: Durable Object `put`, `get` and
/// `delete` take at most 128 keys at a time.
pub const MAX_STORAGE_BATCH: usize = 128;

/// Most orphaned connections one sweep removes; the next alarm continues.
pub(crate) const ORPHAN_SWEEP_LIMIT: usize = 128;

/// When the orphan sweep last finished a full pass, in Unix seconds.
const ORPHAN_SWEEP_KEY: &str = "orphan_sweep_at";

/// When the alarm last ran the info cache sweep, in Unix seconds.
const INFO_SWEEP_KEY: &str = "info_sweep_at";

/// How many `info:` entries one listing reads. Trimming keeps only a summary
/// of each, so memory stays at one page however large the cache is.
const INFO_LIST_PAGE_SIZE: usize = 128;

/// How many `conn:` states one pin listing reads. A state may hold up to
/// [`MAX_CONN_STATE_BYTES`], so a page stays near 2 MiB at most.
const CONN_LIST_PAGE_SIZE: usize = 32;

/// Persistence boundary of the registry: a key/value store backed by Durable
/// Object storage in production (see `cloudflare`) and `MockStorage` in
/// tests. Keys follow the `conn:<id>`, `pk:<pubkey>`, `eid:<event id>`,
/// `etag:<event id>`, `info:<pubkey>` and `infoid:<event id>` conventions.
#[async_trait(?Send)]
pub trait Storage {
    /// Reads the JSON value stored under `key`; `Ok(None)` when there is
    /// none. `Err` when the read failed: callers must not read that as "absent".
    async fn get(&self, key: &str) -> Result<Option<Value>, StorageError>;
    /// Reads up to [`MAX_STORAGE_BATCH`] keys in one call; a key with no value
    /// is absent from the map. `Err` when the read failed, never a partial map.
    async fn get_batch(&self, keys: Vec<String>) -> Result<HashMap<String, Value>, StorageError>;
    /// Writes (or overwrites) all entries in one batch; `Err` carries the
    /// backend failure as a [`StorageError`].
    async fn put_batch(&self, entries: HashMap<String, Value>) -> Result<(), StorageError>;
    /// Removes up to [`MAX_STORAGE_BATCH`] keys in one call; deletions are
    /// best-effort (no error path).
    async fn delete_batch(&self, keys: Vec<String>);
    /// Up to `limit` entries whose key starts with `prefix`, in key order,
    /// beginning after `start_after` when given.
    ///
    /// Used to bound the info cache, which cannot be sized without an
    /// enumeration (the number of cached wallets is not tracked anywhere that
    /// survives hibernation), and to sweep retired key families. Callers page
    /// through so that memory does not grow with the number of entries.
    ///
    /// `Err` when the listing failed: callers must not read that as "no keys".
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Value)>, StorageError>;
}

/// What trimming needs from a cached info event, without its content.
struct InfoSummary {
    pubkey: String,
    id: String,
    created_at: u64,
}

impl From<&Event> for InfoSummary {
    fn from(event: &Event) -> Self {
        Self {
            pubkey: event.pubkey.clone(),
            id: event.id.clone(),
            created_at: event.created_at,
        }
    }
}

/// The info cache as one trimming pass sees it.
#[derive(Default)]
struct CachedInfo {
    events: Vec<InfoSummary>,
    oversized: Vec<InfoSummary>,
    malformed: Vec<String>,
}

/// Snapshot of one connection's state, produced by the internal index and
/// persisted under the `conn:<id>` key.
///
/// The cached wallet info event is deliberately *not* part of this snapshot:
/// `info:<pubkey>` is the single source of truth, so a hibernated connection
/// waking up can never resurrect an info event that the wallet has since
/// replaced or deleted.
pub struct SavedState {
    /// JSON to persist for this connection.
    pub json: Value,
}

type SubKey = (String, Vec<Filter>);
/// Names one distinct subscription in the routing indexes, so they hold a
/// number per key instead of a copy of every filter of the `REQ`.
type SubHandle = u64;
type PkEntry = (HashSet<SubHandle>, Option<Event>);

/// A subscription and the connections that hold it.
struct Subscription {
    key: SubKey,
    conns: Vec<u32>,
}

/// A purely synchronous index for subscriptions and info events.
struct WalletIndex {
    subscriptions: HashMap<SubHandle, Subscription>,
    handles: HashMap<SubKey, SubHandle>,
    next_handle: SubHandle,
    pk_index: HashMap<String, PkEntry>,
    id_index: HashMap<String, HashSet<SubHandle>>,
    e_index: HashMap<String, HashSet<SubHandle>>,
    info_id_index: HashMap<String, String>,
    reverse_index: HashMap<u32, HashMap<String, Vec<Filter>>>,
}

/// Persisted routing keys (`pk:`, `eid:`, `etag:`) a connection's
/// subscriptions reference. `sync()` adds the connection to these keys, so
/// removing subscriptions has to take it out again.
fn referenced_keys(subs: &HashMap<String, Vec<Filter>>) -> HashSet<String> {
    subs.values()
        .flat_map(|filters| filter_keys(filters))
        .collect()
}

/// Routing keys one subscription's filters reference.
fn filter_keys(filters: &[Filter]) -> HashSet<String> {
    let mut keys = HashSet::new();
    for filter in filters {
        for pk in filter.pubkeys() {
            keys.insert(format!("pk:{pk}"));
        }
        for event_id in filter.ids.iter().flatten() {
            keys.insert(format!("eid:{event_id}"));
        }
        for event_id in filter.e_tags.iter().flatten() {
            keys.insert(format!("etag:{event_id}"));
        }
    }
    keys
}

/// Removes a subscription from one of the secondary indexes, dropping the
/// key entirely once no subscription references it.
fn remove_from_index(
    index: &mut HashMap<String, HashSet<SubHandle>>,
    key: &str,
    handle: SubHandle,
) {
    let empty = match index.get_mut(key) {
        Some(subs) => {
            subs.remove(&handle);
            subs.is_empty()
        }
        None => false,
    };
    if empty {
        index.remove(key);
    }
}

impl WalletIndex {
    fn new() -> Self {
        Self {
            subscriptions: HashMap::new(),
            handles: HashMap::new(),
            next_handle: 0,
            pk_index: HashMap::new(),
            id_index: HashMap::new(),
            e_index: HashMap::new(),
            info_id_index: HashMap::new(),
            reverse_index: HashMap::new(),
        }
    }

    fn subscribe(&mut self, conn_id: u32, sub_id: String, filters: Vec<Filter>) {
        self.unsubscribe(conn_id, sub_id.clone());

        let sub_key = (sub_id.clone(), filters.clone());
        let handle = match self.handles.get(&sub_key) {
            Some(&handle) => handle,
            None => self.add_subscription(sub_key),
        };
        if let Some(sub) = self.subscriptions.get_mut(&handle) {
            if !sub.conns.contains(&conn_id) {
                sub.conns.push(conn_id);
            }
        }

        self.reverse_index
            .entry(conn_id)
            .or_default()
            .insert(sub_id, filters);
    }

    /// Records a subscription no connection holds yet under a new handle.
    fn add_subscription(&mut self, sub_key: SubKey) -> SubHandle {
        let handle = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1);

        for filter in &sub_key.1 {
            for pk in filter.pubkeys() {
                let entry = self
                    .pk_index
                    .entry(pk)
                    .or_insert_with(|| (HashSet::new(), None));
                entry.0.insert(handle);
            }
            for id in filter.ids.iter().flatten() {
                self.id_index.entry(id.clone()).or_default().insert(handle);
            }
            for event_id in filter.e_tags.iter().flatten() {
                self.e_index
                    .entry(event_id.clone())
                    .or_default()
                    .insert(handle);
            }
        }

        self.handles.insert(sub_key.clone(), handle);
        self.subscriptions.insert(
            handle,
            Subscription {
                key: sub_key,
                conns: Vec::new(),
            },
        );
        handle
    }

    fn unsubscribe(&mut self, conn_id: u32, sub_id: String) {
        let Some(conn_subs) = self.reverse_index.get_mut(&conn_id) else {
            return;
        };
        let removed = conn_subs.remove(&sub_id);
        if conn_subs.is_empty() {
            self.reverse_index.remove(&conn_id);
        }
        let Some(filters) = removed else {
            return;
        };
        let Some(&handle) = self.handles.get(&(sub_id, filters)) else {
            return;
        };
        let Some(sub) = self.subscriptions.get_mut(&handle) else {
            return;
        };
        sub.conns.retain(|&id| id != conn_id);
        if sub.conns.is_empty() {
            self.remove_subscription(handle);
        }
    }

    /// Drops a subscription no connection holds any more from every index.
    fn remove_subscription(&mut self, handle: SubHandle) {
        let Some(sub) = self.subscriptions.remove(&handle) else {
            return;
        };
        for filter in &sub.key.1 {
            for pk in filter.pubkeys() {
                if let Some(entry) = self.pk_index.get_mut(&pk) {
                    entry.0.remove(&handle);
                    if entry.0.is_empty() && entry.1.is_none() {
                        self.pk_index.remove(&pk);
                    }
                }
            }
            for id in filter.ids.iter().flatten() {
                remove_from_index(&mut self.id_index, id, handle);
            }
            for event_id in filter.e_tags.iter().flatten() {
                remove_from_index(&mut self.e_index, event_id, handle);
            }
        }
        self.handles.remove(&sub.key);
    }

    fn disconnect(&mut self, conn_id: u32) {
        let sub_ids: Vec<String> = self
            .reverse_index
            .get(&conn_id)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();

        for sub_id in sub_ids {
            self.unsubscribe(conn_id, sub_id);
        }
    }

    fn get_subscriptions(&self, conn_id: u32) -> HashMap<String, Vec<Filter>> {
        self.reverse_index
            .get(&conn_id)
            .cloned()
            .unwrap_or_default()
    }

    fn sub_count(&self, conn_id: u32) -> usize {
        self.reverse_index.get(&conn_id).map_or(0, HashMap::len)
    }

    fn has_subscription(&self, conn_id: u32, sub_id: &str) -> bool {
        self.reverse_index
            .get(&conn_id)
            .is_some_and(|m| m.contains_key(sub_id))
    }

    fn cache_info(&mut self, event: Event) {
        // The author has at most one info event: drop the reverse id mapping
        // of the previous one before recording the new event.
        if let Some(previous_id) = self
            .pk_index
            .get(&event.pubkey)
            .and_then(|entry| entry.1.as_ref())
            .map(|previous| previous.id.clone())
        {
            self.info_id_index.remove(&previous_id);
        }

        let entry = self
            .pk_index
            .entry(event.pubkey.clone())
            .or_insert_with(|| (HashSet::new(), None));
        self.info_id_index
            .insert(event.id.clone(), event.pubkey.clone());
        entry.1 = Some(event);
    }

    /// Cached info event authored by `pubkey`.
    ///
    /// Only the author resolves. A `p` tag on an info event names the app a
    /// wallet is announcing itself to; it is not a lookup key for that app.
    fn get_info(&self, pubkey: &str) -> Option<Event> {
        self.pk_index.get(pubkey).and_then(|e| e.1.clone())
    }

    /// Removes the cached info event authored by `pubkey` and returns it.
    fn delete_info(&mut self, pubkey: &str) -> Option<Event> {
        let removed = self
            .pk_index
            .get_mut(pubkey)
            .and_then(|entry| entry.1.take());
        if let Some(ref event) = removed {
            self.info_id_index.remove(&event.id);
        }
        // Clean up pk_index entry if both subscriptions and info are gone
        if let Some(entry) = self.pk_index.get(pubkey) {
            if entry.0.is_empty() && entry.1.is_none() {
                self.pk_index.remove(pubkey);
            }
        }
        removed
    }

    fn find_info_pubkey_by_id(&self, event_id: &str) -> Option<String> {
        self.info_id_index.get(event_id).cloned()
    }

    /// Adds every connection registered for a matching subscription to `out`,
    /// keyed by subscription id.
    ///
    /// A reconnecting client leaves its previous id behind until its old
    /// socket reports the close, and each recorded id belongs to a real
    /// subscription — so all of them receive the event. Delivering to the
    /// newest id only (as this used to) let any later connection, including
    /// an attacker's, silence every other subscriber of the same wallet.
    fn collect_matches(
        &self,
        handles: &HashSet<SubHandle>,
        event: &Event,
        out: &mut HashMap<String, Vec<u32>>,
    ) {
        for handle in handles {
            let Some(sub) = self.subscriptions.get(handle) else {
                continue;
            };
            if !sub.key.1.iter().any(|f| f.matches(event)) {
                continue;
            }
            for id in &sub.conns {
                let recipients = out.entry(sub.key.0.clone()).or_default();
                if !recipients.contains(id) {
                    recipients.push(*id);
                }
            }
        }
    }

    fn match_event(&self, event: &Event) -> impl Iterator<Item = (String, Vec<u32>)> {
        let mut sub_to_conns = HashMap::new();

        for pk in event.target_pubkeys() {
            if let Some(entry) = self.pk_index.get(&pk) {
                self.collect_matches(&entry.0, event, &mut sub_to_conns);
            }
        }
        if let Some(subs) = self.id_index.get(&event.id) {
            self.collect_matches(subs, event, &mut sub_to_conns);
        }
        for event_id in event.tags.iter().filter_map(|t| t.event_id()) {
            if let Some(subs) = self.e_index.get(event_id) {
                self.collect_matches(subs, event, &mut sub_to_conns);
            }
        }

        Box::new(sub_to_conns.into_iter())
    }

    fn save(&self, conn_id: u32) -> Option<SavedState> {
        let subscriptions = self.get_subscriptions(conn_id);
        if subscriptions.is_empty() {
            return None;
        }

        Some(SavedState {
            json: conn_state(&subscriptions),
        })
    }

    fn restore(&mut self, conn_id: u32, data: &Value) {
        if let Some(subs_val) = data.get("subscriptions") {
            if let Ok(subs) =
                serde_json::from_value::<HashMap<String, Vec<Filter>>>(subs_val.clone())
            {
                for (sub_id, filters) in subs {
                    self.subscribe(conn_id, sub_id, filters);
                }
            }
        }
        // Older snapshots may still contain an `info_event` copy; it is
        // ignored on purpose. Storage (`info:<pubkey>`) is authoritative.
    }
}

/// Central connection registry: tracks which connection subscribes to which
/// filters, persists per-connection state through [`Storage`] so
/// subscriptions survive Durable Object hibernation, and caches the
/// wallet-service info events needed to answer subscription requests.
pub struct WalletRegistry<S: Storage> {
    storage: S,
    index: WalletIndex,
    limits: Limits,
    /// Current Unix time, injected so info-cache expiry is testable.
    clock: fn() -> u64,
    /// How many info events the cache holds, as of the last enumeration.
    /// `None` means "unknown": the next publish enumerates before trusting it.
    ///
    /// Only an in-memory hint — it exists so a publish does not have to list
    /// the whole cache to find out whether the cap is reached. Losing it (to
    /// hibernation) costs one enumeration; the sweep reseeds it every
    /// `CONN_SWEEP_SECONDS`.
    info_count: Option<usize>,
    /// How many of `info_count` were pinned at the last enumeration. They sit
    /// outside the cap, so a publish trims only past `max + pinned`.
    pinned_info_count: usize,
    /// Authors pinned at the last enumeration; `None` until one has run since
    /// the object woke. Lets a read keep an expired but pinned event.
    pinned_authors: Option<HashSet<String>>,
}

/// An action the transport must take after [`WalletRegistry::match_event`].
#[derive(Debug, PartialEq, Eq)]
pub enum RegistryResponse {
    /// Deliver the event on the given subscription of this live connection.
    Send { recipient_id: u32, sub_id: String },
    /// The event matches this connection via the persisted pubkey index,
    /// but its live subscription state is not loaded (e.g. its WebSocket is
    /// hibernating) — the transport must hydrate the connection (reload
    /// state) before delivery.
    WakeUp(u32),
}

impl<S: Storage> WalletRegistry<S> {
    /// Creates a registry over the given storage with relay limits applied
    /// (max subscriptions per connection). `clock` returns Unix time and is
    /// used for info-cache expiry; production passes
    /// [`crate::util::now`](crate::util::now), tests pass `test_now`.
    pub fn new(storage: S, limits: Limits, clock: fn() -> u64) -> Self {
        Self {
            storage,
            index: WalletIndex::new(),
            limits,
            clock,
            info_count: None,
            pinned_info_count: 0,
            pinned_authors: None,
        }
    }

    /// Registers a subscription for the connection and persists it to
    /// storage (the hibernation contract: without persistence the
    /// subscription is lost when the DO sleeps).
    ///
    /// # Errors
    ///
    /// Returns [`RelayError::Generic`](crate::nostr::RelayError::Generic)
    /// when a *new* subscription would exceed
    /// `limits.max_subscriptions_per_connection` or
    /// `limits.max_routing_keys_per_connection`, or when persistence fails. A
    /// `REQ` that reuses an existing `sub_id` replaces that subscription
    /// (NIP-01), so it is allowed at the limit, and the connection is taken
    /// out of every `pk:`/`eid:`/`etag:` key that only the replaced filters
    /// used.
    pub async fn subscribe(
        &mut self,
        conn_id: u32,
        sub_id: String,
        filters: Vec<Filter>,
    ) -> crate::nostr::Result<()> {
        // Saving without the stored subscriptions would overwrite them.
        if let Err(e) = self.load(conn_id).await {
            log_error!("subscribe load failed: conn={}: {}", conn_id, e);
            return Err(crate::nostr::RelayError::Generic(
                "could not save subscription".to_string(),
            ));
        }
        let count = self.index.sub_count(conn_id);
        let replacing = self.index.has_subscription(conn_id, &sub_id);
        if !replacing && count >= self.limits.max_subscriptions_per_connection {
            return Err(crate::nostr::RelayError::Generic(format!(
                "too many subscriptions: {} (max {})",
                count, self.limits.max_subscriptions_per_connection
            )));
        }

        // The keys bound memory and teardown (`on_terminate` reads every one),
        // so the budget is checked against the whole connection.
        let mut prospective = self.index.get_subscriptions(conn_id);
        let before = referenced_keys(&prospective);
        let previous = prospective.insert(sub_id.clone(), filters.clone());
        let after = referenced_keys(&prospective);
        let keys = after.len();
        if keys > self.limits.max_routing_keys_per_connection {
            return Err(crate::nostr::RelayError::Generic(format!(
                "too many routing keys: {keys} (max {})",
                self.limits.max_routing_keys_per_connection
            )));
        }
        let bytes = conn_state(&prospective).to_string().len();
        if bytes > MAX_CONN_STATE_BYTES {
            return Err(crate::nostr::RelayError::Generic(format!(
                "subscriptions too large: {bytes} bytes (max {MAX_CONN_STATE_BYTES})"
            )));
        }

        // Every key of this `REQ`, not only the new ones: sending the same
        // `REQ` again restores a membership that was lost.
        let mut req_keys: Vec<String> = filter_keys(&filters).into_iter().collect();
        req_keys.sort_unstable();
        let may_pin = filters
            .iter()
            .any(|f| f.p_tags.is_some() || f.authors.is_some());
        self.index.subscribe(conn_id, sub_id.clone(), filters);
        if let Err(e) = self.sync(conn_id, &req_keys).await {
            log_error!(
                "subscribe save failed: conn={} sub={}: {}",
                conn_id,
                short(&sub_id, 16),
                e
            );
            // The client is told the subscription is closed, so memory and
            // storage go back to the state before this `REQ`. Part of the save
            // may have committed.
            match previous {
                Some(old) => self.index.subscribe(conn_id, sub_id, old),
                None => self.index.unsubscribe(conn_id, sub_id),
            }
            self.leave_dropped_keys(conn_id, &after, &before).await;
            self.save_conn_state(conn_id).await;
            return Err(crate::nostr::RelayError::Generic(
                "could not save subscription".to_string(),
            ));
        }

        // Only after a successful save, so the old keys still match `conn:`
        // if it fails.
        self.leave_dropped_keys(conn_id, &before, &after).await;
        // This subscription may pin an author the last trim did not see. Adding
        // its pubkeys instead would grow the set with every `REQ` until a trim.
        if may_pin {
            self.pinned_authors = None;
        }
        Ok(())
    }

    /// Removes a subscription and re-persists the connection state; never
    /// fails (persistence problems are logged).
    ///
    /// Also drops the connection from any `pk:`/`eid:`/`etag:` key that no
    /// remaining subscription references.
    pub async fn unsubscribe(&mut self, conn_id: u32, sub_id: String) {
        // A `CLOSE` for a subscription this connection does not have changes
        // nothing, so there is no state to persist. Rewriting the snapshot
        // anyway would charge the connection's whole routing index — up to
        // `max_routing_keys_per_connection` reads — for a message that did not
        // ask for anything, which is exactly the loop a client can repeat.
        if !self.index.has_subscription(conn_id, &sub_id) {
            return;
        }

        let before = referenced_keys(&self.index.get_subscriptions(conn_id));
        self.index.unsubscribe(conn_id, sub_id.clone());
        let after = referenced_keys(&self.index.get_subscriptions(conn_id));
        self.leave_dropped_keys(conn_id, &before, &after).await;
        if let Err(e) = self.sync(conn_id, &[]).await {
            log_error!(
                "unsubscribe sync failed: conn={} sub={} err={}",
                conn_id,
                sub_id,
                e
            );
        }
    }

    /// Matches an event against every live subscription plus the persisted
    /// routing indexes (pubkey, event ID, `#e`), returning the delivery
    /// actions for the transport (see [`RegistryResponse`]). Loading
    /// connections from storage may also prune stale index entries.
    pub async fn match_event(&mut self, event: &Event) -> Vec<RegistryResponse> {
        let mut responses = Vec::new();
        let mut woken = HashSet::new();

        let mut keys: Vec<String> = event
            .target_pubkeys()
            .into_iter()
            .map(|pk| format!("pk:{pk}"))
            .collect();
        keys.push(format!("eid:{}", event.id));
        for event_id in event.tags.iter().filter_map(|t| t.event_id()) {
            keys.push(format!("etag:{event_id}"));
        }

        keys.sort_unstable();
        keys.dedup();
        for id in self.load_indexed(&keys).await {
            if woken.insert(id) {
                responses.push(RegistryResponse::WakeUp(id));
            }
        }

        for (sub_id, conns) in self.index.match_event(event) {
            for id in conns {
                responses.push(RegistryResponse::Send {
                    recipient_id: id,
                    sub_id: sub_id.clone(),
                });
            }
        }
        responses
    }

    /// Restores the connection's subscriptions from storage into the live
    /// index; returns whether it has subscriptions afterwards. The cached
    /// info event is read lazily from `info:<pubkey>`, never from the
    /// connection snapshot.
    ///
    /// # Errors
    ///
    /// When `conn:<id>` could not be read; the connection may still have
    /// subscriptions.
    pub async fn load(&mut self, conn_id: u32) -> Result<bool, StorageError> {
        if self.index.sub_count(conn_id) > 0 {
            return Ok(true);
        }
        let key = format!("conn:{conn_id}");
        if let Some(data) = self.storage.get(&key).await? {
            self.restore_conn(conn_id, &data);
            return Ok(true);
        }
        log_debug!("load: conn={} not found in storage", conn_id);
        Ok(false)
    }

    /// Whether the connection holds at least one subscription right now,
    /// reading its persisted state first so a hibernating wallet is never
    /// mistaken for an idle client.
    ///
    /// A connection whose state cannot be read counts as subscribed, so it is
    /// not closed for being idle.
    pub async fn has_subscriptions(&mut self, conn_id: u32) -> bool {
        if let Err(e) = self.load(conn_id).await {
            log_error!("load failed, keeping conn={}: {}", conn_id, e);
            return true;
        }
        self.index.sub_count(conn_id) > 0
    }

    fn restore_conn(&mut self, conn_id: u32, data: &Value) {
        self.index.restore(conn_id, data);
        let count = self.index.sub_count(conn_id);
        log_info!("restored conn={} with {} subscriptions", conn_id, count);
    }

    /// Loads every connection listed under the persisted routing keys
    /// (`pk:`, `eid:`, `etag:`) and returns the ids now in memory. Reads the
    /// keys in one batch and the connections not yet in memory in another.
    ///
    /// An id whose `conn:` is confirmed missing is pruned from the keys. An id
    /// whose `conn:` could not be read is left alone: pruning it would cut a
    /// live connection off from every later event.
    async fn load_indexed(&mut self, keys: &[String]) -> Vec<u32> {
        let lists: Vec<(String, Vec<u32>)> = match self.get_all(keys).await {
            Ok(stored) => stored
                .into_iter()
                .map(|(key, value)| (key, parse_conn_ids(&value)))
                .collect(),
            Err(e) => {
                log_error!("routing key read failed: {}", e);
                return Vec::new();
            }
        };

        let mut missing: Vec<u32> = lists
            .iter()
            .flat_map(|(_, ids)| ids.iter().copied())
            .filter(|id| self.index.sub_count(*id) == 0)
            .collect();
        missing.sort_unstable();
        missing.dedup();
        let (gone, unreadable) = match self.restore_conns(&missing).await {
            Ok(gone) => (gone, HashSet::new()),
            Err(e) => {
                log_error!("connection state read failed: {}", e);
                (HashSet::new(), missing.into_iter().collect())
            }
        };

        let mut loaded = Vec::new();
        let mut emptied = Vec::new();
        let mut pruned = HashMap::new();
        for (key, ids) in lists {
            let kept: Vec<u32> = ids
                .iter()
                .copied()
                .filter(|id| !gone.contains(id))
                .collect();
            loaded.extend(kept.iter().filter(|id| !unreadable.contains(*id)));
            if kept.is_empty() {
                log_debug!("stale index cleaned: key={}", short(&key, 24));
                emptied.push(key);
            } else if kept.len() < ids.len() {
                pruned.insert(key, serde_json::json!(kept));
            }
        }
        self.delete_all(&emptied).await;
        if let Err(e) = self.put_all(pruned).await {
            log_error!("stale index prune failed: {}", e);
        }
        loaded
    }

    /// Restores the given connections from storage in one batch; returns the
    /// ids that have no stored state.
    async fn restore_conns(&mut self, ids: &[u32]) -> Result<HashSet<u32>, StorageError> {
        let keys: Vec<String> = ids.iter().map(|id| format!("conn:{id}")).collect();
        let stored = self.get_all(&keys).await?;
        let mut gone = HashSet::new();
        for (id, key) in ids.iter().zip(&keys) {
            match stored.get(key) {
                Some(data) => self.restore_conn(*id, data),
                None => {
                    gone.insert(*id);
                }
            }
        }
        Ok(gone)
    }

    /// Final teardown: drops live index entries and deletes persisted state
    /// (`conn:<id>` plus its `pk:`/`eid:`/`etag:` memberships).
    pub async fn on_terminate(&mut self, id: u32) {
        let keys = referenced_keys(&self.index.get_subscriptions(id));

        self.index.disconnect(id);

        let keys: Vec<String> = keys.into_iter().collect();
        self.remove_conn_from_keys(&keys, id).await;

        log_debug!("deleted conn state: conn={}", id);
        self.storage
            .delete_batch(vec![format!("conn:{}", id)])
            .await;
    }

    /// Caches a wallet-service info event in memory and in storage:
    /// `info:<author>` holds the event itself and `infoid:<event id>` maps the
    /// event back to its author, so kind `5` deletion by `e` tag still works
    /// after hibernation.
    ///
    /// `p` tags on the event are stored as part of it but indexed by nothing:
    /// they name the app the wallet is announcing itself to, and the relay
    /// does not treat them as a discovery path. A `#p`-only `REQ` therefore
    /// only matches an event whose author is that pubkey.
    pub async fn cache_info(&mut self, event: Event) {
        log_debug!("persist info: pk={}", short(&event.pubkey, 8));

        // The author has at most one info event. A republish must drop the
        // previous event's reverse mapping; after hibernation only storage
        // knows the previous event.
        let previous = match self
            .index
            .pk_index
            .get(&event.pubkey)
            .and_then(|entry| entry.1.clone())
        {
            Some(previous) => Some(previous),
            None => match self
                .read_info_event(&format!("info:{}", event.pubkey))
                .await
            {
                Ok(previous) => previous,
                Err(e) => {
                    // Without the previous event, an older one could replace it.
                    log_error!("info not cached, previous unreadable: {}", e);
                    return;
                }
            },
        };

        if previous
            .as_ref()
            .is_some_and(|previous| !replaces(&event, previous))
        {
            log_debug!("info ignored: not newer than the cached event");
            return;
        }

        let mut entries = HashMap::new();
        let value = serde_json::to_value(&event).unwrap_or(serde_json::Value::Null);
        if !value.is_null() {
            entries.insert(format!("info:{}", event.pubkey), value);
        }
        entries.insert(
            format!("infoid:{}", event.id),
            serde_json::json!(event.pubkey.clone()),
        );
        // Memory and the old `infoid:` change only once storage holds the new
        // event, so a failed write leaves the previous event whole.
        if let Err(e) = self.storage.put_batch(entries).await {
            log_error!(
                "info cache write failed: pk={}: {}",
                short(&event.pubkey, 8),
                e
            );
            return;
        }
        if let Some(previous) = &previous {
            self.storage
                .delete_batch(vec![format!("infoid:{}", previous.id)])
                .await;
        }

        // A republish replaces this author's entry; only a first publish adds
        // one. Counting it now keeps the hint honest without a second read.
        if previous.is_none() {
            self.add_info_event();
        }
        self.index.cache_info(event);

        // Bounded cache: whoever publishes decides how many keys exist, so the
        // cap is enforced here rather than only on the sweep. The hint keeps
        // the common case (cache not yet full) free of enumeration; an unknown
        // hint enumerates once.
        let max = self.limits.max_unpinned_info_events;
        let limit = max.saturating_add(self.pinned_info_count);
        if max > 0 && self.info_count.is_none_or(|count| count > limit) {
            self.trim_info_cache().await;
        }
    }

    /// Records that one more info event is cached, when the count is known.
    fn add_info_event(&mut self) {
        if let Some(count) = self.info_count.as_mut() {
            *count = count.saturating_add(1);
        }
    }

    /// Records that `removed` info events are no longer cached. A hint that is
    /// too high only forces an extra enumeration; one that is too low would
    /// stop enforcing the cap, so an unknown count stays unknown.
    fn forget_info_events(&mut self, removed: usize) {
        if let Some(count) = self.info_count.as_mut() {
            *count = count.saturating_sub(removed);
        }
    }

    /// Cached wallet-service info event authored by `pubkey`. Reads the
    /// in-memory index first, then `info:<pubkey>`; nothing else resolves.
    ///
    /// An expired event is treated as absent and removed: serving it would
    /// keep advertising a wallet that may no longer exist. A pinned one is
    /// served, since a subscription still waits on that wallet. After a wake,
    /// or a `REQ` that names a pubkey, the pins are unknown, so the event is
    /// served and the next trim decides.
    pub async fn get_info(&mut self, pubkey: &str) -> Option<Event> {
        let event = self.load_info(pubkey).await?;
        let unpinned = self
            .pinned_authors
            .as_ref()
            .is_some_and(|pinned| !pinned.contains(pubkey));
        if unpinned && self.is_expired(&event) {
            log_debug!(
                "info expired: pk={} age={}s",
                short(pubkey, 8),
                (self.clock)().saturating_sub(event.created_at)
            );
            self.prune_info_entries(vec![InfoSummary::from(&event)])
                .await;
            return None;
        }
        Some(event)
    }

    /// Drops unpinned cached info events that are too old or that no longer
    /// fit under `max_unpinned_info_events`; returns how many events were
    /// removed.
    ///
    /// The idle sweep calls this so the cache self-cleans while the object is
    /// awake, instead of depending on someone reading a stale key.
    pub async fn prune_info_cache(&mut self) -> usize {
        self.trim_info_cache().await
    }

    /// One pass over the cached info events: drop unreadable values, oversized
    /// events and expired unpinned events, then evict the oldest unpinned
    /// events beyond the cap. Pinned events are kept whatever their age.
    ///
    /// Eviction frees a tenth of the cap at a time, so a burst of publishes
    /// pays for one enumeration per eviction rather than one per publish.
    async fn trim_info_cache(&mut self) -> usize {
        let ttl = self.limits.info_ttl_seconds;
        let max = self.limits.max_unpinned_info_events;
        if ttl == 0 && max == 0 {
            return 0;
        }

        let cached = match self.collect_cached_info().await {
            Ok(cached) => cached,
            Err(e) => {
                // A partial listing is not the cache: nothing is evicted from
                // it, and the count hint stays as it was.
                log_error!("info cache listing failed: {}", e);
                return 0;
            }
        };
        let pinned = {
            let authors: HashSet<&str> = cached.events.iter().map(|e| e.pubkey.as_str()).collect();
            match self.collect_pinned_authors(&authors).await {
                Ok(pinned) => pinned,
                Err(e) => {
                    // Without every connection, a live wallet could look unpinned.
                    log_error!("info cache: connection listing failed: {}", e);
                    return 0;
                }
            }
        };
        if !cached.malformed.is_empty() {
            log_warn!(
                "info cache: dropping {} unreadable entries",
                cached.malformed.len()
            );
            self.delete_all(&cached.malformed).await;
        }

        let now = (self.clock)();
        let mut pinned_kept = 0usize;
        let mut keep: Vec<InfoSummary> = Vec::new();
        let mut drop: Vec<InfoSummary> = cached.oversized;
        for event in cached.events {
            if pinned.contains(&event.pubkey) {
                pinned_kept += 1;
            } else if ttl > 0 && now.saturating_sub(event.created_at) > ttl {
                drop.push(event);
            } else {
                keep.push(event);
            }
        }

        if max > 0 && keep.len() > max {
            let target = max.saturating_sub(max / 10).max(1);
            // Newest first: everything after `target` is the oldest surplus.
            keep.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
            let older = keep.split_off(target.min(keep.len()));
            drop.extend(older);
        }

        let removed = drop.len();
        if !drop.is_empty() {
            log_info!(
                "info cache trimmed: {} removed, {} pinned (max={}, ttl={}s)",
                removed,
                pinned_kept,
                max,
                ttl
            );
            self.prune_info_entries(drop).await;
        }

        // The enumeration above is the ground truth: reseed the hint from it
        // *after* pruning, so the evictions are not subtracted twice.
        self.info_count = Some(keep.len().saturating_add(pinned_kept));
        self.pinned_info_count = pinned_kept;
        self.pinned_authors = Some(pinned);
        removed
    }

    /// Authors pinned by every stored connection, one page of `conn:` states
    /// at a time. Only `cached` authors can be pinned.
    ///
    /// `conn:` rather than `pk:`: it holds exactly what each connection
    /// subscribes to now, and it survives hibernation, so a wallet whose socket
    /// sleeps stays pinned.
    async fn collect_pinned_authors(
        &self,
        cached: &HashSet<&str>,
    ) -> Result<HashSet<String>, StorageError> {
        let mut pinned = HashSet::new();
        let mut start_after: Option<String> = None;
        loop {
            let page = self
                .storage
                .list_page("conn:", start_after.as_deref(), CONN_LIST_PAGE_SIZE)
                .await?;
            let Some((last_key, _)) = page.last() else {
                return Ok(pinned);
            };
            let next = last_key.clone();
            let full = page.len() == CONN_LIST_PAGE_SIZE;
            for (_, value) in &page {
                pinned.extend(conn_pins(value, cached));
            }
            if !full {
                return Ok(pinned);
            }
            start_after = Some(next);
        }
    }

    /// Whether a cached event is past its time to live. `0` disables expiry.
    fn is_expired(&self, event: &Event) -> bool {
        let ttl = self.limits.info_ttl_seconds;
        ttl > 0 && (self.clock)().saturating_sub(event.created_at) > ttl
    }

    /// Reads the cache one page at a time and sorts it into readable events,
    /// events over [`MAX_INFO_EVENT_BYTES`] (stored before that limit existed)
    /// and keys whose value no longer parses.
    async fn collect_cached_info(&self) -> Result<CachedInfo, StorageError> {
        let mut cached = CachedInfo::default();
        let mut start_after: Option<String> = None;
        loop {
            let page = self
                .storage
                .list_page("info:", start_after.as_deref(), INFO_LIST_PAGE_SIZE)
                .await?;
            let Some((last_key, _)) = page.last() else {
                return Ok(cached);
            };
            let next = last_key.clone();
            let full = page.len() == INFO_LIST_PAGE_SIZE;
            for (key, value) in page {
                match serde_json::from_value::<Event>(value) {
                    Ok(event) if event.json_len() > MAX_INFO_EVENT_BYTES => {
                        cached.oversized.push(InfoSummary::from(&event));
                    }
                    Ok(event) => cached.events.push(InfoSummary::from(&event)),
                    Err(_) => cached.malformed.push(key),
                }
            }
            if !full {
                return Ok(cached);
            }
            start_after = Some(next);
        }
    }

    /// Removes the given info events from memory and storage, together with
    /// their `infoid:` reverse mappings.
    async fn prune_info_entries(&mut self, events: Vec<InfoSummary>) {
        if events.is_empty() {
            return;
        }

        let mut keys = Vec::with_capacity(events.len().saturating_mul(2));
        for event in &events {
            keys.push(format!("info:{}", event.pubkey));
            keys.push(format!("infoid:{}", event.id));
        }

        self.delete_all(&keys).await;
        self.forget_info_events(events.len());
        for event in &events {
            self.index.delete_info(&event.pubkey);
        }
    }

    /// Removes the stored state of connections whose socket no longer exists;
    /// returns how many were removed.
    ///
    /// A deploy, an eviction or a crash drops every socket without a close
    /// event, so `on_terminate` never runs for them and their `conn:` state
    /// and routing memberships stay forever. `live` holds the ids of the
    /// sockets that still exist. A full pass runs at most once per
    /// `interval` seconds (`0` disables it) and removes at most
    /// [`ORPHAN_SWEEP_LIMIT`]; a pass cut short by that limit is not recorded,
    /// so the next call continues.
    /// Whether the alarm's info cache sweep is due: always when `interval`
    /// is 0, otherwise once `interval` seconds have passed since the last one.
    /// The sweep lists every `info:` and `conn:` key, so it must not run on
    /// every alarm. A failed read skips it; the next alarm asks again.
    pub async fn info_sweep_due(&self, interval: u64) -> bool {
        if interval == 0 {
            return true;
        }
        match self.storage.get(INFO_SWEEP_KEY).await {
            Ok(value) => value
                .and_then(|value| value.as_u64())
                .is_none_or(|last| (self.clock)().saturating_sub(last) >= interval),
            Err(e) => {
                log_error!("info cache sweep skipped: {}", e);
                false
            }
        }
    }

    /// Records that the info cache sweep ran, unless `interval` is 0.
    pub async fn record_info_sweep(&self, interval: u64) {
        if interval == 0 {
            return;
        }
        let now = (self.clock)();
        let entries = HashMap::from([(INFO_SWEEP_KEY.to_string(), Value::from(now))]);
        if let Err(e) = self.storage.put_batch(entries).await {
            log_error!("info cache sweep time not saved: {}", e);
        }
    }

    pub async fn prune_orphaned_connections(
        &mut self,
        live: &HashSet<u32>,
        interval: u64,
    ) -> usize {
        if interval == 0 {
            return 0;
        }
        let now = (self.clock)();
        let last = match self.storage.get(ORPHAN_SWEEP_KEY).await {
            Ok(value) => value.and_then(|value| value.as_u64()),
            Err(e) => {
                log_error!("orphan sweep skipped: {}", e);
                return 0;
            }
        };
        if last.is_some_and(|last| now.saturating_sub(last) < interval) {
            return 0;
        }

        let orphans = match self.find_orphaned_connections(live).await {
            Ok(orphans) => orphans,
            Err(e) => {
                // Not recorded as a pass, so the next alarm tries again.
                log_error!("orphan sweep listing failed: {}", e);
                return 0;
            }
        };
        let mut complete = true;
        for &id in &orphans {
            // Loaded first so `on_terminate` knows which routing keys to clean.
            if let Err(e) = self.load(id).await {
                log_error!("orphan sweep: conn={} unreadable: {}", id, e);
                complete = false;
                continue;
            }
            self.on_terminate(id).await;
        }
        if complete && orphans.len() < ORPHAN_SWEEP_LIMIT {
            let entries = HashMap::from([(ORPHAN_SWEEP_KEY.to_string(), Value::from(now))]);
            let _ = self.storage.put_batch(entries).await;
        }
        orphans.len()
    }

    /// Ids with a stored `conn:` state but no socket in `live`, up to
    /// [`ORPHAN_SWEEP_LIMIT`].
    async fn find_orphaned_connections(
        &self,
        live: &HashSet<u32>,
    ) -> Result<Vec<u32>, StorageError> {
        let mut orphans = Vec::new();
        let mut start_after: Option<String> = None;
        loop {
            let page = self
                .storage
                .list_page("conn:", start_after.as_deref(), INFO_LIST_PAGE_SIZE)
                .await?;
            let Some((last_key, _)) = page.last() else {
                return Ok(orphans);
            };
            let next = last_key.clone();
            let full = page.len() == INFO_LIST_PAGE_SIZE;
            for (key, _) in page {
                let id = key
                    .strip_prefix("conn:")
                    .and_then(|id| id.parse::<u32>().ok());
                if let Some(id) = id.filter(|id| !live.contains(id)) {
                    orphans.push(id);
                    if orphans.len() == ORPHAN_SWEEP_LIMIT {
                        return Ok(orphans);
                    }
                }
            }
            if !full {
                return Ok(orphans);
            }
            start_after = Some(next);
        }
    }

    /// Deletes keys in the [`RETIRED_KEY_PREFIXES`] families. Nothing writes
    /// them any more, so this is a one-way cleanup for already-deployed
    /// storage; returns how many keys were removed.
    ///
    /// One pass removes at most [`RETIRED_KEY_SWEEP_LIMIT`] keys in total, and
    /// skips the listing of later families once that budget is spent. The next
    /// alarm continues where this one stopped; on clean storage a pass costs
    /// one listing per family.
    pub async fn prune_retired_keys(&self) -> usize {
        let mut keys: Vec<String> = Vec::new();
        for prefix in RETIRED_KEY_PREFIXES {
            let room = RETIRED_KEY_SWEEP_LIMIT.saturating_sub(keys.len());
            if room == 0 {
                break;
            }
            match self.storage.list_page(prefix, None, room).await {
                Ok(page) => keys.extend(page.into_iter().map(|(key, _)| key)),
                Err(e) => {
                    log_warn!("retired key listing failed: {}: {}", prefix, e);
                }
            }
        }
        if keys.is_empty() {
            return 0;
        }
        self.delete_all(&keys).await;
        keys.len()
    }

    /// Loads the cached event for `pubkey` without applying the time to live.
    async fn load_info(&mut self, pubkey: &str) -> Option<Event> {
        if let Some(event) = self.index.get_info(pubkey) {
            return Some(event);
        }

        let event = match self.read_info_event(&format!("info:{pubkey}")).await {
            Ok(event) => event?,
            Err(e) => {
                log_error!("info read failed: pk={}: {}", short(pubkey, 8), e);
                return None;
            }
        };
        log_debug!("info restored from storage: pk={}", short(pubkey, 8));
        self.index.cache_info(event.clone());
        Some(event)
    }

    /// The info event stored under `key`; `Ok(None)` when there is none or it
    /// does not parse.
    async fn read_info_event(&self, key: &str) -> Result<Option<Event>, StorageError> {
        let value = self.storage.get(key).await?;
        Ok(value.and_then(|value| serde_json::from_value::<Event>(value).ok()))
    }

    /// Removes the cached info event authored by `pubkey` from memory and
    /// storage, together with the event's `infoid:` reverse mapping. The event
    /// is read from storage when the in-memory index was lost to hibernation.
    pub async fn delete_info(&mut self, pubkey: &str) {
        let removed = self.index.delete_info(pubkey);

        let stored_event = match removed {
            Some(event) => Some(event),
            None => self
                .read_info_event(&format!("info:{pubkey}"))
                .await
                .unwrap_or_else(|e| {
                    // The deletion still goes ahead; only `infoid:` may stay.
                    log_warn!("info delete: event unreadable, infoid kept: {}", e);
                    None
                }),
        };

        let mut keys = vec![format!("info:{pubkey}")];
        match stored_event {
            Some(event) => {
                self.forget_info_events(1);
                if let Some(pinned) = self.pinned_authors.as_mut() {
                    if pinned.remove(pubkey) {
                        self.pinned_info_count = self.pinned_info_count.saturating_sub(1);
                    }
                }
                log_debug!("info deleted: pk={}", short(pubkey, 8));
                keys.push(format!("infoid:{}", event.id));
            }
            None => {
                log_debug!("info delete: nothing cached for pk={}", short(pubkey, 8));
            }
        }
        self.storage.delete_batch(keys).await;
    }

    /// Maps an info event's ID back to the wallet service's public key.
    /// Reads the in-memory index first and falls back to the persisted
    /// `infoid:` key, so the lookup works after hibernation.
    pub async fn find_info_pubkey_by_id(&self, event_id: &str) -> Option<String> {
        if let Some(pubkey) = self.index.find_info_pubkey_by_id(event_id) {
            return Some(pubkey);
        }
        match self.storage.get(&format!("infoid:{event_id}")).await {
            Ok(value) => value?.as_str().map(str::to_string),
            Err(e) => {
                log_error!("infoid read failed: {}", e);
                None
            }
        }
    }

    /// Handles a kind `5` deletion that references an info event by id: the
    /// event is deleted only when `author` signed the deletion and the id is
    /// still the author's current info event. A superseded id (the author
    /// republished since) is ignored so an old reference cannot delete the
    /// newer event. Returns whether something was deleted.
    pub async fn delete_info_by_event(&mut self, event_id: &str, author: &str) -> bool {
        let Some(info_pk) = self.find_info_pubkey_by_id(event_id).await else {
            return false;
        };
        if info_pk != author {
            log_debug!("info delete by e-tag denied: author mismatch");
            return false;
        }
        match self.get_info(&info_pk).await {
            Some(event) if event.id == event_id => {
                self.delete_info(&info_pk).await;
                true
            }
            Some(_) => {
                log_debug!("info delete by e-tag ignored: superseded event id");
                false
            }
            None => false,
        }
    }

    /// Saves `conn:<id>` and adds the connection to `keys`, in one atomic write.
    ///
    /// Only the keys of the change are written, not every key the connection
    /// references: the stored keys already list it (see ADR 0002), so a
    /// `REQ` costs what it adds, not the size of the connection.
    async fn sync(&self, conn_id: u32, keys: &[String]) -> Result<(), StorageError> {
        let Some(state) = self.index.save(conn_id) else {
            self.storage
                .delete_batch(vec![format!("conn:{}", conn_id)])
                .await;
            return Ok(());
        };
        // A failed read must not count as "no other connection": writing this
        // one alone would drop every other member of the key.
        let mut stored = self.get_all(keys).await?;
        let mut entries = HashMap::from([(format!("conn:{conn_id}"), state.json)]);
        for key in keys.iter().cloned() {
            let mut ids = parse_conn_ids(&stored.remove(&key).unwrap_or(Value::Null));
            if !ids.contains(&conn_id) {
                ids.push(conn_id);
            }
            entries.insert(key, serde_json::json!(ids));
        }
        self.put_all(entries).await
    }

    /// Rewrites only `conn:<id>` from the live index, deleting it when the
    /// connection has no subscription left.
    async fn save_conn_state(&self, conn_id: u32) {
        let key = format!("conn:{conn_id}");
        match self.index.save(conn_id) {
            Some(state) => {
                let entries = HashMap::from([(key, state.json)]);
                if let Err(e) = self.storage.put_batch(entries).await {
                    log_error!("conn state restore failed: conn={}: {}", conn_id, e);
                }
            }
            None => self.storage.delete_batch(vec![key]).await,
        }
    }

    /// Writes `entries` in calls of at most [`MAX_STORAGE_BATCH`]. All calls
    /// start before any is awaited, so a Durable Object commits them as one
    /// atomic write.
    async fn put_all(&self, entries: HashMap<String, Value>) -> Result<(), StorageError> {
        let mut batches: Vec<HashMap<String, Value>> = Vec::new();
        for (key, value) in entries {
            match batches.last_mut() {
                Some(batch) if batch.len() < MAX_STORAGE_BATCH => {
                    batch.insert(key, value);
                }
                _ => batches.push(HashMap::from([(key, value)])),
            }
        }
        let puts = batches
            .into_iter()
            .map(|batch| self.storage.put_batch(batch));
        futures::future::join_all(puts).await.into_iter().collect()
    }

    /// Reads `keys` in calls of at most [`MAX_STORAGE_BATCH`], all started
    /// together.
    async fn get_all(&self, keys: &[String]) -> Result<HashMap<String, Value>, StorageError> {
        let gets = keys
            .chunks(MAX_STORAGE_BATCH)
            .map(|chunk| self.storage.get_batch(chunk.to_vec()));
        let mut values = HashMap::new();
        for batch in futures::future::join_all(gets).await {
            values.extend(batch?);
        }
        Ok(values)
    }

    /// Deletes `keys` in calls of at most [`MAX_STORAGE_BATCH`], all started
    /// together.
    async fn delete_all(&self, keys: &[String]) {
        let deletes = keys
            .chunks(MAX_STORAGE_BATCH)
            .map(|chunk| self.storage.delete_batch(chunk.to_vec()));
        futures::future::join_all(deletes).await;
    }

    /// Takes `conn_id` out of the routing keys in `before` that `after` no
    /// longer references. `sync()` only ever adds, so this is the removal half.
    async fn leave_dropped_keys(
        &self,
        conn_id: u32,
        before: &HashSet<String>,
        after: &HashSet<String>,
    ) {
        let dropped: Vec<String> = before.difference(after).cloned().collect();
        self.remove_conn_from_keys(&dropped, conn_id).await;
    }

    /// Takes `conn_id` out of the persisted connection lists under `keys`,
    /// deleting each list it leaves empty. Best-effort: failures are logged.
    async fn remove_conn_from_keys(&self, keys: &[String], conn_id: u32) {
        let stored = match self.get_all(keys).await {
            Ok(stored) => stored,
            Err(e) => {
                log_error!("routing index read failed: conn={}: {}", conn_id, e);
                return;
            }
        };
        let mut emptied = Vec::new();
        let mut kept = HashMap::new();
        for (key, value) in stored {
            let ids: Vec<u32> = parse_conn_ids(&value)
                .into_iter()
                .filter(|x| *x != conn_id)
                .collect();
            if ids.is_empty() {
                emptied.push(key);
            } else {
                kept.insert(key, serde_json::json!(ids));
            }
        }
        self.delete_all(&emptied).await;
        if let Err(e) = self.put_all(kept).await {
            log_error!("routing index update failed: conn={}: {}", conn_id, e);
        }
    }
}

/// The stored form of a connection's subscriptions (`conn:<id>`).
fn conn_state(subscriptions: &HashMap<String, Vec<Filter>>) -> Value {
    serde_json::json!({ "subscriptions": subscriptions })
}

/// Authors one stored connection state (`conn:<id>`) pins: one per
/// subscription. A state that does not parse pins nothing.
fn conn_pins(value: &Value, cached: &HashSet<&str>) -> Vec<String> {
    let Some(subscriptions) = value.get("subscriptions") else {
        return Vec::new();
    };
    let Ok(subscriptions) = HashMap::<String, Vec<Filter>>::deserialize(subscriptions) else {
        return Vec::new();
    };
    subscriptions
        .values()
        .filter_map(|filters| subscription_pin(filters, cached))
        .map(str::to_string)
        .collect()
}

/// The author a subscription pins: the first `#p` value, then the first
/// `authors` value, each in hex order, that has a cached info event.
///
/// `#p` comes first because a wallet service subscribes to requests
/// addressed to it, while a client's `#p` names itself and has no info event.
/// One pin per subscription bounds the pinned events by the subscription
/// limits, with no setting of its own.
fn subscription_pin<'a>(filters: &'a [Filter], cached: &HashSet<&str>) -> Option<&'a str> {
    let mut p_tags: Vec<&str> = filters
        .iter()
        .flat_map(|f| f.p_tags.iter().flatten())
        .map(String::as_str)
        .collect();
    p_tags.sort_unstable();
    let mut authors: Vec<&str> = filters
        .iter()
        .flat_map(|f| f.authors.iter().flatten())
        .map(String::as_str)
        .collect();
    authors.sort_unstable();
    p_tags
        .into_iter()
        .chain(authors)
        .find(|pubkey| cached.contains(pubkey))
}

/// Whether `new` replaces `old` as a replaceable event (NIP-01): the later
/// `created_at` wins, and on a tie the lower id. The same event does not
/// replace itself.
fn replaces(new: &Event, old: &Event) -> bool {
    new.created_at > old.created_at || (new.created_at == old.created_at && new.id < old.id)
}

/// Decodes a persisted connection list. Accepts both an array and a single
/// number for state written by older versions. An id that does not fit `u32`
/// is dropped: truncating it would name another connection.
fn parse_conn_ids(value: &Value) -> Vec<u32> {
    match value {
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| v.as_u64().and_then(|x| u32::try_from(x).ok()))
            .collect(),
        Value::Number(n) => n
            .as_u64()
            .and_then(|x| u32::try_from(x).ok())
            .map(|x| vec![x])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
#[path = "wallet_registry_test.rs"]
mod wallet_registry_test;
