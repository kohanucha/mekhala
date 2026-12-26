use super::*;

fn attachment(id: u32, ip_tag: Option<&str>, asn: Option<u32>) -> Attachment {
    Attachment {
        id,
        ip_tag: ip_tag.map(str::to_string),
        asn,
        last_seen: 1_000,
        unsaved: 0,
        subscriptions: 0,
    }
}

fn limits(total: usize, per_ip: usize, per_asn: usize) -> AdmissionLimits {
    AdmissionLimits {
        total,
        per_ip,
        per_asn,
    }
}

#[test]
fn test_new_registry_empty() {
    let reg = ConnectionRegistry::new();
    assert!(reg.connections.is_empty());
}

#[test]
fn test_attachment_round_trips_through_json() {
    let original = attachment(3, Some("abc123"), Some(64512));
    let encoded = serde_json::to_value(&original).expect("serialize");
    let decoded: Attachment = serde_json::from_value(encoded).expect("deserialize");
    assert_eq!(decoded, original);
}

#[test]
fn test_attachment_omits_missing_identity() {
    let encoded = serde_json::to_value(attachment(1, None, None)).expect("serialize");
    let object = encoded.as_object().expect("object");
    assert!(!object.contains_key("ip_tag"));
    assert!(!object.contains_key("asn"));
}

#[test]
fn test_admit_accepts_under_every_cap() {
    let existing = vec![attachment(1, Some("ip-a"), Some(1))];
    let candidate = attachment(2, Some("ip-b"), Some(2));
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(10, 2, 2)),
        Admission::Accept
    );
}

#[test]
fn test_admit_rejects_when_address_is_at_capacity() {
    let existing = vec![
        attachment(1, Some("ip-a"), Some(1)),
        attachment(2, Some("ip-a"), Some(1)),
    ];
    let candidate = attachment(3, Some("ip-a"), Some(1));
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(10, 2, 10)),
        Admission::IpAtCapacity
    );
}

#[test]
fn test_admit_counts_only_the_matching_address() {
    let existing = vec![
        attachment(1, Some("ip-a"), Some(1)),
        attachment(2, Some("ip-b"), Some(1)),
    ];
    let candidate = attachment(3, Some("ip-b"), Some(1));
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(10, 2, 10)),
        Admission::Accept
    );
}

#[test]
fn test_admit_rejects_when_network_is_at_capacity() {
    let existing = vec![
        attachment(1, Some("ip-a"), Some(64512)),
        attachment(2, Some("ip-b"), Some(64512)),
    ];
    let candidate = attachment(3, Some("ip-c"), Some(64512));
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(10, 10, 2)),
        Admission::AsnAtCapacity
    );
}

#[test]
fn test_admit_checks_the_network_before_the_address() {
    // A full address may close one of its own connections to get in; closing
    // ones count for the network, which is what stops them piling up.
    let existing = vec![attachment(1, Some("ip-a"), Some(64512))];
    let candidate = attachment(2, Some("ip-a"), Some(64512));
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(10, 1, 1)),
        Admission::AsnAtCapacity
    );
}

#[test]
fn test_admit_reports_full_relay() {
    let existing = vec![attachment(1, Some("ip-a"), Some(1))];
    let candidate = attachment(2, Some("ip-b"), Some(2));
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(1, 10, 10)),
        Admission::Full
    );
}

#[test]
fn test_admit_checks_address_before_total_capacity() {
    // A client already at its address cap is refused for that reason even
    // when the relay is full, so the log names the limit that was hit.
    let existing = vec![attachment(1, Some("ip-a"), Some(1))];
    let candidate = attachment(2, Some("ip-a"), Some(1));
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(1, 1, 10)),
        Admission::IpAtCapacity
    );
}

#[test]
fn test_admit_ignores_zero_caps() {
    let existing = vec![
        attachment(1, Some("ip-a"), Some(1)),
        attachment(2, Some("ip-a"), Some(1)),
    ];
    let candidate = attachment(3, Some("ip-a"), Some(1));
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(10, 0, 0)),
        Admission::Accept
    );
}

#[test]
fn test_admit_fails_open_without_identity() {
    // No address and no network known (e.g. a local run without an edge):
    // identity caps cannot be applied, so only the total cap counts.
    let existing = vec![attachment(1, None, None), attachment(2, None, None)];
    let candidate = attachment(3, None, None);
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(10, 1, 1)),
        Admission::Accept
    );
    assert_eq!(
        admit(&existing, existing.len(), &candidate, &limits(2, 1, 1)),
        Admission::Full
    );
}

