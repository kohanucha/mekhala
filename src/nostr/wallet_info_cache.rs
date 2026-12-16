//! Cached wallet info events (`kind` 13194): what is stored, what is evicted
//! and what a NIP-09 deletion removes. See `docs/design/info-cache.md`.
use super::limits::MAX_INFO_EVENT_BYTES;
use super::wallet_registry::{delete_all, Storage};
use super::{Event, Filter, Limits, StorageError, Tag};
use crate::util::short;
use crate::{log_debug, log_error, log_info, log_warn};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// When the alarm last ran the info cache sweep, in Unix seconds.
const SWEEP_KEY: &str = "info_sweep_at";

/// How many `info:` entries one listing reads. Trimming keeps only a summary
/// of each, so memory stays at one page however large the cache is.
const INFO_LIST_PAGE_SIZE: usize = 128;

/// How many `conn:` states one pin listing reads. A state may hold up to
/// [`MAX_CONN_STATE_BYTES`](super::limits::MAX_CONN_STATE_BYTES), so a page stays near 2 MiB at most.
const CONN_LIST_PAGE_SIZE: usize = 32;

/// What became of an info event given to [`WalletInfoCache::cache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheOutcome {
    /// It is the author's cached event now, or already was.
    Current,
    /// A newer event of the author is cached. This one is out of date and
    /// must not reach subscribers.
    Superseded,
    /// Storage failed, so it was not saved.
    Failed,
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

/// The wallet info events the relay keeps: at most one per author, stored
/// under `info:<author>`, with `infoid:<event id>` naming the author.
///
/// An event is *pinned* while a stored subscription waits on its author
/// (ADR 0003). Pins come from `conn:<id>`, so the only thing the rest of the
/// relay has to say is that they may have changed ([`Self::forget_pins`]).
pub struct WalletInfoCache<S: Storage> {
    storage: Rc<S>,
    limits: Limits,
    /// Current Unix time, injected so expiry is testable.
    clock: fn() -> u64,
    /// Events read or written since the object woke, by author.
    events: HashMap<String, Event>,
    /// The author of each event in `events`, by event id.
    author_by_id: HashMap<String, String>,
    /// How many info events the cache holds, as of the last enumeration.
    /// `None` means "unknown": the next publish enumerates before trusting it.
    ///
    /// Only an in-memory hint — it exists so a publish does not have to list
    /// the whole cache to find out whether the cap is reached. Losing it (to
    /// hibernation) costs one enumeration; every trim reseeds it.
    count: Option<usize>,
    /// How many of `count` were pinned at the last enumeration. They sit
    /// outside the cap, so a publish trims only past `max + pinned`.
    pinned_count: usize,
    /// Authors pinned at the last enumeration; `None` until one has run since
    /// the object woke. Lets a read keep an expired but pinned event.
    pinned_authors: Option<HashSet<String>>,
}

impl<S: Storage> WalletInfoCache<S> {
    pub fn new(storage: Rc<S>, limits: Limits, clock: fn() -> u64) -> Self {
        Self {
            storage,
            limits,
            clock,
            events: HashMap::new(),
            author_by_id: HashMap::new(),
            count: None,
            pinned_count: 0,
            pinned_authors: None,
        }
    }

    /// Says that a new subscription may pin an author the last trim did not
    /// see, so an expired event is served until the next trim decides.
    pub fn forget_pins(&mut self) {
        self.pinned_authors = None;
    }

    /// Applies a kind `5` deletion to the info event of its author: by the ids
    /// in `e` tags and by an `a` tag that names it. Without `e` tags, a `k` tag
    /// names it too, and so does a deletion with none of the three.
    pub async fn apply_deletion(&mut self, deletion: &Event) {
        let author = &deletion.pubkey;
        let event_ids: Vec<&str> = deletion.tags.iter().filter_map(Tag::event_id).collect();
        let kinds: Vec<u64> = deletion.tags.iter().filter_map(Tag::kind_value).collect();
        let addresses: Vec<&str> = deletion.tags.iter().filter_map(Tag::address).collect();

        let info_address = format!("13194:{author}");
        let named_by_address = addresses
            .iter()
            .any(|address| address.trim_end_matches(':') == info_address);
        // Next to `e` tags, `k` only says which kinds the ids have.
        let named_without_id = event_ids.is_empty()
            && (kinds.contains(&13194) || (kinds.is_empty() && addresses.is_empty()));
        if named_by_address || named_without_id {
            // NIP-09: only versions up to the deletion's `created_at`, so a
            // replayed old deletion cannot remove a later info event.
            let cached = self.get(author).await;
            if cached.is_some_and(|info| info.created_at <= deletion.created_at) {
                log_info!("info deleted for author: pk={}", short(author, 8));
                self.delete(author).await;
            }
        }

        for event_id in event_ids {
            if self.delete_by_id(event_id, author).await {
                log_info!(
                    "info deleted by e-tag: pk={} event_id={}",
                    short(author, 8),
                    short(event_id, 8)
                );
            }
        }
    }

