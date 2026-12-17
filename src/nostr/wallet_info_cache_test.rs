use super::*;
use crate::common::storage_doubles::{woken_with_failing_reads, CountingStorage, ListFailure};
use crate::common::test_helpers::{
    authors_filter, set_test_time, simulate_hibernation, stored_keys, test_limits, test_now,
    MockStorage,
};
use crate::nostr::wallet_registry::WalletRegistry;

#[test]
fn test_hibernation_info_survival() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(
                1,
                "sub1".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        let info = Event {
            id: "info1".into(),
            pubkey: "alice".into(),
            created_at: 1000,
            kind: 13194,
            tags: vec![],
            content: "wallet info".into(),
            sig: "sig".into(),
        };
        registry.info.cache(info.clone()).await;

        let mut registry2 = simulate_hibernation(&registry.info.storage).await;

        let retrieved = registry2.info.get("alice").await;
        assert!(retrieved.is_some(), "info event should survive hibernation");
        assert_eq!(retrieved.unwrap().id, "info1");

        let event = Event {
            id: "e1".into(),
            pubkey: "alice".into(),
            created_at: 1000,
            kind: 23194,
            tags: vec![],
            content: String::new(),
            sig: "sig".into(),
        };
        let responses = registry2.match_event(&event).await;
        assert!(
            responses.contains(&(1, "sub1".into())),
            "hibernated connection must still produce Send with info"
        );
    });
}

#[test]
fn test_info_event_caching() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let event = Event {
            id: "id1".into(),
            pubkey: "alice".into(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
            created_at: 1000,
        };
        registry.info.cache(event.clone()).await;

        let stored = registry.info.get("alice").await;
        assert!(stored.is_some());
        assert_eq!(stored.unwrap().id, event.id);
    });
}

#[test]
fn test_info_id_index() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let event = Event {
            id: "id1".into(),
            pubkey: "alice".into(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
            created_at: 1000,
        };
        registry.info.cache(event.clone()).await;

        let pk = registry.info.author_of("id1").await.unwrap();
        assert_eq!(pk, Some("alice".into()));

        let pk_missing = registry.info.author_of("nonexistent").await.unwrap();
        assert_eq!(pk_missing, None);
    });
}

#[test]
fn test_delete_info() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let event = Event {
            id: "id1".into(),
            pubkey: "alice".into(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
            created_at: 1000,
        };
        registry.info.cache(event.clone()).await;

        assert!(registry.info.get("alice").await.is_some());
        assert_eq!(
            registry.info.author_of("id1").await.unwrap(),
            Some("alice".into())
        );

        registry.info.delete("alice").await.unwrap();

        assert!(registry.info.get("alice").await.is_none());
        assert_eq!(registry.info.author_of("id1").await.unwrap(), None);

        let data = registry.info.storage.data.lock().unwrap();
        assert!(!data.contains_key("info:alice"));
    });
}

#[test]
fn test_delete_info_preserves_subscriptions() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(
                1,
                "sub1".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        let event = Event {
            id: "id1".into(),
            pubkey: "alice".into(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
            created_at: 1000,
        };
        registry.info.cache(event.clone()).await;

        registry.info.delete("alice").await.unwrap();

        assert!(registry.info.get("alice").await.is_none());
        let event = crate::common::test_helpers::test_event("e1", "alice", 23194, vec![], 1000);
        assert_eq!(registry.match_event(&event).await, vec![(1, "sub1".into())]);
    });
}

#[test]
fn test_delete_info_for_nonexistent_pubkey() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        registry.info.delete("nobody").await.unwrap();
        assert!(registry.info.get("nobody").await.is_none());
    });
}

#[test]
fn test_delete_info_removes_id_index_entry() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let info = crate::common::test_helpers::test_event("info1", "wallet", 13194, vec![], 0);

        registry.info.cache(info).await;
        assert_eq!(
            registry.info.author_of("info1").await.unwrap(),
            Some("wallet".to_string())
        );

        registry.info.delete("wallet").await.unwrap();
        assert_eq!(registry.info.author_of("info1").await.unwrap(), None);
    });
}

#[test]
fn test_saved_connection_state_has_no_info_event_copy() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let info = crate::common::test_helpers::test_event("info1", "pk", 13194, vec![], 0);

        registry.info.cache(info).await;
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();

        let data = data.lock().unwrap();
        let saved = &data["conn:1"];
        assert!(
            saved.get("info_event").is_none(),
            "conn state must not duplicate the authoritative info: key"
        );
    });
}

// Regression: a hibernated connection snapshot used to carry a copy of the
// info event. After the wallet republished, restoring that connection
// re-cached the stale copy and every replay served the old event.
#[test]
fn test_hibernation_does_not_resurrect_stale_info_event() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("wallet")])
            .await
            .unwrap();

        let mut restarted = simulate_hibernation(&registry.info.storage).await;
        restarted
            .info
            .cache(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        // Restoring the old connection must not clobber the newer event.
        assert!(restarted.has_subscriptions(1).await);
        assert_eq!(
            restarted.info.events.get("wallet").map(|e| e.id.clone()),
            Some("info2".into()),
            "stale connection snapshot overwrote the republished info event"
        );
        assert_eq!(
            restarted.info.get("wallet").await.map(|e| e.id),
            Some("info2".into())
        );
    });
}

#[test]
fn test_get_info_ignores_corrupt_stored_event() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        storage
            .put_batch(HashMap::from([(
                "info:pk".to_string(),
                serde_json::json!("not an event"),
            )]))
            .await
            .unwrap();

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        assert!(registry.info.get("pk").await.is_none());
    });
}

