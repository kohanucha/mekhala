use crate::log_debug;
use crate::log_error;
use crate::log_info;
use crate::log_warn;
use crate::nostr::limits::{MAX_CONN_STATE_BYTES, MAX_DELIVERIES_PER_CONNECTION};
use crate::nostr::quota_budget::QuotaBudget;
use crate::nostr::wallet_info_cache::WalletInfoCache;
use crate::nostr::{Event, Filter, Limits, StorageError};
use crate::util::short;
use async_trait::async_trait;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Most entries one storage call may carry: Durable Object `put`, `get` and
/// `delete` take at most 128 keys at a time.
pub const MAX_STORAGE_BATCH: usize = 128;

/// Most orphaned connections one sweep removes; the next alarm continues.
pub(crate) const ORPHAN_SWEEP_LIMIT: usize = 128;

/// How many `conn:` states one orphan listing reads.
const ORPHAN_LIST_PAGE_SIZE: usize = 128;

/// When the orphan sweep last finished a full pass, in Unix seconds.
const ORPHAN_SWEEP_KEY: &str = "orphan_sweep_at";

/// Persistence boundary of the registry: a key/value store backed by Durable
/// Object storage in production (see `cloudflare`) and `MockStorage` in
/// tests. Keys follow the `conn:<id>`, `pk:<pubkey>`, `eid:<event id>`,
/// `etag:<event id>` and `info:<pubkey>` conventions.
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
    /// Removes up to [`MAX_STORAGE_BATCH`] keys in one call. A caller that can
    /// go on without the deletion uses [`delete_all`].
    async fn delete_batch(&self, keys: Vec<String>) -> Result<(), StorageError>;
    /// Up to `limit` entries whose key starts with `prefix`, in key order,
    /// beginning after `start_after` when given.
    ///
    /// Used to bound the info cache, which cannot be sized without an
    /// enumeration (the number of cached wallets is not tracked anywhere that
    /// survives hibernation). Callers page through so that memory does not
    /// grow with the number of entries.
    ///
    /// `Err` when the listing failed: callers must not read that as "no keys".
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Value)>, StorageError>;
}

type SubKey = (String, Vec<Filter>);
/// Names one distinct subscription in the routing indexes, so they hold a
/// number per key instead of a copy of every filter of the `REQ`.
type SubHandle = u64;

/// A subscription and the connections that hold it.
struct Subscription {
    key: SubKey,
    conns: Vec<u32>,
}

