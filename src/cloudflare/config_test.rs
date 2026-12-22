use super::*;

/// Parses `value` as variable `X`; returns the result and
/// the names recorded as unparsed.
fn parse<T: FromStr>(value: Option<&str>, default: T) -> (T, Vec<&'static str>) {
    let read = |_: &str| value.map(str::to_string);
    let mut unparsed = Vec::new();
    let result = parse_var(&read, "X", default, &mut unparsed);
    (result, unparsed)
}

#[test]
fn test_unset_uses_default() {
    assert_eq!(parse::<usize>(None, 42), (42, vec![]));
}

#[test]
fn test_valid_value_is_used() {
    assert_eq!(parse::<usize>(Some("100"), 42), (100, vec![]));
}

#[test]
fn test_zero_is_kept() {
    assert_eq!(parse::<usize>(Some("0"), 42), (0, vec![]));
    assert_eq!(parse::<u32>(Some("0"), 42), (0, vec![]));
}

#[test]
fn test_empty_uses_default_without_a_warning() {
    assert_eq!(parse::<usize>(Some(""), 42), (42, vec![]));
}

/// A typo such as `1O` must not pass as the default without a word.
#[test]
fn test_unparsable_value_uses_default_and_is_recorded() {
    assert_eq!(parse::<usize>(Some("1O"), 42), (42, vec!["X"]));
    assert_eq!(parse::<u32>(Some("ten"), 42), (42, vec!["X"]));
    assert_eq!(parse::<u64>(Some("-1"), 42), (42, vec!["X"]));
}

#[test]
fn test_u64_beyond_u32_is_kept() {
    assert_eq!(
        parse::<u64>(Some("5000000000"), 42),
        (5_000_000_000, vec![])
    );
}

#[test]
fn test_log_info_is_off_unless_set_on() {
    assert!(!is_on(None));
    assert!(!is_on(Some("")));
    assert!(!is_on(Some("0")));
    assert!(!is_on(Some("yes")));
    assert!(is_on(Some("1")));
    assert!(is_on(Some("true")));
}

/// One place holds the defaults: an unset variable keeps `Limits::default`.
#[test]
fn test_unset_limits_are_the_engine_defaults() {
    let mut unparsed = Vec::new();
    let limits = read_limits(&|_: &str| None, &mut unparsed);
    assert_eq!(format!("{limits:?}"), format!("{:?}", Limits::default()));
    assert_eq!(unparsed, Vec::<&str>::new());
}

#[test]
fn test_each_limit_reads_its_own_variable() {
    let read = |name: &str| match name {
        "EVENT_MAX_CONTENT_BYTES" => Some("1".to_string()),
        "SUB_MAX_PER_CONN" => Some("2".to_string()),
        "SUB_MAX_FILTER_VALUES" => Some("3".to_string()),
        "SUB_MAX_FILTERS" => Some("4".to_string()),
        "EVENT_MAX_TAGS" => Some("5".to_string()),
        "SUB_MAX_ROUTING_KEYS" => Some("6".to_string()),
        "WALLET_INFO_CACHE_MAX_UNPINNED" => Some("7".to_string()),
        "WALLET_INFO_CACHE_TTL_SECONDS" => Some("8".to_string()),
        _ => None,
    };
    let mut unparsed = Vec::new();
    let l = read_limits(&read, &mut unparsed);
    assert_eq!(
        (
            l.max_content_length,
            l.max_subscriptions_per_connection,
            l.max_filter_items,
            l.max_filters_per_req,
            l.max_event_tags,
            l.max_routing_keys_per_connection,
            l.max_unpinned_info_events,
            l.info_ttl_seconds,
        ),
        (1, 2, 3, 4, 5, 6, 7, 8)
    );
}