#[test]
fn test_unsubscribe_keeps_the_cached_info() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let info = crate::common::test_helpers::test_event("info1", "pk", 13194, vec![], 0);
        registry.info.cache(info).await;
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();

        registry.unsubscribe(1, "s1".into()).await;

        assert!(
            registry.info.events.contains_key("pk"),
            "cached info was dropped with the last subscription"
        );
    });
}

// ── info events resolve by author only ──

/// The same author's next info event: published later, so it replaces the
/// first one (kind 13194 is replaceable).
fn republished(mut event: Event) -> Event {
    event.created_at += 1;
    event
}

fn info_with_p_tags(id: &str, author: &str, p_tags: &[&str]) -> Event {
    crate::common::test_helpers::test_event(
        id,
        author,
        13194,
        p_tags
            .iter()
            .map(|pk| Tag::P(String::from(*pk), vec![]))
            .collect(),
        1000,
    )
}

#[test]
fn test_cache_info_indexes_only_the_author() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        // The author resolves, both in memory and through storage.
        assert_eq!(
            registry.info.events.get("wallet").map(|e| e.id.clone()),
            Some("info1".into())
        );
        assert_eq!(
            registry.info.get("wallet").await.map(|e| e.id),
            Some("info1".into())
        );

        // The `p` tag names an app the wallet announced itself to. It is not
        // a lookup key, so app-scoped discovery finds nothing.
        assert!(!registry.info.events.contains_key("app"));
        assert!(registry.info.get("app").await.is_none());

        let keys = stored_keys(&registry.info.storage);
        assert!(
            keys.iter().all(|key| !key.starts_with("info-p:")),
            "caching an info event must not write p-tag aliases: {keys:?}"
        );
    });
}

#[test]
fn test_app_p_tag_does_not_resolve_after_hibernation() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        // Fresh process: only persisted keys are available.
        let mut restarted = simulate_hibernation(&registry.info.storage).await;

        assert!(
            restarted.info.get("app").await.is_none(),
            "the app in the p tag must not resolve to the wallet"
        );
        assert_eq!(
            restarted.info.get("wallet").await.map(|e| e.id),
            Some("info1".into())
        );
    });
}

#[test]
fn test_forget_returns_the_removed_event() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        let removed = registry.info.forget("wallet");
        assert_eq!(removed.map(|e| e.id), Some("info1".into()));
        // A second delete finds nothing left to remove.
        assert!(registry.info.forget("wallet").is_none());
    });
}

// ── persisted `infoid:` reverse index ──

#[test]
fn test_cache_info_persists_infoid_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        assert_eq!(
            registry.info.author_by_id.get("info1").map(String::as_str),
            Some("wallet")
        );
        let data = registry.info.storage.data.lock().unwrap();
        assert_eq!(
            data.get("infoid:info1").and_then(Value::as_str),
            Some("wallet"),
            "the id reverse index must be persisted for post-hibernation deletion"
        );
    });
}

#[test]
fn test_find_info_pubkey_by_id_falls_back_to_storage() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        let restarted = simulate_hibernation(&registry.info.storage).await;
        assert!(restarted.info.author_by_id.is_empty());
        assert_eq!(
            restarted.info.author_of("info1").await.unwrap().as_deref(),
            Some("wallet"),
            "the lookup must fall back to the persisted infoid key"
        );
        assert!(restarted.info.author_of("missing").await.unwrap().is_none());
    });
}

#[test]
fn test_republish_moves_infoid_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;
        registry
            .info
            .cache(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        assert!(
            !registry.info.author_by_id.contains_key("info1"),
            "the superseded event id must leave the in-memory index"
        );
        assert_eq!(
            registry.info.author_of("info1").await.unwrap(),
            None,
            "the superseded event id must leave storage too"
        );
        assert_eq!(
            registry.info.author_of("info2").await.unwrap().as_deref(),
            Some("wallet")
        );
        let data = registry.info.storage.data.lock().unwrap();
        assert!(data.get("infoid:info1").is_none());
        assert_eq!(
            data.get("infoid:info2").and_then(Value::as_str),
            Some("wallet")
        );
    });
}

#[test]
fn test_republish_after_hibernation_cleans_infoid_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app1", "shared"]))
            .await;

        // Fresh index: the republish can only learn the old event from storage.
        let mut restarted = simulate_hibernation(&registry.info.storage).await;
        restarted
            .info
            .cache(republished(info_with_p_tags(
                "info2",
                "wallet",
                &["app2", "shared"],
            )))
            .await;

        assert_eq!(
            restarted.info.author_of("info1").await.unwrap(),
            None,
            "the stale reverse index must be deleted from storage"
        );
        assert_eq!(
            restarted.info.author_of("info2").await.unwrap().as_deref(),
            Some("wallet")
        );
        let data = restarted.info.storage.data.lock().unwrap();
        assert!(data.get("info-p:app1").is_none());
        assert!(data.get("infoid:info1").is_none());
    });
}

#[test]
fn test_delete_info_removes_infoid_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        registry.info.delete("wallet").await.unwrap();

        assert!(!registry.info.author_by_id.contains_key("info1"));
        assert!(registry.info.author_of("info1").await.unwrap().is_none());
        let data = registry.info.storage.data.lock().unwrap();
        assert!(data.get("infoid:info1").is_none());
    });
}

#[test]
fn test_delete_info_by_event_after_hibernation() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        let mut restarted = simulate_hibernation(&registry.info.storage).await;
        assert!(restarted
            .info
            .delete_by_id("info1", "wallet")
            .await
            .unwrap());

        assert!(restarted.info.get("wallet").await.is_none());
        assert!(restarted.info.get("app").await.is_none());
        assert!(restarted.info.author_of("info1").await.unwrap().is_none());
        let data = restarted.info.storage.data.lock().unwrap();
        assert!(data.get("info:wallet").is_none());
        assert!(data.get("info-p:app").is_none());
        assert!(data.get("infoid:info1").is_none());
    });
}

