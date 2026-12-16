/// Longest subscription id accepted in a `REQ`. Ids are kept in memory and in
/// the persisted connection snapshot, so they need a ceiling.
pub const MAX_SUB_ID_LENGTH: usize = 128;

/// Largest stored state of one connection (`conn:<id>`, every subscription
/// with its filters). A real NWC client needs a few hundred bytes; without a
/// ceiling the snapshot could pass the 2 MB Durable Object value limit, and
/// every save after that would fail.
pub const MAX_CONN_STATE_BYTES: usize = 65_536;

/// Largest kind 13194 info event accepted, measured as stored JSON. A real one
/// is a method list and two short tags, well under 1 KiB. Anyone may publish
/// one, so this keeps the whole cache small: 1,000 events stay under 4 MiB.
pub const MAX_INFO_EVENT_BYTES: usize = 4_096;

/// Most subscriptions of one connection that receive the same event. Each
/// delivery is a full copy on the wire, so one 96 KiB event matching every
/// allowed subscription would pass the Durable Object's 128 MB of memory.
pub const MAX_DELIVERIES_PER_CONNECTION: usize = 10;

/// Relay-enforced ceilings, parsed from environment configuration (see
/// `CloudflareConfig`).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Maximum serialized `content` length in bytes accepted per event.
    pub max_content_length: usize,
    /// Maximum number of subscriptions a single connection may hold.
    pub max_subscriptions_per_connection: usize,
    /// Maximum number of values in one filter field (`ids`, `authors`,
    /// `kinds`, `#p`, `#e`).
    pub max_filter_items: usize,
    /// Maximum number of filters in one `REQ`. Each filter is kept in memory
    /// and in the connection snapshot, so the count needs its own ceiling.
    pub max_filters_per_req: usize,
    /// Maximum number of tags accepted on one event.
    pub max_event_tags: usize,
    /// Maximum number of routing keys (`pk:`, `eid:`, `etag:`) one
    /// connection may reference across all of its subscriptions.
    ///
    /// Every key is held in memory and read again when the connection closes
    /// (`on_terminate`), so without this bound a few `REQ`s could ask for tens
    /// of thousands.
    pub max_routing_keys_per_connection: usize,
    /// Maximum number of unpinned wallet-service info events kept in the
    /// cache (`info:` family). Each one also carries an `infoid:` reverse
    /// mapping. `0` disables the cap.
    ///
    /// An event is pinned while a stored subscription waits on its author
    /// (see `docs/design/info-cache.md`); pinned events are bounded by the
    /// subscription limits instead, one per subscription.
    pub max_unpinned_info_events: usize,
    /// How long an unpinned cached info event is served before it is treated
    /// as absent and deleted. `0` disables expiry.
    pub info_ttl_seconds: u64,
}

impl Limits {
    /// Explicit construction of the two original ceilings; the key/tag
    /// ceilings keep their defaults.
    pub fn new(max_content_length: usize, max_subscriptions_per_connection: usize) -> Self {
        Self {
            max_content_length,
            max_subscriptions_per_connection,
            ..Self::default()
        }
    }
}

impl Default for Limits {
    /// Conservative defaults used when no configuration is provided (96 KiB
    /// content, 100 subscriptions per connection, 10 values per filter field,
    /// 10 filters per `REQ`, 10 tags per event, 1000 routing keys per connection, 1000 cached info
    /// events kept for 30 days). The content ceiling covers the largest
    /// NIP-44 payload (87,472 base64 characters) with room for the JSON
    /// envelope while staying inside the 128 KiB WebSocket message cap.
    fn default() -> Self {
        Self {
            max_content_length: 98_304,
            max_subscriptions_per_connection: 100,
            max_filter_items: 10,
            max_filters_per_req: 10,
            max_event_tags: 10,
            max_routing_keys_per_connection: 1_000,
            max_unpinned_info_events: 1_000,
            info_ttl_seconds: 2_592_000,
        }
    }
}

#[cfg(test)]
#[path = "limits_test.rs"]
mod limits_test;