#[test]
fn test_admit_counts_sockets_without_attachments() {
    // Sockets accepted before attachments were introduced still occupy a
    // slot, so the total cap must count them.
    let existing = vec![attachment(1, Some("ip-a"), Some(1))];
    let candidate = attachment(2, Some("ip-b"), Some(2));
    assert_eq!(
        admit(&existing, 3, &candidate, &limits(3, 10, 10)),
        Admission::Full
    );
}

#[test]
fn test_registry_forgets_activity_on_remove() {
    let mut reg = ConnectionRegistry::new();
    reg.last_seen.insert(5, 42);
    reg.remove(5);
    assert_eq!(reg.last_seen.get(&5), None);
}

#[test]
fn test_message_budget_is_per_connection() {
    let mut reg = ConnectionRegistry::new();
    assert_eq!(reg.admit_message(1, 1_000, 2), window::Admission::Admitted);
    assert_eq!(reg.admit_message(1, 1_000, 2), window::Admission::Admitted);
    assert_eq!(
        reg.admit_message(1, 1_000, 2),
        window::Admission::Limited { retry_after: 60 }
    );

    // Another connection has not spent anything.
    assert_eq!(reg.admit_message(2, 1_000, 2), window::Admission::Admitted);
}

#[test]
fn test_message_budget_with_no_limit_admits_everything() {
    let mut reg = ConnectionRegistry::new();
    for _ in 0..50 {
        assert_eq!(reg.admit_message(1, 1_000, 0), window::Admission::Admitted);
    }
}

#[test]
fn test_message_budget_resets_when_the_window_rolls() {
    let mut reg = ConnectionRegistry::new();
    assert_eq!(reg.admit_message(1, 1_000, 1), window::Admission::Admitted);
    assert_eq!(
        reg.admit_message(1, 1_030, 1),
        window::Admission::Limited { retry_after: 30 }
    );
    assert_eq!(reg.admit_message(1, 1_060, 1), window::Admission::Admitted);
}

#[test]
fn test_registry_forgets_the_message_budget_on_remove() {
    // A new connection id must not inherit a spent window, and the map must
    // not grow with connections that are gone.
    let mut reg = ConnectionRegistry::new();
    assert_eq!(reg.admit_message(7, 1_000, 1), window::Admission::Admitted);
    reg.remove(7);
    assert_eq!(reg.admit_message(7, 1_000, 1), window::Admission::Admitted);
    assert_eq!(reg.message_windows.len(), 1);
}

#[test]
fn test_first_id_block_starts_after_now() {
    assert_eq!(
        reserve_id_block(None, 5_000),
        Some(IdBlock {
            first: 5_001,
            limit: 5_010
        })
    );
}

#[test]
fn test_id_block_continues_after_a_stored_limit_ahead_of_now() {
    // A restart within a block's lifetime: `now` is behind ids already issued.
    assert_eq!(
        reserve_id_block(Some(6_000), 5_500),
        Some(IdBlock {
            first: 6_001,
            limit: 6_010
        })
    );
}

#[test]
fn test_id_block_starts_at_now_when_the_stored_limit_is_older() {
    assert_eq!(
        reserve_id_block(Some(6_000), 9_000),
        Some(IdBlock {
            first: 9_001,
            limit: 9_010
        })
    );
}

#[test]
fn test_id_block_refuses_to_wrap() {
    assert_eq!(
        reserve_id_block(Some(u32::MAX - ID_BLOCK_SIZE + 1), 0),
        None
    );
    assert_eq!(reserve_id_block(None, u64::from(u32::MAX) + 1), None);
    assert_eq!(
        reserve_id_block(Some(u32::MAX - ID_BLOCK_SIZE), 0),
        Some(IdBlock {
            first: u32::MAX - ID_BLOCK_SIZE + 1,
            limit: u32::MAX
        })
    );
}

#[test]
fn test_id_blocks_do_not_outrun_the_clock() {
    // The object hibernates after about 10 s of silence and drops the rest of
    // its block; blocks taken that often must not use ids up faster than time.
    let mut now = 1_000;
    let mut stored = None;
    for _ in 0..1_000 {
        stored = reserve_id_block(stored, now).map(|block| block.limit);
        now += 10;
    }
    assert!(stored.is_some_and(|limit| u64::from(limit) <= now));
}