#[test]
fn test_delete_info_by_event_rejects_other_author() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        assert!(!registry
            .info
            .delete_by_id("info1", "attacker")
            .await
            .unwrap());
        assert_eq!(
            registry.info.get("wallet").await.map(|e| e.id),
            Some("info1".into())
        );
    });
}

#[test]
fn test_delete_info_by_event_ignores_superseded_id() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;
        registry
            .info
            .cache(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        assert!(
            !registry.info.delete_by_id("info1", "wallet").await.unwrap(),
            "an old event id must not delete the republished event"
        );
        assert_eq!(
            registry.info.get("wallet").await.map(|e| e.id),
            Some("info2".into())
        );
    });
}

#[test]
fn test_delete_info_by_event_after_hibernation_ignores_superseded_id() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        let mut restarted = simulate_hibernation(&registry.info.storage).await;
        restarted
            .info
            .cache(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        assert!(!restarted
            .info
            .delete_by_id("info1", "wallet")
            .await
            .unwrap());
        assert_eq!(
            restarted.info.get("wallet").await.map(|e| e.id),
            Some("info2".into())
        );
    });
}

#[test]
fn test_delete_info_by_event_unknown_id() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        assert!(!registry
            .info
            .delete_by_id("missing", "wallet")
            .await
            .unwrap());
    });
}

#[test]
fn test_delete_info_by_event_ignores_stale_reverse_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .info
            .cache(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        // Simulate a leftover reverse mapping for a superseded event id (e.g.
        // legacy state written before republishing cleaned it up). The mapping
        // resolves, but the current event is `info2`, so the delete must be
        // refused instead of removing the newer event.
        let mut leftover = std::collections::HashMap::new();
        leftover.insert("infoid:info1".to_string(), serde_json::json!("wallet"));
        registry.info.storage.put_batch(leftover).await.unwrap();

        assert!(!registry.info.delete_by_id("info1", "wallet").await.unwrap());
        assert_eq!(
            registry.info.get("wallet").await.map(|e| e.id),
            Some("info2".into())
        );
    });
}

// ── Info-cache bounds: size cap and time to live ──

/// Info event with a chosen `created_at`, so cache age is explicit.
fn info_at(id: &str, author: &str, created_at: u64) -> Event {
    crate::common::test_helpers::test_event(id, author, 13194, vec![], created_at)
}

/// Cap only: expiry off, so eviction is the only way an event can disappear.
fn capped(max_unpinned_info_events: usize) -> Limits {
    Limits {
        max_unpinned_info_events,
        info_ttl_seconds: 0,
        ..Limits::default()
    }
}

/// Expiry only: no cap, so time is the only way an event can disappear.
fn expiring(info_ttl_seconds: u64) -> Limits {
    Limits {
        max_unpinned_info_events: 0,
        info_ttl_seconds,
        ..Limits::default()
    }
}

#[test]
fn test_info_cache_evicts_the_oldest_event_beyond_the_cap() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(2), test_now);

        for i in 1..=3 {
            registry
                .info
                .cache(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        assert!(
            registry.info.get("wallet1").await.is_none(),
            "the oldest event is the one evicted"
        );
        assert_eq!(
            registry.info.get("wallet2").await.map(|e| e.id),
            Some("id2".into())
        );
        assert_eq!(
            registry.info.get("wallet3").await.map(|e| e.id),
            Some("id3".into())
        );

        let keys = stored_keys(&registry.info.storage);
        assert!(!keys.contains(&"info:wallet1".to_string()));
        assert!(
            !keys.contains(&"infoid:id1".to_string()),
            "the evicted event must not leave its reverse mapping behind"
        );
        assert!(keys.contains(&"info:wallet2".to_string()));
        assert!(keys.contains(&"info:wallet3".to_string()));
    });
}

#[test]
fn test_info_cache_eviction_frees_a_batch_below_the_cap() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);

        for i in 1..=11 {
            registry
                .info
                .cache(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        // One publish over the cap trims back to 90% of it, so the next nine
        // publishes do not have to enumerate the cache again.
        let info_keys = stored_keys(&registry.info.storage)
            .into_iter()
            .filter(|key| key.starts_with("info:"))
            .count();
        assert_eq!(info_keys, 9);
        assert!(registry.info.get("wallet1").await.is_none());
        assert!(registry.info.get("wallet2").await.is_none());
        assert!(registry.info.get("wallet3").await.is_some());
        assert!(registry.info.get("wallet11").await.is_some());
    });
}

#[test]
fn test_info_cache_cap_zero_keeps_every_event() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(0), test_now);

        for i in 1..=5 {
            registry
                .info
                .cache(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        for i in 1..=5 {
            assert!(registry.info.get(&format!("wallet{i}")).await.is_some());
        }
    });
}

#[test]
fn test_info_cache_expiry_hides_and_deletes_an_old_event() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(60), test_now);
        registry.info.cache(info_at("id1", "wallet", 999_980)).await;
        // A trim makes the pins known; until then a read keeps the event.
        registry.info.trim().await;

        assert!(
            registry.info.get("wallet").await.is_some(),
            "20s old, inside the 60s lifetime"
        );

        set_test_time(1_000_061);
        assert!(
            registry.info.get("wallet").await.is_none(),
            "81s old, past the 60s lifetime"
        );

        let keys = stored_keys(&registry.info.storage);
        assert!(!keys.contains(&"info:wallet".to_string()));
        assert!(!keys.contains(&"infoid:id1".to_string()));

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_info_cache_ttl_zero_serves_old_events() {
    futures::executor::block_on(async {
        // The pinned clock is far past the fixture's `created_at`; with expiry
        // off the event must still be served.
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(0), test_now);
        registry.info.cache(info_at("id1", "wallet", 1_000)).await;

        assert_eq!(
            registry.info.get("wallet").await.map(|e| e.id),
            Some("id1".into())
        );
    });
}

