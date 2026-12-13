use super::*;

#[test]
fn test_limits_default() {
    let limits = Limits::default();
    assert_eq!(limits.max_content_length, 98_304);
    assert_eq!(limits.max_subscriptions_per_connection, 100);
}

/// The default content ceiling must cover the largest NIP-44 v2 payload
/// (87,472 base64 characters) or wallets cannot publish big responses.
#[test]
fn test_default_content_limit_covers_nip44_payload() {
    let limits = Limits::default();
    assert!(limits.max_content_length >= 87_472);
}

#[test]
fn test_limits_new() {
    let limits = Limits::new(16384, 50);
    assert_eq!(limits.max_content_length, 16384);
    assert_eq!(limits.max_subscriptions_per_connection, 50);
}

#[test]
fn test_limits_default_key_and_tag_ceilings() {
    let limits = Limits::default();
    assert_eq!(limits.max_filter_items, 10);
    assert_eq!(limits.max_filters_per_req, 10);
    assert_eq!(limits.max_event_tags, 10);
    assert_eq!(limits.max_routing_keys_per_connection, 1_000);
}

#[test]
fn test_limits_new_keeps_key_and_tag_defaults() {
    let limits = Limits::new(16384, 50);
    let defaults = Limits::default();
    assert_eq!(limits.max_filter_items, defaults.max_filter_items);
    assert_eq!(limits.max_event_tags, defaults.max_event_tags);
    assert_eq!(
        limits.max_routing_keys_per_connection,
        defaults.max_routing_keys_per_connection
    );
}

#[test]
fn test_limits_default_info_cache_bounds() {
    let limits = Limits::default();
    assert_eq!(limits.max_unpinned_info_events, 1_000);
    assert_eq!(limits.info_ttl_seconds, 2_592_000, "30 days");
}

#[test]
fn test_limits_new_keeps_info_cache_bounds() {
    let limits = Limits::new(16384, 50);
    let defaults = Limits::default();
    assert_eq!(
        limits.max_unpinned_info_events,
        defaults.max_unpinned_info_events
    );
    assert_eq!(limits.info_ttl_seconds, defaults.info_ttl_seconds);
}
