use std::str::FromStr;
use worker::Env;

pub struct CloudflareConfig {
    pub max_content_length: usize,
    pub max_subscriptions_per_connection: usize,
    pub max_filter_items: usize,
    pub max_filters_per_req: usize,
    pub max_event_tags: usize,
    pub max_routing_keys_per_connection: usize,
    pub max_connections: usize,
    pub max_connections_per_ip: usize,
    pub max_connections_per_asn: usize,
    pub idle_timeout_seconds: usize,
    pub connection_sweep_seconds: usize,
    pub evict_min_idle_seconds: usize,
    pub max_unpinned_info_events: usize,
    pub info_ttl_seconds: u64,
    pub orphan_sweep_seconds: u64,
    pub info_sweep_seconds: u64,
    pub wallet_region: Option<String>,
    pub relay_secret: Option<String>,
    pub message_rate_limit_per_minute: u32,
    /// Variables whose value did not parse, so their default is in use.
    pub unparsed: Vec<&'static str>,
}

impl CloudflareConfig {
    pub fn from_env(env: &Env) -> Self {
        let read = |name: &str| env.var(name).ok().map(|v| v.to_string());
        let mut unparsed = Vec::new();
        crate::util::set_info_logs(is_on(read("LOG_INFO").as_deref()));
        Self {
            max_content_length: parse_var(&read, "EVENT_MAX_CONTENT_BYTES", 98_304, &mut unparsed),
            max_subscriptions_per_connection: parse_var(
                &read,
                "SUB_MAX_PER_CONN",
                100,
                &mut unparsed,
            ),
            max_filter_items: parse_var(&read, "SUB_MAX_FILTER_VALUES", 10, &mut unparsed),
            max_filters_per_req: parse_var(&read, "SUB_MAX_FILTERS", 10, &mut unparsed),
            max_event_tags: parse_var(&read, "EVENT_MAX_TAGS", 10, &mut unparsed),
            max_routing_keys_per_connection: parse_var(
                &read,
                "SUB_MAX_ROUTING_KEYS",
                1_000,
                &mut unparsed,
            ),
            max_connections: parse_var(&read, "CONN_MAX_TOTAL", 100, &mut unparsed),
            max_connections_per_ip: parse_var(&read, "CONN_MAX_PER_IP", 10, &mut unparsed),
            max_connections_per_asn: parse_var(&read, "CONN_MAX_PER_ASN", 20, &mut unparsed),
            idle_timeout_seconds: parse_var(&read, "CONN_IDLE_TIMEOUT_SECONDS", 120, &mut unparsed),
            connection_sweep_seconds: parse_var(&read, "CONN_SWEEP_SECONDS", 60, &mut unparsed),
            evict_min_idle_seconds: parse_var(
                &read,
                "CONN_EVICT_MIN_IDLE_SECONDS",
                10,
                &mut unparsed,
            ),
            max_unpinned_info_events: parse_var(
                &read,
                "WALLET_INFO_CACHE_MAX_UNPINNED",
                1_000,
                &mut unparsed,
            ),
            info_ttl_seconds: parse_var(
                &read,
                "WALLET_INFO_CACHE_TTL_SECONDS",
                2_592_000,
                &mut unparsed,
            ),
            orphan_sweep_seconds: parse_var(
                &read,
                "CONN_ORPHAN_SWEEP_SECONDS",
                3_600,
                &mut unparsed,
            ),
            info_sweep_seconds: parse_var(
                &read,
                "WALLET_INFO_CACHE_SWEEP_SECONDS",
                3_600,
                &mut unparsed,
            ),
            message_rate_limit_per_minute: parse_var(
                &read,
                "CONN_MAX_MESSAGES_PER_MINUTE",
                120,
                &mut unparsed,
            ),
            wallet_region: read("DO_REGION").filter(|s| !s.is_empty()),
            relay_secret: read("AUTH_RELAY_SECRET"),
            unparsed,
        }
    }
}

/// `LOG_INFO=1` or `true` turns info logs on; anything else leaves them off.
fn is_on(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true"))
}

/// The number in variable `name`, or `default` when it is unset or empty. A
/// value that does not parse also gives `default`, and `name` is added to
/// `unparsed` so the Durable Object can say so when it starts.
fn parse_var<T: FromStr>(
    read: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: T,
    unparsed: &mut Vec<&'static str>,
) -> T {
    match read(name) {
        Some(value) if !value.is_empty() => value.parse().unwrap_or_else(|_| {
            unparsed.push(name);
            default
        }),
        _ => default,
    }
}

#[cfg(test)]
#[path = "config_test.rs"]
mod config_test;