#[test]
fn test_trim_removes_expired_events_and_reports_them() {
    futures::executor::block_on(async {
        set_test_time(2_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(100), test_now);

        registry
            .info
            .cache(info_at("old", "old-wallet", 1_000_000))
            .await;
        registry
            .info
            .cache(info_at("fresh", "fresh-wallet", 1_999_950))
            .await;

        assert_eq!(registry.info.trim().await, 1);

        let keys = stored_keys(&registry.info.storage);
        assert!(!keys.contains(&"info:old-wallet".to_string()));
        assert!(keys.contains(&"info:fresh-wallet".to_string()));
        assert!(registry.info.get("old-wallet").await.is_none());
        assert!(registry.info.get("fresh-wallet").await.is_some());

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_trim_drops_unreadable_entries() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, expiring(100), test_now);

        let mut entries = std::collections::HashMap::new();
        entries.insert("info:junk".to_string(), serde_json::json!("not an event"));
        registry.info.storage.put_batch(entries).await.unwrap();

        assert_eq!(registry.info.trim().await, 0);
        assert!(!stored_keys(&registry.info.storage).contains(&"info:junk".to_string()));
    });
}

#[test]
fn test_trim_is_a_noop_when_both_bounds_are_off() {
    futures::executor::block_on(async {
        let limits = Limits {
            max_unpinned_info_events: 0,
            info_ttl_seconds: 0,
            ..Limits::default()
        };
        let mut registry = WalletRegistry::new(MockStorage::new(), limits, test_now);
        registry.info.cache(info_at("id1", "wallet", 1_000)).await;

        assert_eq!(registry.info.trim().await, 0);
        assert!(registry.info.get("wallet").await.is_some());
    });
}

// ── Info-cache bound: enforcement without a listing per publish ──

#[test]
fn test_info_cache_publish_below_the_cap_enumerates_once() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        let mut registry = WalletRegistry::new(storage, capped(10), test_now);

        for i in 1..=10 {
            registry
                .info
                .cache(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        assert_eq!(
            registry.info.storage.info_list_calls(),
            1,
            "only the first publish has to discover how full the cache is"
        );
        assert!(registry.info.get("wallet10").await.is_some());
    });
}

#[test]
fn test_info_cache_publish_above_the_cap_evicts_and_reseeds_the_hint() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        let mut registry = WalletRegistry::new(storage, capped(10), test_now);

        for i in 1..=11 {
            registry
                .info
                .cache(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        assert_eq!(
            registry.info.storage.info_list_calls(),
            2,
            "the publish that crosses the cap enumerates once, not once per publish"
        );

        let info_keys = registry
            .info
            .storage
            .inner
            .data
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with("info:"))
            .count();
        assert_eq!(info_keys, 9, "a trim frees a tenth of the cap at a time");
        assert!(registry.info.get("wallet1").await.is_none());
        assert!(registry.info.get("wallet11").await.is_some());
    });
}

#[test]
fn test_info_cache_delete_frees_a_slot_for_the_next_publish() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        let mut registry = WalletRegistry::new(storage, capped(3), test_now);

        for i in 1..=3 {
            registry
                .info
                .cache(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }
        assert_eq!(registry.info.storage.info_list_calls(), 1);

        // `wallet1` was evicted-free only if the hint follows the delete; a
        // stale hint would treat the cache as full and enumerate again.
        registry.info.delete("wallet3").await.unwrap();
        registry.info.cache(info_at("id4", "wallet4", 1_004)).await;

        assert_eq!(
            registry.info.storage.info_list_calls(),
            1,
            "a delete should free a slot without forcing an enumeration"
        );
        assert!(registry.info.get("wallet4").await.is_some());
        assert!(registry.info.get("wallet3").await.is_none());
    });
}

#[test]
fn test_info_cache_hint_matches_the_stored_keys() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        let mut registry = WalletRegistry::new(storage, capped(4), test_now);

        let count_stored = |registry: &WalletRegistry<CountingStorage>| {
            registry
                .info
                .storage
                .inner
                .data
                .lock()
                .unwrap()
                .keys()
                .filter(|key| key.starts_with("info:"))
                .count()
        };

        // Growth, eviction, delete and republish in one sequence: the hint
        // must track all four, or the cap silently stops being enforced.
        for i in 1..=6 {
            registry
                .info
                .cache(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
            assert_eq!(registry.info.count, Some(count_stored(&registry)));
        }

        registry.info.delete("wallet5").await.unwrap();
        assert_eq!(registry.info.count, Some(count_stored(&registry)));

        // Republishing replaces the author's entry, so it adds no key.
        registry
            .info
            .cache(info_at("id6-v2", "wallet6", 1_100))
            .await;
        assert_eq!(registry.info.count, Some(count_stored(&registry)));
        assert_eq!(registry.info.count, Some(3));
    });
}

// ── trimming reads the cache a page at a time ──

/// Writes an info event straight into storage, the way an earlier version (or
/// an earlier publish) left it, without going through `cache`.
fn store_info(storage: &MockStorage, event: &Event) {
    let mut data = storage.data.lock().unwrap();
    data.insert(
        format!("info:{}", event.pubkey),
        serde_json::to_value(event).unwrap(),
    );
    data.insert(
        format!("infoid:{}", event.id),
        serde_json::json!(event.pubkey),
    );
}