    /// The alarm's work: trims the cache when `interval` seconds have passed
    /// since the last sweep, or on every call when it is 0.
    pub async fn sweep(&mut self, interval: u64) {
        if !self.sweep_due(interval).await {
            return;
        }
        self.trim().await;
        // Recorded even after a failed listing: the cap is also enforced on
        // publish, so a retry one interval later only delays expiry.
        self.record_sweep(interval).await;
    }

    /// Keeps `event` in memory in place of its author's previous one.
    fn remember(&mut self, event: Event) {
        self.forget(&event.pubkey);
        self.author_by_id
            .insert(event.id.clone(), event.pubkey.clone());
        self.events.insert(event.pubkey.clone(), event);
    }

    /// Drops the event of `pubkey` from memory and returns it.
    fn forget(&mut self, pubkey: &str) -> Option<Event> {
        let event = self.events.remove(pubkey)?;
        self.author_by_id.remove(&event.id);
        Some(event)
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
    ///
    /// The storage error of a failure goes to the log only.
    pub async fn cache(&mut self, event: Event) -> CacheOutcome {
        log_debug!("persist info: pk={}", short(&event.pubkey, 8));

        // The author has at most one info event. A republish must drop the
        // previous event's reverse mapping; after hibernation only storage
        // knows the previous event.
        let previous = match self.events.get(&event.pubkey).cloned() {
            Some(previous) => Some(previous),
            None => match self.read_event(&format!("info:{}", event.pubkey)).await {
                Ok(previous) => previous,
                Err(e) => {
                    // Without the previous event, an older one could replace it.
                    log_error!("info not cached, previous unreadable: {}", e);
                    return CacheOutcome::Failed;
                }
            },
        };

        if let Some(previous) = previous.as_ref().filter(|old| !replaces(&event, old)) {
            log_debug!("info ignored: not newer than the cached event");
            return if previous.id == event.id {
                CacheOutcome::Current
            } else {
                CacheOutcome::Superseded
            };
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
            return CacheOutcome::Failed;
        }
        if let Some(previous) = &previous {
            self.storage
                .delete_batch(vec![format!("infoid:{}", previous.id)])
                .await;
        }

        // A republish replaces this author's entry; only a first publish adds
        // one. Counting it now keeps the hint honest without a second read.
        if previous.is_none() {
            self.add_to_count();
        }
        self.remember(event);

        // Bounded cache: whoever publishes decides how many keys exist, so the
        // cap is enforced here rather than only on the sweep. The hint keeps
        // the common case (cache not yet full) free of enumeration; an unknown
        // hint enumerates once.
        let max = self.limits.max_unpinned_info_events;
        let limit = max.saturating_add(self.pinned_count);
        if max > 0 && self.count.is_none_or(|count| count > limit) {
            self.trim().await;
        }
        CacheOutcome::Current
    }

    /// Records that one more info event is cached, when the count is known.
    fn add_to_count(&mut self) {
        if let Some(count) = self.count.as_mut() {
            *count = count.saturating_add(1);
        }
    }

    /// Records that `removed` info events are no longer cached. A hint that is
    /// too high only forces an extra enumeration; one that is too low would
    /// stop enforcing the cap, so an unknown count stays unknown.
    fn take_from_count(&mut self, removed: usize) {
        if let Some(count) = self.count.as_mut() {
            *count = count.saturating_sub(removed);
        }
    }

    /// Cached wallet-service info event authored by `pubkey`. Reads the
    /// in-memory events first, then `info:<pubkey>`; nothing else resolves.
    ///
    /// An expired event is treated as absent and removed: serving it would
    /// keep advertising a wallet that may no longer exist. A pinned one is
    /// served, since a subscription still waits on that wallet. After a wake,
    /// or a `REQ` that names a pubkey, the pins are unknown, so the event is
    /// served and the next trim decides.
    pub async fn get(&mut self, pubkey: &str) -> Option<Event> {
        let event = self.load(pubkey).await?;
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
            self.prune(vec![InfoSummary::from(&event)]).await;
            return None;
        }
        Some(event)
    }

