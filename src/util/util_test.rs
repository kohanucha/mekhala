use super::*;

#[test]
fn test_short_no_truncation() {
    assert_eq!(short("hello", 10), "hello");
}

#[test]
fn test_short_exact() {
    assert_eq!(short("hello", 5), "hello");
}

#[test]
fn test_short_truncation() {
    assert_eq!(short("hello world", 5), "hello");
}

#[test]
fn test_short_empty() {
    assert_eq!(short("", 5), "");
}

#[test]
fn test_short_zero_len() {
    assert_eq!(short("a", 0), "");
}

#[test]
fn test_short_multibyte_boundary() {
    // Cutting inside a multi-byte char must snap down, never panic.
    assert_eq!(short("éclair", 1), "");
    assert_eq!(short("éclair", 3), "éc");
    assert_eq!(short("日本語", 4), "日");
    assert_eq!(short("日本語", 8), "日本");
}

#[test]
fn test_now_returns_nonzero() {
    let t = now();
    assert!(
        t > 1_700_000_000,
        "now() should return recent unix timestamp"
    );
}

#[test]
fn test_info_logs_switch() {
    set_info_logs(false);
    assert!(!info_logs());
    set_info_logs(true); // back to the unit test default
    assert!(info_logs());
}