#[test]
fn test_info_cache_trim_reads_every_page() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        // Key order (wallet000, wallet001, ...) is the reverse of age, so the
        // oldest events sit on the last page.
        for i in 0..300u64 {
            store_info(
                &storage.inner,
                &info_at(&format!("id{i:03}"), &format!("wallet{i:03}"), 2_000 - i),
            );
        }
        let mut registry = WalletRegistry::new(storage, capped(200), test_now);

        assert_eq!(registry.info.trim().await, 120);

        // 128 + 128 + 44: memory is bounded by one page, not by the cache.
        assert_eq!(registry.info.storage.info_list_pages(), 3);
        assert_eq!(registry.info.count, Some(180));
        assert!(registry.info.get("wallet179").await.is_some());
        assert!(registry.info.get("wallet180").await.is_none());
        let data = registry.info.storage.inner.data.lock().unwrap();
        assert!(!data.contains_key("infoid:id180"));
        assert!(!data.contains_key("infoid:id299"));
    });
}

#[test]
fn test_info_cache_trim_drops_oversized_entries() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let normal = info_at("small", "wallet-a", 1_000);
        let mut oversized = info_at("big", "wallet-b", 1_001);
        oversized.content = "a".repeat(MAX_INFO_EVENT_BYTES);
        store_info(&storage, &normal);
        store_info(&storage, &oversized);
        let mut at_limit = info_at("edge", "wallet-c", 1_002);
        at_limit.content.clear();
        at_limit.content = "a".repeat(MAX_INFO_EVENT_BYTES - at_limit.json_len());
        assert_eq!(at_limit.json_len(), MAX_INFO_EVENT_BYTES);
        store_info(&storage, &at_limit);
        // Far under the cap and no expiry: size alone has to remove it.
        let mut registry = WalletRegistry::new(storage, capped(10), test_now);

        assert_eq!(registry.info.trim().await, 1);

        let mut keys = stored_keys(&registry.info.storage);
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "info:wallet-a",
                "info:wallet-c",
                "infoid:edge",
                "infoid:small"
            ]
        );
        assert_eq!(registry.info.count, Some(2));
    });
}

// ── kind 13194 is replaceable: only a newer event replaces the cached one ──

fn cached_info_id(registry: &WalletRegistry<MockStorage>, author: &str) -> Option<String> {
    let data = registry.info.storage.data.lock().unwrap();
    data.get(&format!("info:{author}"))
        .and_then(|value| value.get("id"))
        .and_then(|id| id.as_str())
        .map(str::to_string)
}

/// Anyone who saw an older info event can send it again with its valid
/// signature; it must not roll the cache back to stale capabilities.
#[test]
fn test_older_info_event_does_not_replace_newer() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.info.cache(info_at("old", "wallet", 100)).await;
        registry.info.cache(info_at("new", "wallet", 200)).await;

        registry.info.cache(info_at("old", "wallet", 100)).await;

        assert_eq!(cached_info_id(&registry, "wallet").as_deref(), Some("new"));
        assert_eq!(
            registry.info.get("wallet").await.map(|e| e.id).as_deref(),
            Some("new")
        );
        let keys = stored_keys(&registry.info.storage);
        assert!(keys.contains(&"infoid:new".to_string()));
        assert!(
            !keys.contains(&"infoid:old".to_string()),
            "the stale mapping stays gone"
        );
    });
}

/// The same check after hibernation, when only storage knows the cached event.
#[test]
fn test_older_info_event_is_refused_after_hibernation() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.info.cache(info_at("new", "wallet", 200)).await;
        let mut registry = simulate_hibernation(&registry.info.storage).await;

        registry.info.cache(info_at("old", "wallet", 100)).await;

        assert_eq!(cached_info_id(&registry, "wallet").as_deref(), Some("new"));
    });
}

/// NIP-01: with equal `created_at`, the lowest id wins, whichever arrives
/// first.
#[test]
fn test_equal_created_at_keeps_the_lowest_id() {
    futures::executor::block_on(async {
        for order in [["aaa", "bbb"], ["bbb", "aaa"]] {
            let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
            for id in order {
                registry.info.cache(info_at(id, "wallet", 100)).await;
            }
            assert_eq!(
                cached_info_id(&registry, "wallet").as_deref(),
                Some("aaa"),
                "{order:?}"
            );
        }
    });
}

#[test]
fn test_newer_info_event_still_replaces() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.info.cache(info_at("old", "wallet", 100)).await;
        registry.info.cache(info_at("new", "wallet", 101)).await;
        assert_eq!(cached_info_id(&registry, "wallet").as_deref(), Some("new"));
        assert!(!stored_keys(&registry.info.storage).contains(&"infoid:old".to_string()));
    });
}

/// Sending the cached event again changes nothing, so it costs no write.
#[test]
fn test_resending_the_cached_info_event_writes_nothing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(CountingStorage::new(), capped(10), test_now);
        registry.info.cache(info_at("same", "wallet", 100)).await;
        registry.info.storage.reset_ops();

        registry.info.cache(info_at("same", "wallet", 100)).await;

        assert_eq!(
            registry.info.storage.ops.get(),
            0,
            "a repeat must not touch storage"
        );
    });
}

fn info_keys(data: &std::sync::Arc<std::sync::Mutex<HashMap<String, Value>>>) -> usize {
    data.lock()
        .unwrap()
        .keys()
        .filter(|k| k.starts_with("info:"))
        .count()
}

/// A failed listing must not read as an empty cache: that would set the count
/// hint to 0 and let the next publishes pass the cap without a check.
#[test]
fn test_failed_listing_does_not_weaken_the_info_cap() {
    futures::executor::block_on(async {
        let (storage, fail) = ListFailure::new();
        let data = storage.inner.data.clone();
        let mut registry = WalletRegistry::new(storage, capped(10), test_now);
        for i in 0..10 {
            registry
                .info
                .cache(info_at(&format!("a{i}"), &format!("wa{i}"), 1_000 + i))
                .await;
        }
        registry.info.count = None; // as after a wake

        fail.set(Some(1));
        registry.info.cache(info_at("b", "wb", 2_000)).await;
        fail.set(None);
        for i in 0..9 {
            registry
                .info
                .cache(info_at(&format!("c{i}"), &format!("wc{i}"), 3_000 + i))
                .await;
        }

        let cached = info_keys(&data);
        assert!(cached <= 10, "the cap must still hold, {cached} cached");
    });
}