/// A purely synchronous index for subscriptions.
struct WalletIndex {
    subscriptions: HashMap<SubHandle, Subscription>,
    handles: HashMap<SubKey, SubHandle>,
    next_handle: SubHandle,
    pk_index: HashMap<String, HashSet<SubHandle>>,
    id_index: HashMap<String, HashSet<SubHandle>>,
    e_index: HashMap<String, HashSet<SubHandle>>,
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
                self.pk_index.entry(pk).or_default().insert(handle);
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
                remove_from_index(&mut self.pk_index, &pk, handle);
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
            if let Some(subs) = self.pk_index.get(&pk) {
                self.collect_matches(subs, event, &mut sub_to_conns);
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

    /// JSON to store under `conn:<id>`; `None` without subscriptions.
    fn save(&self, conn_id: u32) -> Option<Value> {
        let subscriptions = self.get_subscriptions(conn_id);
        if subscriptions.is_empty() {
            return None;
        }

        Some(conn_state(&subscriptions))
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
/// subscriptions survive Durable Object hibernation, and owns the
/// [`WalletInfoCache`], whose pins its subscriptions decide.
pub struct WalletRegistry<S: Storage> {
    storage: Rc<S>,
    index: WalletIndex,
    limits: Limits,
    /// Current Unix time, injected so the sweeps are testable.
    clock: fn() -> u64,
    /// Cached wallet info events.
    pub info: WalletInfoCache<S>,
    /// Rows each client may write per day, shared with `info`.
    pub budget: Rc<QuotaBudget<S>>,
}

impl<S: Storage> WalletRegistry<S> {
    /// Creates a registry over the given storage with relay limits applied
    /// (max subscriptions per connection). `clock` returns Unix time and is
    /// used for the sweeps; production passes
    /// [`crate::util::now`](crate::util::now), tests pass `test_now`.
    pub fn new(storage: S, limits: Limits, clock: fn() -> u64) -> Self {
        let storage = Rc::new(storage);
        let budget = Rc::new(QuotaBudget::new(Rc::clone(&storage), limits, clock));
        Self {
            info: WalletInfoCache::new(Rc::clone(&storage), Rc::clone(&budget), limits, clock),
            budget,
            storage,
            index: WalletIndex::new(),
            limits,
            clock,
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
    /// used. [`RelayError::RateLimited`](crate::nostr::RelayError::RateLimited)
    /// when the client's daily quota share is spent.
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

        // `conn:` and each new key, twice: the rows a later `CLOSE` or
        // disconnect writes are paid for here, so cleaning up is never refused.
        let new_rows = after.difference(&before).count().saturating_add(1);
        let rows = u64::try_from(new_rows).unwrap_or(u64::MAX);
        self.budget.charge_writes(rows.saturating_mul(2)).await?;

        // Every key of this `REQ`, not only the new ones: sending the same
        // `REQ` again restores a membership that was lost.
        let mut req_keys: Vec<String> = filter_keys(&filters).into_iter().collect();
        req_keys.sort_unstable();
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
        Ok(())
    }

    /// Removes a subscription and re-persists the connection state; never
    /// fails (persistence problems are logged).
    ///
    /// Also drops the connection from any `pk:`/`eid:`/`etag:` key that no
    /// remaining subscription references.
    ///
    /// Loads the connection itself, since after hibernation only `conn:<id>`
    /// knows the subscription. If it cannot be read nothing changes.
    pub async fn unsubscribe(&mut self, conn_id: u32, sub_id: String) {
        if let Err(e) = self.load(conn_id).await {
            log_error!("unsubscribe load failed: conn={}: {}", conn_id, e);
            return;
        }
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
    /// routing indexes (pubkey, event ID, `#e`), returning the connection and
    /// subscription id of each delivery, at most
    /// [`MAX_DELIVERIES_PER_CONNECTION`] per connection. Loading connections
    /// from storage may also prune stale index entries.
    pub async fn match_event(&mut self, event: &Event) -> Vec<(u32, String)> {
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
        self.load_indexed(&keys).await;

        let mut deliveries: Vec<(u32, String)> = self
            .index
            .match_event(event)
            .flat_map(|(sub_id, conns)| conns.into_iter().map(move |id| (id, sub_id.clone())))
            .collect();
        // Sorted, so the same subscriptions are served every time.
        deliveries.sort_unstable();
        let matched = deliveries.len();
        let mut per_conn: HashMap<u32, usize> = HashMap::new();
        deliveries.retain(|(id, _)| {
            let count = per_conn.entry(*id).or_default();
            *count += 1;
            *count <= MAX_DELIVERIES_PER_CONNECTION
        });
        log_debug!(
            "event id={}: {} of {} matching subscriptions served",
            short(&event.id, 8),
            deliveries.len(),
            matched
        );
        deliveries
    }

    /// Restores the connection's subscriptions from storage into the live
    /// index. The cached info event is read lazily from `info:<pubkey>`, never
    /// from the connection snapshot.
    ///
    /// # Errors
    ///
    /// When `conn:<id>` could not be read; the connection may still have
    /// subscriptions.
    pub async fn load(&mut self, conn_id: u32) -> Result<(), StorageError> {
        if self.index.sub_count(conn_id) > 0 {
            return Ok(());
        }
        let key = format!("conn:{conn_id}");
        match self.storage.get(&key).await? {
            Some(data) => self.restore_conn(conn_id, &data),
            None => log_debug!("load: conn={} not found in storage", conn_id),
        }
        Ok(())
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

    /// The connection's subscriptions in memory: exact once its state is
    /// loaded, as a `REQ` or `CLOSE` does.
    pub fn subscription_count(&self, conn_id: u32) -> usize {
        self.index.sub_count(conn_id)
    }

    /// Whether a subscription of the connection matches `event`. `false` when
    /// its stored state cannot be read.
    pub async fn receives(&mut self, conn_id: u32, event: &Event) -> bool {
        if let Err(e) = self.load(conn_id).await {
            log_error!("load failed: conn={}: {}", conn_id, e);
            return false;
        }
        let subscriptions = self.index.get_subscriptions(conn_id);
        subscriptions.values().flatten().any(|f| f.matches(event))
    }

    fn restore_conn(&mut self, conn_id: u32, data: &Value) {
        self.index.restore(conn_id, data);
        let count = self.index.sub_count(conn_id);
        log_info!("restored conn={} with {} subscriptions", conn_id, count);
    }

    /// Loads every connection listed under the persisted routing keys
    /// (`pk:`, `eid:`, `etag:`) into the live index. Reads the keys in one
    /// batch and the connections not yet in memory in another.
    ///
    /// An id whose `conn:` is confirmed missing is pruned from the keys. An id
    /// whose `conn:` could not be read is left alone: pruning it would cut a
    /// live connection off from every later event.
    async fn load_indexed(&mut self, keys: &[String]) {
        let lists: Vec<(String, Vec<u32>)> = match self.get_all(keys).await {
            Ok(stored) => stored
                .into_iter()
                .map(|(key, value)| (key, parse_conn_ids(&value)))
                .collect(),
            Err(e) => {
                log_error!("routing key read failed: {}", e);
                return;
            }
        };

        let mut missing: Vec<u32> = lists
            .iter()
            .flat_map(|(_, ids)| ids.iter().copied())
            .filter(|id| self.index.sub_count(*id) == 0)
            .collect();
        missing.sort_unstable();
        missing.dedup();
        let gone = match self.restore_conns(&missing).await {
            Ok(gone) => gone,
            Err(e) => {
                log_error!("connection state read failed: {}", e);
                HashSet::new()
            }
        };

        let mut emptied = Vec::new();
        let mut pruned = HashMap::new();
        for (key, ids) in lists {
            let kept: Vec<u32> = ids
                .iter()
                .copied()
                .filter(|id| !gone.contains(id))
                .collect();
            if kept.is_empty() {
                log_debug!("stale index cleaned: key={}", short(&key, 24));
                emptied.push(key);
            } else if kept.len() < ids.len() {
                pruned.insert(key, serde_json::json!(kept));
            }
        }
        delete_all(&*self.storage, &emptied).await;
        if let Err(e) = self.put_all(pruned).await {
            log_error!("stale index prune failed: {}", e);
        }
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
    ///
    /// Loads the connection itself, since only `conn:<id>` names those keys
    /// after hibernation. If it cannot be read nothing is removed and this
    /// returns `false`: the orphan sweep tries again later.
    pub async fn on_terminate(&mut self, id: u32) -> bool {
        if let Err(e) = self.load(id).await {
            log_error!("terminate: conn={} unreadable, state kept: {}", id, e);
            return false;
        }
        let keys = referenced_keys(&self.index.get_subscriptions(id));

        self.index.disconnect(id);

        let keys: Vec<String> = keys.into_iter().collect();
        self.remove_conn_from_keys(&keys, id).await;

        log_debug!("deleted conn state: conn={}", id);
        delete_all(&*self.storage, &[format!("conn:{id}")]).await;
        true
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
            complete &= self.on_terminate(id).await;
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
                .list_page("conn:", start_after.as_deref(), ORPHAN_LIST_PAGE_SIZE)
                .await?;
            let Some((last_key, _)) = page.last() else {
                return Ok(orphans);
            };
            let next = last_key.clone();
            let full = page.len() == ORPHAN_LIST_PAGE_SIZE;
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

    /// Saves `conn:<id>` and adds the connection to `keys`, in one atomic write.
    ///
    /// Only the keys of the change are read, and of those only the ones that do
    /// not list the connection yet are written (see ADR 0002): each row written
    /// counts against the daily quota.
    async fn sync(&self, conn_id: u32, keys: &[String]) -> Result<(), StorageError> {
        let Some(state) = self.index.save(conn_id) else {
            delete_all(&*self.storage, &[format!("conn:{conn_id}")]).await;
            return Ok(());
        };
        // A failed read must not count as "no other connection": writing this
        // one alone would drop every other member of the key.
        let mut stored = self.get_all(keys).await?;
        let mut entries = HashMap::from([(format!("conn:{conn_id}"), state)]);
        for key in keys.iter().cloned() {
            let mut ids = parse_conn_ids(&stored.remove(&key).unwrap_or(Value::Null));
            if !ids.contains(&conn_id) {
                ids.push(conn_id);
                entries.insert(key, serde_json::json!(ids));
            }
        }
        self.put_all(entries).await
    }

    /// Rewrites only `conn:<id>` from the live index, deleting it when the
    /// connection has no subscription left.
    async fn save_conn_state(&self, conn_id: u32) {
        let key = format!("conn:{conn_id}");
        match self.index.save(conn_id) {
            Some(state) => {
                let entries = HashMap::from([(key, state)]);
                if let Err(e) = self.storage.put_batch(entries).await {
                    log_error!("conn state restore failed: conn={}: {}", conn_id, e);
                }
            }
            None => delete_all(&*self.storage, &[key]).await,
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
        delete_all(&*self.storage, &emptied).await;
        if let Err(e) = self.put_all(kept).await {
            log_error!("routing index update failed: conn={}: {}", conn_id, e);
        }
    }
}

/// Deletes `keys` in calls of at most [`MAX_STORAGE_BATCH`], all started
/// together. Best-effort: a failure is only logged.
pub(super) async fn delete_all<S: Storage>(storage: &S, keys: &[String]) {
    let deletes = keys
        .chunks(MAX_STORAGE_BATCH)
        .map(|chunk| storage.delete_batch(chunk.to_vec()));
    for result in futures::future::join_all(deletes).await {
        if let Err(e) = result {
            log_warn!("{} keys not all deleted: {}", keys.len(), e);
        }
    }
}

/// The stored form of a connection's subscriptions (`conn:<id>`).
fn conn_state(subscriptions: &HashMap<String, Vec<Filter>>) -> Value {
    serde_json::json!({ "subscriptions": subscriptions })
}

/// Decodes a persisted connection list; any value but an array is empty. An
/// id that does not fit `u32` is dropped: truncating it would name another
/// connection.
fn parse_conn_ids(value: &Value) -> Vec<u32> {
    match value {
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| v.as_u64().and_then(|x| u32::try_from(x).ok()))
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
#[path = "wallet_registry_test.rs"]
mod wallet_registry_test;