    /// One pass over the cached info events: drop unreadable values, oversized
    /// events and expired unpinned events, then evict the oldest unpinned
    /// events beyond the cap. Pinned events are kept whatever their age.
    ///
    /// Eviction frees a tenth of the cap at a time, so a burst of publishes
    /// pays for one enumeration per eviction rather than one per publish.
    async fn trim(&mut self) -> usize {
        let ttl = self.limits.info_ttl_seconds;
        let max = self.limits.max_unpinned_info_events;
        if ttl == 0 && max == 0 {
            return 0;
        }

        let cached = match self.collect_cached().await {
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
            delete_all(&*self.storage, &cached.malformed).await;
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
            self.prune(drop).await;
        }

        // The enumeration above is the ground truth: reseed the hint from it
        // *after* pruning, so the evictions are not subtracted twice.
        self.count = Some(keep.len().saturating_add(pinned_kept));
        self.pinned_count = pinned_kept;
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
    async fn collect_cached(&self) -> Result<CachedInfo, StorageError> {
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
    async fn prune(&mut self, events: Vec<InfoSummary>) {
        if events.is_empty() {
            return;
        }

        let mut keys = Vec::with_capacity(events.len().saturating_mul(2));
        for event in &events {
            keys.push(format!("info:{}", event.pubkey));
            keys.push(format!("infoid:{}", event.id));
        }

        delete_all(&*self.storage, &keys).await;
        self.take_from_count(events.len());
        for event in &events {
            self.forget(&event.pubkey);
        }
    }

    /// Whether the alarm's info cache sweep is due: always when `interval`
    /// is 0, otherwise once `interval` seconds have passed since the last one.
    /// The sweep lists every `info:` and `conn:` key, so it must not run on
    /// every alarm. A failed read skips it; the next alarm asks again.
    async fn sweep_due(&self, interval: u64) -> bool {
        if interval == 0 {
            return true;
        }
        match self.storage.get(SWEEP_KEY).await {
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
    async fn record_sweep(&self, interval: u64) {
        if interval == 0 {
            return;
        }
        let now = (self.clock)();
        let entries = HashMap::from([(SWEEP_KEY.to_string(), Value::from(now))]);
        if let Err(e) = self.storage.put_batch(entries).await {
            log_error!("info cache sweep time not saved: {}", e);
        }
    }

    /// Loads the cached event for `pubkey` without applying the time to live.
    async fn load(&mut self, pubkey: &str) -> Option<Event> {
        if let Some(event) = self.events.get(pubkey).cloned() {
            return Some(event);
        }

        let event = match self.read_event(&format!("info:{pubkey}")).await {
            Ok(event) => event?,
            Err(e) => {
                log_error!("info read failed: pk={}: {}", short(pubkey, 8), e);
                return None;
            }
        };
        log_debug!("info restored from storage: pk={}", short(pubkey, 8));
        self.remember(event.clone());
        Some(event)
    }

    /// The info event stored under `key`; `Ok(None)` when there is none or it
    /// does not parse.
    async fn read_event(&self, key: &str) -> Result<Option<Event>, StorageError> {
        let value = self.storage.get(key).await?;
        Ok(value.and_then(|value| serde_json::from_value::<Event>(value).ok()))
    }

    /// Removes the cached info event authored by `pubkey` from memory and
    /// storage, together with the event's `infoid:` reverse mapping. The event
    /// is read from storage when the in-memory copy was lost to hibernation.
    async fn delete(&mut self, pubkey: &str) {
        let removed = self.forget(pubkey);

        let stored_event = match removed {
            Some(event) => Some(event),
            None => self
                .read_event(&format!("info:{pubkey}"))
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
                self.take_from_count(1);
                if let Some(pinned) = self.pinned_authors.as_mut() {
                    if pinned.remove(pubkey) {
                        self.pinned_count = self.pinned_count.saturating_sub(1);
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
    /// Reads the in-memory events first and falls back to the persisted
    /// `infoid:` key, so the lookup works after hibernation.
    async fn author_of(&self, event_id: &str) -> Option<String> {
        if let Some(pubkey) = self.author_by_id.get(event_id).cloned() {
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
    async fn delete_by_id(&mut self, event_id: &str, author: &str) -> bool {
        let Some(info_pk) = self.author_of(event_id).await else {
            return false;
        };
        if info_pk != author {
            log_debug!("info delete by e-tag denied: author mismatch");
            return false;
        }
        match self.get(&info_pk).await {
            Some(event) if event.id == event_id => {
                self.delete(&info_pk).await;
                true
            }
            Some(_) => {
                log_debug!("info delete by e-tag ignored: superseded event id");
                false
            }
            None => false,
        }
    }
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

#[cfg(test)]
#[path = "wallet_info_cache_test.rs"]
mod wallet_info_cache_test;