/// A listing that fails on a later page saw only part of the cache, and the
/// oldest events of a part are not the oldest of the cache.
#[test]
fn test_listing_failed_midway_evicts_nothing() {
    futures::executor::block_on(async {
        let (storage, fail) = ListFailure::new();
        let data = storage.inner.data.clone();
        {
            let mut data = data.lock().unwrap();
            for i in 0..200u64 {
                let event = info_at(&format!("id{i}"), &format!("w{i:03}"), 1_000 + i);
                data.insert(
                    format!("info:{}", event.pubkey),
                    serde_json::to_value(&event).unwrap(),
                );
            }
        }
        let mut registry = WalletRegistry::new(storage, capped(100), test_now);

        fail.set(Some(2));
        assert_eq!(registry.info.trim().await, 0);
        assert_eq!(info_keys(&data), 200);
        assert_eq!(registry.info.count, None);
    });
}

/// When the new info event cannot be written, the previous one stays whole:
/// in memory, in `info:`, and in its `infoid:` mapping.
#[test]
fn test_failed_info_write_keeps_the_previous_event() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.info.cache(info_at("old", "w", 1_000)).await;

        registry.info.storage.fail_put_batch.set(true);
        registry.info.cache(info_at("new", "w", 2_000)).await;
        registry.info.storage.fail_put_batch.set(false);

        assert_eq!(registry.info.get("w").await.unwrap().id, "old");
        let data = registry.info.storage.data.lock().unwrap();
        assert_eq!(data.get("infoid:old"), Some(&serde_json::json!("w")));
        assert!(!data.contains_key("infoid:new"));
    });
}

/// An event exactly as old as the time to live is still live; it expires the
/// second after.
#[test]
fn test_info_event_at_exactly_the_ttl_is_still_served_and_kept() {
    futures::executor::block_on(async {
        set_test_time(1_000_100);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(100), test_now);
        registry
            .info
            .cache(info_at("edge", "wallet", 1_000_000))
            .await;

        assert_eq!(registry.info.trim().await, 0);
        assert!(registry.info.get("wallet").await.is_some());

        set_test_time(1_000_101);
        assert!(registry.info.get("wallet").await.is_none());
        set_test_time(1_700_000_000);
    });
}

/// A cap of `0` means no cap, even while the sweep runs for the time to live;
/// a cache exactly at its cap is not over it.
#[test]
fn test_info_cache_cap_zero_or_reached_evicts_nothing() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut uncapped = WalletRegistry::new(MockStorage::new(), expiring(3_600), test_now);
        let mut at_cap = WalletRegistry::new(
            MockStorage::new(),
            Limits {
                max_unpinned_info_events: 10,
                info_ttl_seconds: 3_600,
                ..Limits::default()
            },
            test_now,
        );
        // 10 so that one over would evict a tenth (one event), not nothing.
        for i in 0..10 {
            let event = info_at(&format!("id{i}"), &format!("w{i}"), 999_000 + i);
            uncapped.info.cache(event.clone()).await;
            at_cap.info.cache(event).await;
        }

        assert_eq!(uncapped.info.trim().await, 0);
        assert_eq!(at_cap.info.trim().await, 0);
        for i in 0..10 {
            assert!(uncapped.info.get(&format!("w{i}")).await.is_some());
            assert!(at_cap.info.get(&format!("w{i}")).await.is_some());
        }
        set_test_time(1_700_000_000);
    });
}

// ── a failed read is not a missing key ──

/// Without the cached event, an older replayed one could replace it, so an
/// unreadable `info:` stores nothing.
#[test]
fn test_unreadable_info_event_is_not_replaced() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.info.cache(info_at("new", "wallet", 200)).await;
        let (mut registry, fail) =
            woken_with_failing_reads(&registry.info.storage, "info:", capped(10));

        registry.info.cache(info_at("old", "wallet", 100)).await;
        fail.set(false);

        let data = registry.info.storage.inner.data.lock().unwrap();
        assert_eq!(data["info:wallet"]["id"], "new");
        assert!(!data.contains_key("infoid:old"));
    });
}

/// Reads of the info cache that fail answer a `REQ` with "nothing cached" and
/// a deletion with an error, and change nothing.
#[test]
fn test_unreadable_info_reads_change_nothing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.info.cache(info_at("e1", "wallet", 200)).await;
        let (mut registry, fail) =
            woken_with_failing_reads(&registry.info.storage, "info", capped(10));

        assert!(registry.info.get("wallet").await.is_none());
        assert!(registry.info.author_of("e1").await.is_err());
        assert!(registry.info.delete_by_id("e1", "wallet").await.is_err());
        assert!(registry.info.delete("wallet").await.is_err());
        fail.set(false);

        let data = registry.info.storage.inner.data.lock().unwrap();
        assert!(data.contains_key("info:wallet"));
        assert!(data.contains_key("infoid:e1"));
    });
}

// ── Pinned info events: a subscription keeps its wallet's info cached ──

/// Subscribes `conn_id` to requests addressed to `wallet`, the way a wallet
/// service does (`{kinds:[23194], #p:[wallet]}`).
async fn subscribe_as_wallet<S: Storage>(
    registry: &mut WalletRegistry<S>,
    conn_id: u32,
    sub_id: &str,
    wallet: &str,
) {
    registry
        .subscribe(
            conn_id,
            sub_id.into(),
            vec![Filter {
                kinds: Some(vec![23194]),
                p_tags: Some(vec![wallet.into()]),
                ..Default::default()
            }],
        )
        .await
        .unwrap();
}

