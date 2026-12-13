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