#[test]
fn test_steady_activity_still_refreshes_the_attachment() {
    let mut stored = attachment(7, None, None);
    stored.last_seen = 1_000;
    for now in (1_010..=1_300).step_by(10) {
        if let Some(refreshed) = stored.refreshed(now, 30) {
            stored = refreshed;
        }
        assert!(now - stored.last_seen < 30, "stale at {now}");
    }
}

#[test]
fn test_attachment_is_refreshed_once_per_interval() {
    let mut stored = attachment(7, Some("tag"), Some(64_500));
    stored.last_seen = 1_000;
    assert_eq!(stored.refreshed(1_029, 30), None);
    let refreshed = stored.refreshed(1_030, 30);
    assert_eq!(
        refreshed,
        Some(Attachment {
            last_seen: 1_030,
            ..stored
        })
    );
}

fn seen_at(id: u32, ip_tag: Option<&str>, last_seen: u64) -> Attachment {
    Attachment {
        last_seen,
        ..attachment(id, ip_tag, None)
    }
}

#[test]
fn test_idle_candidates_start_at_exactly_min_idle() {
    let registry = ConnectionRegistry::new();
    let attachments = [seen_at(1, None, 1_000), seen_at(2, None, 1_001)];
    assert_eq!(
        registry.idle_candidates(&attachments, 1_010, 10, None),
        vec![(1_000, 1)]
    );
}

#[test]
fn test_idle_candidates_take_the_newer_of_memory_and_attachment() {
    let mut registry = ConnectionRegistry::new();
    registry.last_seen.insert(1, 1_005);
    registry.last_seen.insert(2, 900);
    let attachments = [seen_at(1, None, 1_000), seen_at(2, None, 1_000)];
    assert_eq!(
        registry.idle_candidates(&attachments, 1_014, 10, None),
        vec![(1_000, 2)]
    );
}

#[test]
fn test_idle_candidates_are_longest_idle_first() {
    let mut registry = ConnectionRegistry::new();
    // The attachment says 3 is oldest; memory knows it was active since.
    registry.last_seen.insert(3, 1_050);
    let attachments = [
        seen_at(3, None, 900),
        seen_at(1, None, 1_020),
        seen_at(2, None, 1_000),
    ];
    assert_eq!(
        registry.idle_candidates(&attachments, 2_000, 10, None),
        vec![(1_000, 2), (1_020, 1), (1_050, 3)]
    );
}

#[test]
fn test_idle_candidates_keep_only_the_given_address() {
    let registry = ConnectionRegistry::new();
    let attachments = [
        seen_at(1, Some("a"), 1_000),
        seen_at(2, Some("b"), 1_000),
        seen_at(3, None, 1_000),
    ];
    assert_eq!(
        registry.idle_candidates(&attachments, 2_000, 10, Some("a")),
        vec![(1_000, 1)]
    );
    assert_eq!(
        registry.idle_candidates(&attachments, 2_000, 10, None),
        vec![(1_000, 1), (1_000, 2), (1_000, 3)]
    );
}

/// Sockets accepted before the field existed carry no unsaved units, and a
/// refresh keeps the units a socket holds.
#[test]
fn test_unsaved_units_default_to_zero_and_survive_a_refresh() {
    let old = serde_json::json!({"id": 3, "last_seen": 1_000});
    let parsed: Attachment = serde_json::from_value(old).unwrap();
    assert_eq!(parsed.unsaved, 0);

    let holding = Attachment {
        unsaved: 26,
        ..parsed
    };
    let refreshed = holding.refreshed(1_030, 30).unwrap();
    assert_eq!(refreshed.unsaved, 26);
    let stored = serde_json::to_value(&refreshed).unwrap();
    assert_eq!(
        serde_json::from_value::<Attachment>(stored).unwrap(),
        refreshed
    );
}

/// Each subscription adds 20 frames a minute; a base of 0 stays disabled.
#[test]
fn test_message_limit_grows_with_subscriptions() {
    assert_eq!(message_limit(120, 0), 120);
    assert_eq!(message_limit(120, 10), 320);
    assert_eq!(message_limit(120, 100), 2_120);
    assert_eq!(message_limit(0, 10), 0);
    assert_eq!(message_limit(u32::MAX, 1), u32::MAX);
    assert_eq!(message_limit(1, u32::MAX), u32::MAX);
}