/// Authors with an `info:` key in storage, sorted.
fn stored_info_authors(storage: &MockStorage) -> Vec<String> {
    let mut authors: Vec<String> = storage
        .data
        .lock()
        .unwrap()
        .keys()
        .filter_map(|key| key.strip_prefix("info:").map(str::to_string))
        .collect();
    authors.sort();
    authors
}

#[test]
fn test_subscribed_wallet_keeps_its_info_through_a_flood() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        subscribe_as_wallet(&mut registry, 7, "nwc", "wallet").await;
        registry
            .info
            .cache(info_at("wallet-info", "wallet", 1_000))
            .await;

        for i in 0..30 {
            registry
                .info
                .cache(info_at(
                    &format!("x{i}"),
                    &format!("attacker{i:02}"),
                    2_000 + i,
                ))
                .await;
        }

        assert!(
            registry.info.get("wallet").await.is_some(),
            "the oldest event, but pinned"
        );
        let authors = stored_info_authors(&registry.info.storage);
        assert!(authors.contains(&"wallet".to_string()));
        assert!(
            authors.len() <= 11,
            "10 unpinned plus the pinned one, got {}",
            authors.len()
        );
    });
}

#[test]
fn test_expired_info_survives_trim_and_read_only_while_pinned() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(60), test_now);
        subscribe_as_wallet(&mut registry, 7, "nwc", "live").await;
        registry
            .info
            .cache(info_at("live-info", "live", 900_000))
            .await;
        registry
            .info
            .cache(info_at("gone-info", "gone", 900_000))
            .await;

        assert_eq!(registry.info.trim().await, 1);
        assert_eq!(stored_info_authors(&registry.info.storage), vec!["live"]);
        assert!(registry.info.get("live").await.is_some());
        assert_eq!(
            stored_info_authors(&registry.info.storage),
            vec!["live"],
            "a read keeps it too"
        );

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_expired_info_is_served_and_kept_before_the_pins_are_known() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(60), test_now);
        registry
            .info
            .cache(info_at("old-info", "wallet", 900_000))
            .await;
        assert_eq!(
            registry.info.pinned_authors, None,
            "as after a wake: no trim yet"
        );

        assert!(registry.info.get("wallet").await.is_some());
        assert_eq!(stored_info_authors(&registry.info.storage), vec!["wallet"]);

        // The next trim decides: nobody subscribes, so it goes.
        assert_eq!(registry.info.trim().await, 1);
        assert!(registry.info.get("wallet").await.is_none());

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_expired_info_of_a_wallet_that_subscribed_after_the_trim_is_kept() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(60), test_now);
        registry.info.trim().await;
        assert!(
            registry.info.pinned_authors.is_some(),
            "pins known, none pinned"
        );

        // A wallet reconnects, subscribes, and republishes an old event.
        subscribe_as_wallet(&mut registry, 7, "nwc", "wallet").await;
        registry
            .info
            .cache(info_at("old-info", "wallet", 900_000))
            .await;

        assert!(registry.info.get("wallet").await.is_some());
        assert_eq!(stored_info_authors(&registry.info.storage), vec!["wallet"]);

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_subscription_without_pubkeys_keeps_the_pins_known() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(60), test_now);
        registry
            .info
            .cache(info_at("old-info", "gone", 900_000))
            .await;
        registry.info.trim().await;
        registry
            .info
            .cache(info_at("old-info-2", "gone", 900_001))
            .await;

        registry
            .subscribe(
                7,
                "kinds".into(),
                vec![Filter {
                    kinds: Some(vec![23194]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        assert!(registry.info.get("gone").await.is_none());
        assert_eq!(
            stored_info_authors(&registry.info.storage),
            Vec::<String>::new()
        );

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_each_subscription_pins_one_author_across_pages() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        // 150 info events (more than one `info:` page), oldest first.
        for i in 0..150u64 {
            store_info(
                &storage,
                &info_at(&format!("id{i:03}"), &format!("w{i:03}"), 1_000 + i),
            );
        }
        let mut registry = WalletRegistry::new(storage, capped(10), test_now);
        // 40 connections (more than one `conn:` page), two subscriptions each.
        for conn in 0..40u32 {
            let first = format!("w{:03}", conn * 2);
            let second = format!("w{:03}", conn * 2 + 1);
            subscribe_as_wallet(&mut registry, conn + 1, "a", &first).await;
            subscribe_as_wallet(&mut registry, conn + 1, "b", &second).await;
        }
        // One subscription naming five wallets still pins one.
        registry
            .subscribe(
                41,
                "multi".into(),
                vec![Filter {
                    p_tags: Some((100..105).map(|i| format!("w{i:03}")).collect()),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        registry.info.trim().await;

        let mut expected: Vec<String> = (0..80).map(|i| format!("w{i:03}")).collect();
        expected.push("w100".into());
        // Unpinned events are trimmed to 90% of the cap: the 9 newest.
        expected.extend((141..150).map(|i| format!("w{i:03}")));
        assert_eq!(stored_info_authors(&registry.info.storage), expected);
        assert_eq!(registry.info.pinned_count, 81);
        assert_eq!(registry.info.count, Some(90));
    });
}

#[test]
fn test_closed_connection_pins_nothing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(2), test_now);
        subscribe_as_wallet(&mut registry, 7, "nwc", "wallet").await;
        registry.on_terminate(7).await;
        registry
            .info
            .cache(info_at("wallet-info", "wallet", 1_000))
            .await;

        for i in 0..3 {
            registry
                .info
                .cache(info_at(
                    &format!("x{i}"),
                    &format!("attacker{i}"),
                    2_000 + i,
                ))
                .await;
        }

        assert!(!stored_info_authors(&registry.info.storage).contains(&"wallet".to_string()));
    });
}

#[test]
fn test_failed_connection_listing_evicts_nothing() {
    futures::executor::block_on(async {
        let (storage, fail) = ListFailure::new();
        for i in 0..3u64 {
            store_info(
                &storage.inner,
                &info_at(&format!("id{i}"), &format!("w{i}"), 1_000 + i),
            );
        }
        let mut registry = WalletRegistry::new(storage, capped(1), test_now);
        // The `info:` listing (call 1) succeeds; the `conn:` listing fails.
        fail.set(Some(2));

        assert_eq!(registry.info.trim().await, 0);
        assert_eq!(
            stored_info_authors(&registry.info.storage.inner),
            vec!["w0", "w1", "w2"]
        );
        assert_eq!(registry.info.count, None, "the hint stays unknown");
        assert_eq!(registry.info.pinned_authors, None);
    });
}

#[test]
fn test_many_pins_do_not_make_every_publish_list_the_cache() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(CountingStorage::new(), capped(100), test_now);
        // More pinned events than the cap.
        for i in 0..120u32 {
            let wallet = format!("pinned{i:03}");
            subscribe_as_wallet(&mut registry, 1 + i / 60, &format!("s{i}"), &wallet).await;
            registry
                .info
                .cache(info_at(&format!("p{i}"), &wallet, 1_000))
                .await;
        }
        registry.info.trim().await;
        let before = registry.info.storage.info_list_calls();

        for i in 0..100u64 {
            registry
                .info
                .cache(info_at(&format!("x{i}"), &format!("x{i:03}"), 2_000 + i))
                .await;
        }

        // One trim frees a tenth of the cap, so at most one per 10 publishes.
        let listings = registry.info.storage.info_list_calls() - before;
        assert!(listings <= 10, "{listings} listings for 100 publishes");
        assert!(registry.info.get("pinned000").await.is_some());
    });
}

#[test]
fn test_deletion_removes_a_pinned_event() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        subscribe_as_wallet(&mut registry, 7, "nwc", "wallet").await;
        registry
            .info
            .cache(info_at("wallet-info", "wallet", 1_000))
            .await;
        registry.info.trim().await;
        assert_eq!(registry.info.pinned_count, 1);

        assert!(registry
            .info
            .delete_by_id("wallet-info", "wallet")
            .await
            .unwrap());

        assert_eq!(
            stored_info_authors(&registry.info.storage),
            Vec::<String>::new()
        );
        assert_eq!(registry.info.pinned_count, 0);
    });
}

// ── the info cache sweep runs once per interval ──

#[test]
fn test_info_sweep_is_due_once_per_interval() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        assert!(registry.info.sweep_due(3600).await, "never ran: due");

        registry.info.record_sweep(3600).await;
        set_test_time(1_700_003_599);
        assert!(!registry.info.sweep_due(3600).await, "one second early");
        set_test_time(1_700_003_600);
        assert!(registry.info.sweep_due(3600).await, "a full interval later");
    });
}

#[test]
fn test_info_sweep_zero_interval_runs_every_time_and_records_nothing() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry.info.record_sweep(0).await;
        assert!(registry.info.sweep_due(0).await);
        assert!(!registry
            .info
            .storage
            .data
            .lock()
            .unwrap()
            .contains_key(SWEEP_KEY));
    });
}

#[test]
fn test_info_sweep_waits_when_its_last_run_is_unreadable() {
    futures::executor::block_on(async {
        let registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let (registry, _fail) =
            woken_with_failing_reads(&registry.info.storage, SWEEP_KEY, test_limits());
        assert!(!registry.info.sweep_due(3600).await);
    });
}

/// A sweep time that cannot be saved leaves the sweep due, so the next alarm
/// runs it again rather than skipping it for an interval it never recorded.
#[test]
fn test_info_sweep_stays_due_when_its_time_cannot_be_saved() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let registry = WalletRegistry::new(MockStorage::with_fail(), test_limits(), test_now);
        registry.info.record_sweep(3600).await;
        assert!(registry.info.sweep_due(3600).await);
    });
}

#[test]
fn test_subscription_pins_the_first_cached_p_tag_then_author() {
    let cached: HashSet<&str> = ["a", "b", "c", "w"].into_iter().collect();
    let filter = |p: &[&str], authors: &[&str]| Filter {
        p_tags: Some(p.iter().map(|v| (*v).to_string()).collect()),
        authors: Some(authors.iter().map(|v| (*v).to_string()).collect()),
        ..Default::default()
    };

    // `#p` before `authors`, hex order within each.
    assert_eq!(
        subscription_pin(&[filter(&["c", "b"], &["a"])], &cached),
        Some("b")
    );
    // A client's own `#p` has no info event: its `authors` wallet is pinned.
    assert_eq!(
        subscription_pin(&[filter(&["client"], &["w"])], &cached),
        Some("w")
    );
    // Values spread over several filters are ranked together.
    assert_eq!(
        subscription_pin(&[filter(&[], &["w"]), filter(&["c"], &[])], &cached),
        Some("c")
    );
    assert_eq!(subscription_pin(&[filter(&["x"], &["y"])], &cached), None);
}

#[test]
fn test_conn_state_that_does_not_parse_pins_nothing() {
    let cached: HashSet<&str> = ["w"].into_iter().collect();
    assert_eq!(
        conn_pins(&serde_json::json!("garbage"), &cached),
        Vec::<String>::new()
    );
    assert_eq!(
        conn_pins(&serde_json::json!({ "subscriptions": "garbage" }), &cached),
        Vec::<String>::new()
    );
    assert_eq!(
        conn_pins(
            &serde_json::json!({ "subscriptions": { "s": [{ "#p": ["w"] }] } }),
            &cached
        ),
        vec!["w".to_string()]
    );
}
