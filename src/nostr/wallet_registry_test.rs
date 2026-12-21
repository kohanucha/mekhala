use super::*;
use crate::common::storage_doubles::{
    woken_with_failing_reads, CountingStorage, ListFailure, PartialFailure, ReadFailure,
};
use crate::common::test_helpers::{
    authors_filter, seed_subscription, set_test_time, simulate_hibernation, stored_keys,
    test_limits, test_now, MockStorage,
};
use crate::nostr::Tag;

/// Connections listed under `pk:<pubkey>` whose subscriptions are live after
/// an event for `pubkey`, which is how the relay finds hibernated subscribers.
async fn woken_by(registry: &mut WalletRegistry<MockStorage>, pubkey: &str) -> Vec<u32> {
    let key = format!("pk:{pubkey}");
    registry.load_indexed(std::slice::from_ref(&key)).await;
    let listed = registry.storage.get(&key).await.unwrap();
    let mut ids = listed.map_or(Vec::new(), |value| parse_conn_ids(&value));
    ids.retain(|id| registry.index.sub_count(*id) > 0);
    ids
}

fn has_subscription(registry: &WalletRegistry<MockStorage>, conn_id: u32, sub_id: &str) -> bool {
    registry
        .index
        .get_subscriptions(conn_id)
        .contains_key(sub_id)
}

#[test]
fn test_registry_sub_persistence() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let filters = vec![Filter {
            authors: Some(vec!["alice".into()]),
            ..Default::default()
        }];

        registry.subscribe(1, "sub1".into(), filters).await.unwrap();

        let data = registry.storage.data.lock().unwrap();
        assert!(
            data.contains_key("conn:1"),
            "Storage should contain connection state"
        );
        assert!(
            data.contains_key("pk:alice"),
            "Storage should contain pubkey index"
        );
    });
}

#[test]
fn test_hibernation_contract() {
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

        let mut registry2 = simulate_hibernation(&registry.storage).await;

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
            "hibernated connection must produce Send"
        );
    });
}

#[test]
fn test_hibernation_subscribe_cycles() {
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

        registry.unsubscribe(1, "sub1".into()).await;

        registry
            .subscribe(
                1,
                "sub1".into(),
                vec![Filter {
                    authors: Some(vec!["bob".into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        let mut registry2 = simulate_hibernation(&registry.storage).await;

        let alice_event = Event {
            id: "e1".into(),
            pubkey: "alice".into(),
            created_at: 1000,
            kind: 23194,
            tags: vec![],
            content: String::new(),
            sig: "sig".into(),
        };
        let responses = registry2.match_event(&alice_event).await;
        assert!(
            !responses.contains(&(1, "sub1".into())),
            "alice event should NOT match after re-subscribe to bob"
        );

        let bob_event = Event {
            id: "e2".into(),
            pubkey: "bob".into(),
            created_at: 1000,
            kind: 23194,
            tags: vec![],
            content: String::new(),
            sig: "sig".into(),
        };
        let responses2 = registry2.match_event(&bob_event).await;
        assert!(
            responses2.contains(&(1, "sub1".into())),
            "bob event must produce Send after re-subscribe"
        );
    });
}

#[test]
fn test_registry_match_routing() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let wallet_pk = "wallet_pk";
        registry
            .subscribe(
                1,
                "sub1".into(),
                vec![Filter {
                    p_tags: Some(vec![wallet_pk.into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        let event = Event {
            id: "event1".into(),
            pubkey: "app_pk".into(),
            created_at: 1000,
            kind: 23194,
            tags: vec![Tag::P(String::from(wallet_pk), vec![])],
            content: "test".into(),
            sig: "sig".into(),
        };

        let matches = registry.match_event(&event).await;
        assert!(matches.contains(&(1, "sub1".into())));
    });
}

#[test]
fn test_registry_lazy_load() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let wallet_pk = "hibernated_pk";
        let conn_id = 42;

        seed_subscription(
            &storage,
            conn_id,
            "sub1",
            wallet_pk,
            vec![Filter {
                p_tags: Some(vec![wallet_pk.into()]),
                ..Default::default()
            }],
        )
        .await;

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let event = Event {
            id: "event1".into(),
            pubkey: "app_pk".into(),
            created_at: 1000,
            kind: 23194,
            tags: vec![Tag::P(String::from(wallet_pk), vec![])],
            content: "test".into(),
            sig: "sig".into(),
        };

        let responses = registry.match_event(&event).await;

        assert!(responses.contains(&(conn_id, "sub1".into())));
    });
}

#[test]
fn test_index_matching_grouped() {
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
        registry
            .subscribe(
                2,
                "sub1".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        let event_alice = Event {
            id: "id".into(),
            pubkey: "alice".into(),
            kind: 1,
            tags: vec![],
            content: String::new(),
            sig: String::new(),
            created_at: 1000,
        };
        let responses = registry.match_event(&event_alice).await;

        let mut grouped: Vec<_> = responses
            .iter()
            .filter(|(_, sub_id)| sub_id == "sub1")
            .map(|(id, _)| *id)
            .collect();
        grouped.sort_unstable();
        assert_eq!(
            grouped,
            vec![1, 2],
            "each connection holding the subscription gets one Send"
        );
    });
}

#[test]
fn test_registry_sync() {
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

        let data = registry.storage.data.lock().unwrap();
        assert!(data.contains_key("conn:1"));
        assert!(data.contains_key("pk:alice"));
    });
}

#[test]
fn test_registry_terminate() {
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

        registry.on_terminate(1).await;

        let data = registry.storage.data.lock().unwrap();
        assert!(!data.contains_key("conn:1"));
        assert!(!data.contains_key("pk:alice"));
        assert!(!has_subscription(&registry, 1, "sub1"));
    });
}

/// Closing the last subscription must remove `conn:` and
/// its `pk:`/`eid:`/`etag:` entries.
#[test]
fn test_unsubscribe_prunes_persisted_routing_indexes() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(
                1,
                "rpc_sub".into(),
                vec![Filter {
                    authors: Some(vec!["app-pk".into()]),
                    ids: Some(vec!["req-id".into()]),
                    e_tags: Some(vec!["req-id".into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        {
            let stored = data.lock().unwrap();
            assert!(stored.contains_key("conn:1"));
            assert!(stored.contains_key("pk:app-pk"));
            assert!(stored.contains_key("eid:req-id"));
            assert!(stored.contains_key("etag:req-id"));
        }

        registry.unsubscribe(1, "rpc_sub".into()).await;

        let keys: Vec<String> = data.lock().unwrap().keys().cloned().collect();
        assert!(
            keys.is_empty(),
            "unsubscribe left persisted state behind: {keys:?}"
        );
        assert!(!registry.has_subscriptions(1).await);
        assert_eq!(woken_by(&mut registry, "app-pk").await, Vec::<u32>::new());
    });
}

/// Unsubscribing one of two subscriptions keeps keys the other one uses.
#[test]
fn test_unsubscribe_keeps_shared_index_membership() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(1, "a".into(), vec![authors_filter("shared")])
            .await
            .unwrap();
        registry
            .subscribe(1, "b".into(), vec![authors_filter("shared")])
            .await
            .unwrap();

        registry.unsubscribe(1, "a".into()).await;

        {
            let stored = data.lock().unwrap();
            assert_eq!(stored["pk:shared"], serde_json::json!([1]));
            assert!(stored.contains_key("conn:1"));
        }

        registry.unsubscribe(1, "b".into()).await;

        let keys: Vec<String> = data.lock().unwrap().keys().cloned().collect();
        assert!(
            keys.is_empty(),
            "last unsubscribe left state behind: {keys:?}"
        );
    });
}

#[test]
fn test_registry_lazy_deletion() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut entries = HashMap::new();
        entries.insert("pk:stale".to_string(), serde_json::json!(vec![99]));
        storage.put_batch(entries).await.unwrap();

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let result = woken_by(&mut registry, "stale").await;
        assert_eq!(result, Vec::<u32>::new());

        let data = registry.storage.data.lock().unwrap();
        assert!(!data.contains_key("pk:stale"));
    });
}

#[test]
fn test_subscription_limit_exceeded() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let limits = Limits::new(65536, 0);
        let mut registry = WalletRegistry::new(storage, limits, test_now);

        let result = registry
            .subscribe(
                1,
                "sub1".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await;
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("too many subscriptions"));
    });
}

#[test]
fn test_subscribe_rejected_on_storage_failure() {
    futures::executor::block_on(async {
        let storage = MockStorage::with_fail();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let result = registry
            .subscribe(
                1,
                "sub1".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await;

        assert!(result.is_err());
        // The storage error stays in the log; the client gets a fixed text.
        assert_eq!(
            result.unwrap_err().to_string(),
            "error: could not save subscription"
        );
    });
}

#[test]
fn test_unsubscribe_graceful_on_storage_failure() {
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
        registry
            .subscribe(
                1,
                "sub2".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        registry.storage.fail_put_batch.set(true);

        registry.unsubscribe(1, "sub1".into()).await;

        assert!(
            !has_subscription(&registry, 1, "sub1"),
            "sub1 should be removed in-memory"
        );
        assert!(
            has_subscription(&registry, 1, "sub2"),
            "sub2 should still exist"
        );
    });
}

#[test]
fn test_wake_up_reads_a_numeric_pk_index() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut entries = HashMap::new();
        entries.insert("pk:single".to_string(), serde_json::json!(42));
        entries.insert(
            "conn:42".to_string(),
            serde_json::json!({
                "subscriptions": {
                    "sub1": [{"#p": ["single"]}]
                },
                "info_event": null
            }),
        );
        storage.put_batch(entries).await.unwrap();

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let ids = woken_by(&mut registry, "single").await;
        assert!(ids.contains(&42));
    });
}

#[test]
fn test_wake_up_ignores_an_unreadable_pk_index() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut entries = HashMap::new();
        entries.insert("pk:weird".to_string(), serde_json::json!("string_value"));
        storage.put_batch(entries).await.unwrap();

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let ids = woken_by(&mut registry, "weird").await;
        assert_eq!(ids, Vec::<u32>::new());
    });
}

#[test]
fn test_two_connections_same_pubkey_different_filters() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        let shared_pk = "shared_pk";

        registry
            .subscribe(
                1,
                "wallet_sub".into(),
                vec![Filter {
                    kinds: Some(vec![23194]),
                    p_tags: Some(vec![shared_pk.into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        registry
            .subscribe(
                2,
                "app_sub".into(),
                vec![Filter {
                    kinds: Some(vec![23195]),
                    authors: Some(vec![shared_pk.into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        let snapshot: HashMap<String, Value> = {
            let data = registry.storage.data.lock().unwrap();
            let pk_val = data
                .get(&format!("pk:{shared_pk}"))
                .expect("pk: entry should exist");
            let ids: Vec<u32> = serde_json::from_value(pk_val.clone()).unwrap();
            assert!(ids.contains(&1), "pk: entry should contain conn 1");
            assert!(ids.contains(&2), "pk: entry should contain conn 2");
            data.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };

        {
            let storage2 = MockStorage::new();
            storage2.put_batch(snapshot.clone()).await.unwrap();
            let mut registry2 = WalletRegistry::new(storage2, test_limits(), test_now);

            let req_event = Event {
                id: "req1".into(),
                pubkey: "app_pk".into(),
                created_at: 1000,
                kind: 23194,
                tags: vec![Tag::P(String::from(shared_pk), vec![])],
                content: "pay invoice".into(),
                sig: "sig".into(),
            };
            let responses = registry2.match_event(&req_event).await;
            // The other connection shares the routing key, not the kind.
            assert_eq!(responses, vec![(1, "wallet_sub".into())]);
        }

        {
            let storage3 = MockStorage::new();
            storage3.put_batch(snapshot).await.unwrap();
            let mut registry3 = WalletRegistry::new(storage3, test_limits(), test_now);

            let resp_event = Event {
                id: "resp1".into(),
                pubkey: shared_pk.into(),
                created_at: 1000,
                kind: 23195,
                tags: vec![Tag::P(String::from("app_pk"), vec![])],
                content: "paid".into(),
                sig: "sig".into(),
            };
            let responses2 = registry3.match_event(&resp_event).await;
            // The other connection shares the routing key, not the kind.
            assert_eq!(responses2, vec![(2, "app_sub".into())]);
        }
    });
}

#[test]
fn test_subscribe_same_subscription_twice_is_idempotent() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();

        let event = crate::common::test_helpers::test_event("e1", "pk", 23194, vec![], 0);
        assert_eq!(
            registry.match_event(&event).await,
            vec![(1, "s1".to_string())]
        );
    });
}

#[test]
fn test_unsubscribe_clears_live_index_and_conn_state() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();
        assert!(data.lock().unwrap().contains_key("pk:pk"));

        registry.unsubscribe(1, "s1".into()).await;

        assert!(
            !registry.index.pk_index.contains_key("pk"),
            "orphan live pk index left behind"
        );
        assert!(
            !data.lock().unwrap().contains_key("conn:1"),
            "empty conn state left behind"
        );
    });
}

#[test]
fn test_match_event_delivers_to_every_connection_of_a_subscription() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        // Two clients holding the same subscription (e.g. an app that
        // reconnected before its old socket reported the close).
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();
        registry
            .subscribe(2, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();

        let event = crate::common::test_helpers::test_event("e1", "pk", 23194, vec![], 0);
        let mut targets = registry.match_event(&event).await;
        targets.sort();
        assert_eq!(
            targets,
            vec![(1, "s1".to_string()), (2, "s1".to_string())],
            "a later connection must not silence the earlier one"
        );
    });
}

#[test]
fn test_match_event_delivers_to_connections_with_different_sub_ids() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        // A wallet shared by two apps: each app subscribes with its own id.
        registry
            .subscribe(1, "app_a".into(), vec![authors_filter("wallet")])
            .await
            .unwrap();
        registry
            .subscribe(2, "app_b".into(), vec![authors_filter("wallet")])
            .await
            .unwrap();

        let event = crate::common::test_helpers::test_event("r1", "wallet", 23195, vec![], 0);
        let mut targets = registry.match_event(&event).await;
        targets.sort();
        assert_eq!(
            targets,
            vec![(1, "app_a".to_string()), (2, "app_b".to_string())],
            "every matching subscription must receive the event"
        );
    });
}

#[test]
fn test_match_event_delivers_once_per_connection_per_sub_id() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        // Both filters match the same event and belong to the same connection
        // and subscription: the connection must still get one message.
        registry
            .subscribe(
                1,
                "s1".into(),
                vec![
                    authors_filter("pk"),
                    Filter {
                        kinds: Some(vec![23194]),
                        ..Default::default()
                    },
                ],
            )
            .await
            .unwrap();

        let event = crate::common::test_helpers::test_event("e1", "pk", 23194, vec![], 0);
        assert_eq!(
            registry.match_event(&event).await,
            vec![(1, "s1".to_string())]
        );
    });
}

#[test]
fn test_subscribe_rejects_routing_key_budget_overrun() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let limits = Limits {
            max_routing_keys_per_connection: 5,
            ..test_limits()
        };
        let mut registry = WalletRegistry::new(storage, limits, test_now);

        let filter = |suffix: &str| Filter {
            authors: Some((0..4).map(|i| format!("{suffix}-{i}")).collect()),
            kinds: Some(vec![23194]),
            ..Default::default()
        };

        // 4 routing keys (one per author) against a budget of 5.
        registry
            .subscribe(1, "s1".into(), vec![filter("a")])
            .await
            .unwrap();

        let keys_before = data.lock().unwrap().len();
        let err = registry
            .subscribe(1, "s2".into(), vec![filter("b")])
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("too many routing keys"),
            "unexpected error: {err}"
        );

        assert_eq!(
            data.lock().unwrap().len(),
            keys_before,
            "a rejected subscription must not write anything"
        );
        assert!(registry.index.has_subscription(1, "s1"));
        assert!(
            !registry.index.has_subscription(1, "s2"),
            "a rejected subscription must not stay in the index"
        );
    });
}

#[test]
fn test_wake_up_prunes_stale_ids() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        // conn 7 exists, conn 99 was terminated without cleaning the index.
        seed_subscription(&storage, 7, "s1", "pk", vec![authors_filter("pk")]).await;
        data.lock()
            .unwrap()
            .insert("pk:pk".into(), serde_json::json!([7, 99]));

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        assert_eq!(woken_by(&mut registry, "pk").await, vec![7]);
        assert_eq!(data.lock().unwrap()["pk:pk"], serde_json::json!([7]));
    });
}

#[test]
fn test_on_terminate_handles_numeric_pk_index() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        seed_subscription(&storage, 42, "s1", "pk", vec![authors_filter("pk")]).await;
        data.lock()
            .unwrap()
            .insert("pk:pk".into(), serde_json::json!(42));

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        assert!(registry.has_subscriptions(42).await);
        registry.on_terminate(42).await;

        assert!(!data.lock().unwrap().contains_key("pk:pk"));
    });
}

#[test]
fn test_on_terminate_rewrites_shared_pk_index() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        seed_subscription(&storage, 1, "s1", "pk", vec![authors_filter("pk")]).await;
        seed_subscription(&storage, 2, "s2", "pk", vec![authors_filter("pk")]).await;
        data.lock()
            .unwrap()
            .insert("pk:pk".into(), serde_json::json!([1, 2]));

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        assert!(registry.has_subscriptions(2).await);
        registry.on_terminate(2).await;

        assert_eq!(data.lock().unwrap()["pk:pk"], serde_json::json!([1]));
    });
}

#[test]
fn test_on_terminate_ignores_missing_pk_index() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        seed_subscription(&storage, 3, "s1", "ghost", vec![authors_filter("ghost")]).await;
        // The pk index entry is gone even though the connection state remains.
        data.lock().unwrap().remove("pk:ghost");

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        assert!(registry.has_subscriptions(3).await);
        registry.on_terminate(3).await;

        assert!(!data.lock().unwrap().contains_key("conn:3"));
    });
}

#[test]
fn test_sync_merges_numeric_existing_pk_index() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        data.lock()
            .unwrap()
            .insert("pk:pk".into(), serde_json::json!(42));

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        registry
            .subscribe(9, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();

        assert_eq!(data.lock().unwrap()["pk:pk"], serde_json::json!([42, 9]));
    });
}

#[test]
fn test_sync_ignores_unparseable_pk_index() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        data.lock()
            .unwrap()
            .insert("pk:pk".into(), serde_json::json!("garbage"));

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        registry
            .subscribe(9, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();

        assert_eq!(data.lock().unwrap()["pk:pk"], serde_json::json!([9]));
    });
}

#[test]
fn test_subscribe_enforces_max_subscriptions() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), Limits::new(65536, 2), test_now);
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();
        registry
            .subscribe(1, "s2".into(), vec![authors_filter("pk")])
            .await
            .unwrap();

        let err = registry
            .subscribe(1, "s3".into(), vec![authors_filter("pk")])
            .await
            .expect_err("third subscription exceeds the limit of 2");
        assert!(err.to_string().contains("too many subscriptions"), "{err}");
    });
}

#[test]
fn test_on_terminate_keeps_numeric_pk_index_for_other_connections() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        seed_subscription(&storage, 42, "s1", "pk", vec![authors_filter("pk")]).await;
        // Legacy single-value index pointing at a different connection.
        data.lock()
            .unwrap()
            .insert("pk:pk".into(), serde_json::json!(99));

        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        assert!(registry.has_subscriptions(42).await);
        registry.on_terminate(42).await;

        assert_eq!(
            data.lock().unwrap().get("pk:pk"),
            Some(&serde_json::json!([99])),
            "terminating one connection must keep the others indexed"
        );
    });
}

// ── `#e` / `ids`-only routing ──

fn e_tag_filter(kind: u64, event_id: &str) -> Filter {
    Filter {
        kinds: Some(vec![kind]),
        e_tags: Some(vec![event_id.into()]),
        ..Default::default()
    }
}

fn ids_filter(event_id: &str) -> Filter {
    Filter {
        ids: Some(vec![event_id.into()]),
        ..Default::default()
    }
}

fn response_event(id: &str, e_tag: &str) -> Event {
    crate::common::test_helpers::test_event(
        id,
        "wallet",
        23195,
        vec![
            Tag::P(String::from("app"), vec![]),
            Tag::E(e_tag.into(), vec![]),
        ],
        1000,
    )
}

#[test]
fn test_e_tag_only_filter_routes_live() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "sub-e".into(), vec![e_tag_filter(23195, "req1")])
            .await
            .unwrap();

        let responses = registry.match_event(&response_event("resp1", "req1")).await;
        assert_eq!(responses, vec![(1, "sub-e".into())]);
        assert!(
            registry
                .storage
                .data
                .lock()
                .unwrap()
                .contains_key("etag:req1"),
            "the #e index must be persisted for hibernation"
        );
    });
}

#[test]
fn test_e_tag_only_filter_requires_matching_kind() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "sub-e".into(), vec![e_tag_filter(23195, "req1")])
            .await
            .unwrap();

        // Same `e` tag, different kind: the full filter must still match.
        let deletion = crate::common::test_helpers::test_event(
            "del1",
            "wallet",
            5,
            vec![Tag::E("req1".into(), vec![])],
            1000,
        );
        assert_eq!(registry.match_event(&deletion).await, []);
    });
}

#[test]
fn test_e_tag_only_filter_survives_hibernation() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "sub-e".into(), vec![e_tag_filter(23195, "req1")])
            .await
            .unwrap();

        let mut restarted = simulate_hibernation(&registry.storage).await;
        let responses = restarted
            .match_event(&response_event("resp1", "req1"))
            .await;

        assert!(responses.contains(&(1, "sub-e".into())));
    });
}

#[test]
fn test_ids_only_filter_routes_live() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "sub-id".into(), vec![ids_filter("resp1")])
            .await
            .unwrap();

        let responses = registry.match_event(&response_event("resp1", "req1")).await;
        assert_eq!(responses, vec![(1, "sub-id".into())]);
        assert!(
            registry
                .storage
                .data
                .lock()
                .unwrap()
                .contains_key("eid:resp1"),
            "the ids index must be persisted for hibernation"
        );
    });
}

#[test]
fn test_ids_only_filter_survives_hibernation() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "sub-id".into(), vec![ids_filter("resp1")])
            .await
            .unwrap();

        let mut restarted = simulate_hibernation(&registry.storage).await;
        let responses = restarted
            .match_event(&response_event("resp1", "req1"))
            .await;

        assert!(responses.contains(&(1, "sub-id".into())));
    });
}

#[test]
fn test_unsubscribe_stops_secondary_index_routing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "sub-e".into(), vec![e_tag_filter(23195, "req1")])
            .await
            .unwrap();
        registry
            .subscribe(1, "sub-id".into(), vec![ids_filter("resp1")])
            .await
            .unwrap();

        registry.unsubscribe(1, "sub-e".into()).await;
        registry.unsubscribe(1, "sub-id".into()).await;

        let responses = registry.match_event(&response_event("resp1", "req1")).await;
        assert!(
            responses.is_empty(),
            "unsubscribed indexes must not deliver"
        );
    });
}

#[test]
fn test_unsubscribe_keeps_other_subscription_in_same_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "sub-a".into(), vec![e_tag_filter(23195, "req1")])
            .await
            .unwrap();
        registry
            .subscribe(1, "sub-b".into(), vec![e_tag_filter(23195, "req1")])
            .await
            .unwrap();

        registry.unsubscribe(1, "sub-a".into()).await;

        let responses = registry.match_event(&response_event("resp1", "req1")).await;
        assert_eq!(responses, vec![(1, "sub-b".into())]);
    });
}

#[test]
fn test_unsubscribe_prunes_secondary_index_keys() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "sub-e".into(), vec![e_tag_filter(23195, "req1")])
            .await
            .unwrap();
        registry
            .subscribe(1, "sub-id".into(), vec![ids_filter("resp1")])
            .await
            .unwrap();

        assert!(registry.index.e_index.contains_key("req1"));
        assert!(registry.index.id_index.contains_key("resp1"));

        registry.unsubscribe(1, "sub-e".into()).await;
        assert!(
            registry.index.e_index.is_empty(),
            "an index key with no subscribers must be pruned"
        );
        assert!(registry.index.id_index.contains_key("resp1"));

        registry.unsubscribe(1, "sub-id".into()).await;
        assert!(
            registry.index.id_index.is_empty(),
            "an index key with no subscribers must be pruned"
        );
    });
}

// ── subscription limit vs. NIP-01 replace semantics ──

#[test]
fn test_subscribe_replaces_existing_subscription_at_limit() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), Limits::new(65536, 1), test_now);
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("alice")])
            .await
            .unwrap();

        // At the limit, reusing the same sub_id replaces the subscription
        // instead of being rejected (NIP-01).
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("bob")])
            .await
            .expect("re-REQ of an existing sub_id must replace it at the limit");

        assert_eq!(registry.index.sub_count(1), 1, "replace must not add a sub");
        assert!(has_subscription(&registry, 1, "s1"));

        let alice = crate::common::test_helpers::test_event("e1", "alice", 23194, vec![], 0);
        assert!(
            registry.match_event(&alice).await.is_empty(),
            "the replaced filter must no longer route"
        );
        let bob = crate::common::test_helpers::test_event("e2", "bob", 23194, vec![], 0);
        assert_eq!(
            registry.match_event(&bob).await,
            vec![(1, "s1".to_string())],
            "the new filter must route"
        );
    });
}

// ── replacing a subscription prunes the routing keys it no longer uses ──

/// A re-REQ with new filters takes the connection out of every `pk:`, `eid:`
/// and `etag:` key that only the old filters used. Without this a client can
/// grow storage without bound by re-sending one `sub_id` with fresh values.
#[test]
fn test_replacing_subscription_prunes_unused_routing_keys() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);

        let filter = |pk: &str, id: &str| Filter {
            authors: Some(vec![pk.into()]),
            ids: Some(vec![id.into()]),
            e_tags: Some(vec![id.into()]),
            ..Default::default()
        };
        registry
            .subscribe(1, "s".into(), vec![filter("old-pk", "old-id")])
            .await
            .unwrap();
        registry
            .subscribe(1, "s".into(), vec![filter("new-pk", "new-id")])
            .await
            .unwrap();

        let mut keys = stored_keys(&registry.storage);
        keys.sort();
        assert_eq!(
            keys,
            vec!["conn:1", "eid:new-id", "etag:new-id", "pk:new-pk"]
        );
        assert_eq!(woken_by(&mut registry, "old-pk").await, Vec::<u32>::new());
        assert_eq!(woken_by(&mut registry, "new-pk").await, vec![1]);
    });
}

/// A key the connection's other subscription still uses keeps its
/// membership, and another connection's membership is never touched.
#[test]
fn test_replacing_subscription_keeps_keys_still_in_use() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(1, "a".into(), vec![authors_filter("shared")])
            .await
            .unwrap();
        registry
            .subscribe(1, "b".into(), vec![authors_filter("shared")])
            .await
            .unwrap();
        registry
            .subscribe(2, "a".into(), vec![authors_filter("other")])
            .await
            .unwrap();
        registry
            .subscribe(1, "c".into(), vec![authors_filter("other")])
            .await
            .unwrap();

        registry
            .subscribe(1, "a".into(), vec![authors_filter("fresh")])
            .await
            .unwrap();
        registry
            .subscribe(1, "c".into(), vec![authors_filter("fresh")])
            .await
            .unwrap();

        let stored = data.lock().unwrap();
        assert_eq!(
            stored["pk:shared"],
            serde_json::json!([1]),
            "still used by b"
        );
        assert_eq!(
            stored["pk:other"],
            serde_json::json!([2]),
            "conn 2 keeps it"
        );
        assert_eq!(stored["pk:fresh"], serde_json::json!([1]));
    });
}

/// The leak as a client would see it: after replacing and then closing the
/// connection, nothing of it is left in storage.
#[test]
fn test_terminate_after_replacing_subscription_leaves_nothing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);

        for pk in ["pk-1", "pk-2", "pk-3"] {
            registry
                .subscribe(1, "s".into(), vec![authors_filter(pk)])
                .await
                .unwrap();
        }
        registry.on_terminate(1).await;

        let keys = stored_keys(&registry.storage);
        assert!(keys.is_empty(), "terminate left state behind: {keys:?}");
    });
}

/// When the new snapshot cannot be saved, the persisted `conn:` state still
/// holds the old filters, so the old keys must keep the connection too.
#[test]
fn test_failed_replace_keeps_old_routing_keys() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(1, "s".into(), vec![authors_filter("old-pk")])
            .await
            .unwrap();
        registry.storage.fail_put_batch.set(true);
        assert!(registry
            .subscribe(1, "s".into(), vec![authors_filter("new-pk")])
            .await
            .is_err());

        assert_eq!(data.lock().unwrap()["pk:old-pk"], serde_json::json!([1]));
    });
}

#[test]
fn test_subscribe_new_subscription_at_limit_is_rejected() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), Limits::new(65536, 1), test_now);
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("alice")])
            .await
            .unwrap();

        let err = registry
            .subscribe(1, "s2".into(), vec![authors_filter("bob")])
            .await
            .expect_err("a new sub_id must still respect the limit");
        assert!(err.to_string().contains("too many subscriptions"), "{err}");
    });
}

#[test]
fn test_has_subscriptions_reports_live_state() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        assert!(
            !registry.has_subscriptions(1).await,
            "an unknown connection holds nothing"
        );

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
        assert!(registry.has_subscriptions(1).await);

        registry.unsubscribe(1, "sub1".into()).await;
        assert!(
            !registry.has_subscriptions(1).await,
            "closing the last subscription leaves nothing"
        );
    });
}

#[test]
fn test_has_subscriptions_reads_persisted_state() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        seed_subscription(
            &storage,
            7,
            "sub1",
            "alice",
            vec![Filter {
                authors: Some(vec!["alice".into()]),
                ..Default::default()
            }],
        )
        .await;

        let mut registry = simulate_hibernation(&storage).await;
        assert!(
            registry.has_subscriptions(7).await,
            "a hibernated wallet still holds its subscription"
        );
    });
}

/// Counts the storage operations a registry issues, so a test can prove a
/// message that changes nothing writes nothing.
#[test]
fn test_close_for_an_unknown_subscription_touches_no_storage() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry
            .subscribe(
                1,
                "known".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        // A `CLOSE` for a subscription this connection never had changes
        // nothing, so it must not rewrite the connection snapshot: repeating
        // it is otherwise a cheap way to charge the whole routing index.
        let ops = registry.storage.ops.clone();
        registry.storage.reset_ops();
        registry.unsubscribe(1, "missing".into()).await;
        assert_eq!(ops.get(), 0, "an unknown CLOSE must not touch storage");

        // The counter does see real work: closing a subscription that exists
        // rewrites the snapshot and prunes the index.
        registry.unsubscribe(1, "known".into()).await;
        assert!(
            ops.get() > 0,
            "closing a live subscription must persist the change"
        );
    });
}

// ── persisting more keys than one storage call takes ──

/// A Durable Object `put` takes at most 128 entries, and one connection may
/// reference up to `max_routing_keys_per_connection` (1000) keys. `MockStorage`
/// refuses an oversized put the way production does.
#[test]
fn test_subscribe_persists_more_keys_than_one_storage_batch() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let filters: Vec<Filter> = (0..20)
            .map(|f| Filter {
                authors: Some((0..10).map(|a| format!("pk-{f}-{a}")).collect()),
                ..Default::default()
            })
            .collect();

        registry
            .subscribe(1, "s".into(), filters)
            .await
            .expect("200 routing keys are within the limits");

        let keys = stored_keys(&registry.storage);
        assert_eq!(keys.iter().filter(|k| k.starts_with("pk:")).count(), 200);
        assert!(keys.contains(&"conn:1".to_string()));

        let mut woken = simulate_hibernation(&registry.storage).await;
        assert_eq!(woken_by(&mut woken, "pk-19-9").await, vec![1]);
    });
}

/// A subscription whose state could not be saved was answered with `CLOSED`,
/// so it must not deliver events or count toward the limits afterwards.
#[test]
fn test_failed_new_subscription_is_not_live() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "kept".into(), vec![authors_filter("alice")])
            .await
            .unwrap();
        registry.storage.fail_put_batch.set(true);

        assert!(registry
            .subscribe(1, "lost".into(), vec![authors_filter("bob")])
            .await
            .is_err());

        assert!(!has_subscription(&registry, 1, "lost"));
        assert_eq!(registry.index.sub_count(1), 1);
        let bob = crate::common::test_helpers::test_event("e1", "bob", 23194, vec![], 0);
        assert_eq!(registry.match_event(&bob).await, []);
    });
}

/// A replacement that could not be saved leaves the previous filters live, the
/// same ones the stored `conn:` state still holds.
#[test]
fn test_failed_replace_keeps_previous_filters_live() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), vec![authors_filter("alice")])
            .await
            .unwrap();
        registry.storage.fail_put_batch.set(true);

        assert!(registry
            .subscribe(1, "s".into(), vec![authors_filter("bob")])
            .await
            .is_err());

        let alice = crate::common::test_helpers::test_event("e1", "alice", 23194, vec![], 0);
        assert_eq!(
            registry.match_event(&alice).await,
            vec![(1, "s".to_string())]
        );
        let bob = crate::common::test_helpers::test_event("e2", "bob", 23194, vec![], 0);
        assert_eq!(registry.match_event(&bob).await, []);
    });
}

/// Every put is a billed storage operation, so `put_all` fills each batch to
/// the limit rather than splitting more than it has to.
#[test]
fn test_put_all_uses_the_fewest_full_batches() {
    futures::executor::block_on(async {
        let registry = WalletRegistry::new(CountingStorage::new(), test_limits(), test_now);
        let entries = (0..300)
            .map(|i| (format!("k{i}"), serde_json::json!(i)))
            .collect();

        registry.put_all(entries).await.unwrap();

        let mut sizes = registry.storage.put_sizes.borrow().clone();
        sizes.sort_unstable();
        assert_eq!(sizes, vec![44, MAX_STORAGE_BATCH, MAX_STORAGE_BATCH]);
        assert_eq!(registry.storage.inner.data.lock().unwrap().len(), 300);
    });
}

/// `sync()` reads a connection's routing keys in batches, not one call per
/// key: 300 keys are three reads and three writes.
#[test]
fn test_sync_reads_routing_keys_in_full_batches() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(CountingStorage::new(), test_limits(), test_now);
        let filters = hex_authors((0..300).map(|i| format!("k{i}")));

        registry.subscribe(1, "s".into(), filters).await.unwrap();

        // One read of `conn:1` (a connection with no subscription in memory is
        // loaded before saving), three reads and three writes of 128 at most.
        assert_eq!(registry.storage.ops.get(), 7);
        let data = registry.storage.inner.data.lock().unwrap();
        assert_eq!(data.keys().filter(|k| k.starts_with("pk:")).count(), 300);
    });
}

/// Leaving more routing keys than one storage call takes still removes the
/// connection from all of them, and keeps the other members of a shared key.
#[test]
fn test_leaving_more_keys_than_one_call_takes_removes_every_membership() {
    futures::executor::block_on(async {
        for terminate in [true, false] {
            let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
            let shared = hex_authors(std::iter::once("shared".to_string()));
            registry.subscribe(2, "s".into(), shared).await.unwrap();
            let many = hex_authors((0..200).map(|i| format!("k{i}")).chain(["shared".into()]));
            registry.subscribe(1, "s".into(), many).await.unwrap();

            if terminate {
                registry.on_terminate(1).await;
            } else {
                registry.unsubscribe(1, "s".into()).await;
            }

            let shared_key = format!("pk:{}", crate::common::test_helpers::hex_key("shared"));
            let mut keys = stored_keys(&registry.storage);
            keys.sort();
            assert_eq!(keys, vec!["conn:2".to_string(), shared_key.clone()]);
            let data = registry.storage.data.lock().unwrap();
            assert_eq!(data.get(&shared_key), Some(&serde_json::json!([2])));
        }
    });
}

/// A routing key that cannot be read is not taken as empty: writing this
/// connection alone would drop every other connection listed there.
#[test]
fn test_failed_read_does_not_overwrite_other_connections() {
    futures::executor::block_on(async {
        let fail_reads = std::rc::Rc::new(std::cell::Cell::new(false));
        let storage = ReadFailure {
            inner: MockStorage::new(),
            fail_reads: std::rc::Rc::clone(&fail_reads),
            prefix: "",
        };
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let alice = hex_authors(std::iter::once("alice".to_string()));
        registry
            .subscribe(2, "s".into(), alice.clone())
            .await
            .unwrap();

        fail_reads.set(true);
        let refused = registry.subscribe(1, "s".into(), alice).await;
        fail_reads.set(false);

        assert!(refused.is_err());
        assert!(!registry.index.has_subscription(1, "s"));
        let key = format!("pk:{}", crate::common::test_helpers::hex_key("alice"));
        let data = registry.storage.inner.data.lock().unwrap();
        assert_eq!(data.get(&key), Some(&serde_json::json!([2])));
        assert!(!data.contains_key("conn:1"));
    });
}

// ── connections whose socket is gone without a close event ──

fn live(ids: &[u32]) -> HashSet<u32> {
    ids.iter().copied().collect()
}

/// After a deploy the old sockets are gone and no close event ever arrives,
/// so their `conn:` state and routing memberships have to be found and
/// removed by comparing storage with the sockets that still exist.
#[test]
fn test_prune_orphaned_connections_removes_state_without_a_socket() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), vec![authors_filter("alice")])
            .await
            .unwrap();
        registry
            .subscribe(2, "s".into(), vec![authors_filter("bob")])
            .await
            .unwrap();
        // A fresh instance: nothing of either connection is in memory.
        let mut registry = simulate_hibernation(&registry.storage).await;

        assert_eq!(
            registry.prune_orphaned_connections(&live(&[2]), 3600).await,
            1
        );

        let keys = stored_keys(&registry.storage);
        assert!(!keys.contains(&"conn:1".to_string()));
        assert!(
            !keys.contains(&"pk:alice".to_string()),
            "routing memberships go too"
        );
        assert!(keys.contains(&"conn:2".to_string()));
        assert!(keys.contains(&"pk:bob".to_string()));
        assert_eq!(woken_by(&mut registry, "bob").await, vec![2]);
    });
}

#[test]
fn test_prune_orphaned_connections_runs_at_most_once_per_interval() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        assert_eq!(
            registry.prune_orphaned_connections(&live(&[]), 3600).await,
            0
        );

        registry
            .subscribe(1, "s".into(), vec![authors_filter("alice")])
            .await
            .unwrap();
        set_test_time(1_700_003_599);
        assert_eq!(
            registry.prune_orphaned_connections(&live(&[]), 3600).await,
            0,
            "the last full pass was less than an interval ago"
        );
        set_test_time(1_700_003_600);
        assert_eq!(
            registry.prune_orphaned_connections(&live(&[]), 3600).await,
            1
        );
    });
}

#[test]
fn test_prune_orphaned_connections_zero_interval_disables_it() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), vec![authors_filter("alice")])
            .await
            .unwrap();
        assert_eq!(registry.prune_orphaned_connections(&live(&[]), 0).await, 0);
        assert!(stored_keys(&registry.storage).contains(&"conn:1".to_string()));
    });
}

/// One pass removes a bounded number; an unfinished pass does not count as
/// a full one, so the next alarm continues instead of waiting an interval.
#[test]
fn test_prune_orphaned_connections_is_bounded_and_resumes() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let total = u32::try_from(ORPHAN_SWEEP_LIMIT).unwrap() + 2;
        for id in 0..total {
            registry
                .subscribe(id, "s".into(), vec![authors_filter(&format!("pk{id}"))])
                .await
                .unwrap();
        }
        let mut registry = simulate_hibernation(&registry.storage).await;

        assert_eq!(
            registry.prune_orphaned_connections(&live(&[]), 3600).await,
            ORPHAN_SWEEP_LIMIT
        );
        assert_eq!(
            registry.prune_orphaned_connections(&live(&[]), 3600).await,
            2
        );
        assert_eq!(
            registry.prune_orphaned_connections(&live(&[]), 3600).await,
            0
        );
        assert!(stored_keys(&registry.storage)
            .iter()
            .all(|key| !key.starts_with("conn:") && !key.starts_with("pk:")));
    });
}

/// The listing pages through `conn:`: an orphan sitting past the first full
/// page of live connections must still be found.
#[test]
fn test_prune_orphaned_connections_reads_past_the_first_page() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        for id in 0..130u32 {
            registry
                .subscribe(id, "s".into(), vec![authors_filter(&format!("pk{id}"))])
                .await
                .unwrap();
        }
        let mut registry = simulate_hibernation(&registry.storage).await;
        // Keys list as text, so `conn:99` is on the second page of 128.
        let alive: HashSet<u32> = (0..130).filter(|id| *id != 99).collect();

        assert_eq!(registry.prune_orphaned_connections(&alive, 3600).await, 1);
        assert!(!stored_keys(&registry.storage).contains(&"conn:99".to_string()));
    });
}

#[test]
fn test_routing_keys_share_one_copy_of_a_subscription() {
    let mut index = WalletIndex::new();
    let filters = vec![Filter {
        kinds: Some(vec![23195]),
        authors: Some((0..10).map(|i| format!("author{i}")).collect()),
        p_tags: Some((0..10).map(|i| format!("payee{i}")).collect()),
        ..Default::default()
    }];
    for conn in 1..=100 {
        index.subscribe(conn, "s".into(), filters.clone());
    }

    assert_eq!(index.subscriptions.len(), 1);
    assert_eq!(index.handles.len(), 1);
    let handle = index.handles[&("s".to_string(), filters)];
    assert_eq!(index.subscriptions[&handle].conns.len(), 100);
    assert_eq!(index.pk_index.len(), 20);
    assert!(index
        .pk_index
        .values()
        .all(|handles| *handles == HashSet::from([handle])));

    for conn in 1..=100 {
        index.unsubscribe(conn, "s".into());
    }
    assert!(index.subscriptions.is_empty());
    assert!(index.handles.is_empty());
    assert!(index.pk_index.is_empty());
}

fn hex_authors(labels: impl Iterator<Item = String>) -> Vec<Filter> {
    vec![Filter {
        kinds: Some(vec![23195]),
        authors: Some(
            labels
                .map(|l| crate::common::test_helpers::hex_key(&l))
                .collect(),
        ),
        ..Default::default()
    }]
}

#[test]
fn test_subscription_state_over_the_size_cap_is_refused_before_saving() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);

        // ~67 bytes per author value: 900 fit in 64 KiB, 1000 do not.
        let fits = hex_authors((0..900).map(|i| format!("a{i}")));
        assert!(registry.subscribe(1, "fits".into(), fits).await.is_ok());
        let before = stored_keys(&registry.storage).len();

        let too_big = hex_authors((0..1000).map(|i| format!("b{i}")));
        let err = registry
            .subscribe(2, "big".into(), too_big)
            .await
            .unwrap_err()
            .to_string();

        assert!(err.starts_with("error: subscriptions too large"), "{err}");
        assert_eq!(
            stored_keys(&registry.storage).len(),
            before,
            "nothing may be written"
        );
        assert!(!registry.index.has_subscription(2, "big"));
    });
}

/// After a save that committed only in part, storage holds what it held
/// before the `REQ`: the client was told the subscription is closed.
#[test]
fn test_failed_save_leaves_storage_as_it_was() {
    futures::executor::block_on(async {
        for fail_conn_put in [true, false] {
            let fail = std::rc::Rc::new(std::cell::Cell::new(None));
            let storage = PartialFailure {
                inner: MockStorage::new(),
                fail_conn_put: std::rc::Rc::clone(&fail),
            };
            let data = storage.inner.data.clone();
            let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
            let old = hex_authors(std::iter::once("kept".to_string()));
            registry.subscribe(1, "old".into(), old).await.unwrap();
            let snapshot_before = data.lock().unwrap().get("conn:1").cloned();

            // 200 new keys: the save is split over two puts, one of which fails.
            fail.set(Some(fail_conn_put));
            let new = hex_authors((0..200).map(|i| format!("new{i}")));
            assert!(registry.subscribe(1, "new".into(), new).await.is_err());
            fail.set(None);

            let data = data.lock().unwrap();
            let kept = format!("pk:{}", crate::common::test_helpers::hex_key("kept"));
            assert_eq!(data.get(&kept), Some(&serde_json::json!([1])));
            let leftovers: Vec<&String> = data
                .keys()
                .filter(|k| k.starts_with("pk:") && **k != kept)
                .collect();
            assert!(
                leftovers.is_empty(),
                "fail_conn_put={fail_conn_put}: {leftovers:?}"
            );
            assert_eq!(
                data.get("conn:1"),
                snapshot_before.as_ref(),
                "fail_conn_put={fail_conn_put}"
            );
        }
    });
}

/// Storage cannot hold an integer past 2^53 - 1, so a filter with one is
/// refused and nothing of it is stored.
#[test]
fn test_filter_with_unsafe_integer_is_refused_and_not_stored() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let mut filters = hex_authors(std::iter::once("wallet".to_string()));
        filters[0].until = Some(9_007_199_254_740_992);

        assert!(registry.subscribe(1, "big".into(), filters).await.is_err());

        assert!(!has_subscription(&registry, 1, "big"));
        assert_eq!(
            data.lock().unwrap().keys().cloned().collect::<Vec<_>>(),
            Vec::<String>::new()
        );
    });
}

/// State of exactly `MAX_CONN_STATE_BYTES` is accepted; one byte more is not.
#[test]
fn test_subscription_state_size_cap_boundary() {
    futures::executor::block_on(async {
        let size = |sub_id: &str, filters: &Vec<Filter>| {
            conn_state(&HashMap::from([(sub_id.to_string(), filters.clone())]))
                .to_string()
                .len()
        };
        // 900 authors are well under the cap (see the test above); 1100 are
        // well over it, which bounds the search.
        let mut authors = 900;
        while authors < 1_100
            && size("", &hex_authors((0..=authors).map(|i| format!("c{i}")))) < MAX_CONN_STATE_BYTES
        {
            authors += 1;
        }
        assert!(authors < 1_100, "no author count reaches the cap");
        let filters = hex_authors((0..authors).map(|i| format!("c{i}")));
        let pad = MAX_CONN_STATE_BYTES - size("", &filters);
        let exact = "x".repeat(pad);
        assert_eq!(size(&exact, &filters), MAX_CONN_STATE_BYTES);

        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let over = format!("{exact}y");
        assert!(registry.subscribe(1, over, filters.clone()).await.is_err());
        assert!(registry.subscribe(1, exact, filters).await.is_ok());
    });
}

#[test]
fn test_failed_orphan_listing_is_not_recorded_as_a_pass() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let (storage, fail) = ListFailure::new();
        let data = storage.inner.data.clone();
        data.lock()
            .unwrap()
            .insert("conn:5".into(), serde_json::json!({"subscriptions": {}}));
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let none_live = HashSet::new();

        fail.set(Some(1));
        assert_eq!(
            registry.prune_orphaned_connections(&none_live, 3600).await,
            0
        );
        assert!(!data.lock().unwrap().contains_key(ORPHAN_SWEEP_KEY));

        fail.set(None);
        assert_eq!(
            registry.prune_orphaned_connections(&none_live, 3600).await,
            1
        );
    });
}

/// A stored id past `u32::MAX` is dropped rather than truncated: `2^32 + 1`
/// truncated is `1`, which would route events to an unrelated connection.
#[test]
fn test_parse_conn_ids_drops_ids_that_do_not_fit_u32() {
    let past_max = u64::from(u32::MAX) + 2;
    assert_eq!(
        parse_conn_ids(&serde_json::json!([7, past_max, u32::MAX])),
        vec![7, u32::MAX]
    );
    assert_eq!(
        parse_conn_ids(&serde_json::json!(past_max)),
        Vec::<u32>::new()
    );
    assert_eq!(parse_conn_ids(&serde_json::json!(3)), vec![3]);
}

// ── loading routing keys for an event ──

fn hex_pk(label: &str) -> String {
    crate::common::test_helpers::hex_key(label)
}

/// One filter over the given authors, any kind.
fn authors_of(labels: &[&str]) -> Vec<Filter> {
    vec![Filter {
        authors: Some(labels.iter().map(|l| hex_pk(l)).collect()),
        ..Default::default()
    }]
}

/// A request to `wallet` that also references one event, so it touches
/// `pk:<app>`, `pk:<wallet>`, `eid:<id>` and `etag:<ref>`.
fn request_to(wallet: &str) -> Event {
    crate::common::test_helpers::test_event(
        "req",
        &hex_pk("app"),
        23194,
        vec![
            Tag::P(hex_pk(wallet), vec![]),
            Tag::E(hex_pk("ref"), vec![]),
        ],
        1_000,
    )
}

/// After a wake, the event's routing keys are read in one call and the
/// connections they list in another, however many there are.
#[test]
fn test_event_after_wake_reads_keys_and_connections_in_two_calls() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        for id in 1..=3 {
            let filters = authors_of(&["app", "wallet"]);
            registry.subscribe(id, "s".into(), filters).await.unwrap();
        }
        let data = registry.storage.data.lock().unwrap().clone();
        let counting = CountingStorage::new();
        counting.inner.data.lock().unwrap().extend(data);
        let mut registry = WalletRegistry::new(counting, test_limits(), test_now);

        let responses = registry.match_event(&request_to("wallet")).await;

        assert_eq!(registry.storage.ops.get(), 2);
        let mut sent: Vec<u32> = responses.iter().map(|t| t.0).collect();
        sent.sort_unstable();
        assert_eq!(sent, vec![1, 2, 3]);
    });
}

/// A `conn:` that cannot be read is not a connection that is gone: its
/// membership stays, and the next event reaches it once reads work again.
#[test]
fn test_unreadable_connection_is_not_pruned_from_its_routing_key() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let filters = authors_of(&["app"]);
        registry.subscribe(1, "s".into(), filters).await.unwrap();
        let fail_reads = std::rc::Rc::new(std::cell::Cell::new(true));
        let storage = ReadFailure {
            inner: MockStorage::new(),
            fail_reads: std::rc::Rc::clone(&fail_reads),
            prefix: "conn:",
        };
        let data = registry.storage.data.lock().unwrap().clone();
        storage.inner.data.lock().unwrap().extend(data);
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);

        registry.match_event(&request_to("wallet")).await;
        fail_reads.set(false);

        let key = format!("pk:{}", hex_pk("app"));
        assert_eq!(
            registry.storage.inner.data.lock().unwrap().get(&key),
            Some(&serde_json::json!([1]))
        );
        let responses = registry.match_event(&request_to("wallet")).await;
        assert_eq!(responses, vec![(1, "s".to_string())]);
    });
}

/// An id whose `conn:` is really gone is still pruned, from every key of the
/// event, and a key left empty is deleted.
#[test]
fn test_connection_without_state_is_pruned_from_every_key() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let filters = authors_of(&["app", "wallet"]);
        registry
            .subscribe(1, "s".into(), filters.clone())
            .await
            .unwrap();
        registry.subscribe(2, "s".into(), filters).await.unwrap();
        registry.storage.data.lock().unwrap().remove("conn:2");
        let mut registry = simulate_hibernation(&registry.storage).await;

        registry.match_event(&request_to("wallet")).await;

        {
            let data = registry.storage.data.lock().unwrap();
            for label in ["app", "wallet"] {
                let key = format!("pk:{}", hex_pk(label));
                assert_eq!(data.get(&key), Some(&serde_json::json!([1])), "{label}");
            }
        }
        registry.on_terminate(1).await;
        registry
            .storage
            .data
            .lock()
            .unwrap()
            .insert(format!("pk:{}", hex_pk("wallet")), serde_json::json!([9]));
        registry.match_event(&request_to("wallet")).await;
        let keys = stored_keys(&registry.storage);
        assert!(
            !keys.iter().any(|k| k.starts_with("pk:")),
            "a key whose every id is gone must be deleted: {keys:?}"
        );
    });
}

// ── a failed read is not a missing key ──

/// The idle sweep and eviction close only connections without a
/// subscription; one whose state cannot be read must count as subscribed.
#[test]
fn test_unreadable_connection_counts_as_subscribed() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), authors_of(&["wallet"]))
            .await
            .unwrap();
        let (mut registry, _fail) =
            woken_with_failing_reads(&registry.storage, "conn:", test_limits());

        assert!(registry.has_subscriptions(1).await);
        assert!(registry
            .storage
            .inner
            .data
            .lock()
            .unwrap()
            .contains_key("conn:1"));
    });
}

/// A `REQ` on a connection whose stored subscriptions cannot be loaded is
/// refused: saving only the new one would overwrite the others.
#[test]
fn test_subscribe_refuses_when_stored_subscriptions_cannot_be_loaded() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "old".into(), authors_of(&["wallet"]))
            .await
            .unwrap();
        let (mut registry, fail) =
            woken_with_failing_reads(&registry.storage, "conn:", test_limits());

        let refused = registry
            .subscribe(1, "new".into(), authors_of(&["other"]))
            .await;
        fail.set(false);

        assert!(refused.is_err());
        let data = registry.storage.inner.data.lock().unwrap();
        let subs = &data["conn:1"]["subscriptions"];
        assert!(subs.get("old").is_some(), "{subs}");
        assert!(subs.get("new").is_none(), "{subs}");
    });
}

/// An orphan whose state cannot be read is left for the next pass, which is
/// not recorded as done.
#[test]
fn test_orphan_sweep_skips_unreadable_connections() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), authors_of(&["wallet"]))
            .await
            .unwrap();
        let (mut registry, fail) =
            woken_with_failing_reads(&registry.storage, "conn:", test_limits());

        registry.prune_orphaned_connections(&live(&[]), 3600).await;
        fail.set(false);

        let data = registry.storage.inner.data.lock().unwrap();
        assert!(data.contains_key("conn:1"));
        assert_eq!(
            data[&format!("pk:{}", hex_pk("wallet"))],
            serde_json::json!([1])
        );
        assert!(!data.contains_key(ORPHAN_SWEEP_KEY));
    });
}

/// After hibernation only storage knows which routing keys name the
/// connection; a caller need not load it before ending it.
#[test]
fn test_on_terminate_without_a_load_removes_every_routing_key() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        for id in [1, 2] {
            registry
                .subscribe(id, "s".into(), authors_of(&["shared"]))
                .await
                .unwrap();
        }
        registry
            .subscribe(1, "own".into(), authors_of(&["own"]))
            .await
            .unwrap();
        let mut registry = simulate_hibernation(&registry.storage).await;

        assert!(registry.on_terminate(1).await);

        let data = registry.storage.data.lock().unwrap();
        assert!(!data.contains_key("conn:1"));
        assert!(!data.contains_key(&format!("pk:{}", hex_pk("own"))));
        assert_eq!(
            data[&format!("pk:{}", hex_pk("shared"))],
            serde_json::json!([2])
        );
    });
}

/// A `CLOSE` may be the first frame after hibernation; a caller need not load
/// the connection for it to take effect.
#[test]
fn test_unsubscribe_without_a_load_ends_the_stored_subscription() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        for name in ["ended", "kept"] {
            registry
                .subscribe(1, name.into(), authors_of(&[name]))
                .await
                .unwrap();
        }
        let mut registry = simulate_hibernation(&registry.storage).await;

        registry.unsubscribe(1, "ended".into()).await;

        assert_eq!(
            woken_by(&mut registry, &hex_pk("ended")).await,
            Vec::<u32>::new()
        );
        assert_eq!(woken_by(&mut registry, &hex_pk("kept")).await, [1]);
        let data = registry.storage.data.lock().unwrap();
        assert!(!data.contains_key(&format!("pk:{}", hex_pk("ended"))));
        let state = data["conn:1"].to_string();
        assert!(
            !state.contains("ended") && state.contains("kept"),
            "{state}"
        );
    });
}

/// Saving without the stored subscriptions would overwrite them, so a `CLOSE`
/// on an unreadable connection changes nothing.
#[test]
fn test_unsubscribe_keeps_an_unreadable_connection() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), authors_of(&["wallet"]))
            .await
            .unwrap();
        let before = registry.storage.data.lock().unwrap().clone();
        let (mut registry, fail) =
            woken_with_failing_reads(&registry.storage, "conn:", test_limits());

        registry.unsubscribe(1, "s".into()).await;
        assert_eq!(*registry.storage.inner.data.lock().unwrap(), before);

        fail.set(false);
        registry.unsubscribe(1, "s".into()).await;
        assert_eq!(registry.storage.inner.data.lock().unwrap().len(), 0);
    });
}

/// Deleting `conn:` without knowing its routing keys would leave the id in
/// them, so an unreadable connection is kept whole for the orphan sweep.
#[test]
fn test_on_terminate_keeps_an_unreadable_connection() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), authors_of(&["wallet"]))
            .await
            .unwrap();
        let (mut registry, fail) =
            woken_with_failing_reads(&registry.storage, "conn:", test_limits());

        assert!(!registry.on_terminate(1).await);
        assert!(registry
            .storage
            .inner
            .data
            .lock()
            .unwrap()
            .contains_key("conn:1"));

        fail.set(false);
        assert!(registry.on_terminate(1).await);
        assert_eq!(registry.storage.inner.data.lock().unwrap().len(), 0);
    });
}

/// A connection already in memory is not read again.
#[test]
fn test_load_of_a_live_connection_reads_nothing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(CountingStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), authors_of(&["wallet"]))
            .await
            .unwrap();
        registry.storage.reset_ops();

        assert!(registry.has_subscriptions(1).await);
        assert_eq!(registry.storage.ops.get(), 0);
    });
}

/// When the last pass time cannot be read, the sweep waits for the next alarm.
#[test]
fn test_orphan_sweep_waits_when_its_last_pass_is_unreadable() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), authors_of(&["wallet"]))
            .await
            .unwrap();
        let (mut registry, _fail) =
            woken_with_failing_reads(&registry.storage, ORPHAN_SWEEP_KEY, test_limits());

        assert_eq!(
            registry.prune_orphaned_connections(&live(&[]), 3600).await,
            0
        );
        assert!(registry
            .storage
            .inner
            .data
            .lock()
            .unwrap()
            .contains_key("conn:1"));
    });
}

// ── a save writes what the change adds ──

/// A connection with 900 routing keys that subscribes to one more key reads
/// and writes that key and `conn:` only, not all 900.
#[test]
fn test_req_on_a_large_connection_writes_only_its_own_keys() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(CountingStorage::new(), test_limits(), test_now);
        let many = hex_authors((0..900).map(|i| format!("k{i}")));
        registry.subscribe(1, "many".into(), many).await.unwrap();
        registry.storage.reset_ops();
        registry.storage.put_sizes.borrow_mut().clear();

        registry
            .subscribe(1, "one".into(), authors_of(&["one"]))
            .await
            .unwrap();

        assert_eq!(registry.storage.ops.get(), 2, "one read, one write");
        assert_eq!(*registry.storage.put_sizes.borrow(), vec![2]);
        let data = registry.storage.inner.data.lock().unwrap();
        assert_eq!(
            data[&format!("pk:{}", hex_pk("one"))],
            serde_json::json!([1])
        );
    });
}

/// A `CLOSE` rewrites `conn:` and removes only the keys no remaining
/// subscription references.
#[test]
fn test_close_on_a_large_connection_writes_only_its_own_keys() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(CountingStorage::new(), test_limits(), test_now);
        let many = hex_authors((0..900).map(|i| format!("k{i}")));
        registry.subscribe(1, "many".into(), many).await.unwrap();
        registry
            .subscribe(1, "one".into(), authors_of(&["one"]))
            .await
            .unwrap();
        registry.storage.reset_ops();
        registry.storage.put_sizes.borrow_mut().clear();

        registry.unsubscribe(1, "one".into()).await;

        // Read and delete `pk:<one>`, then write `conn:1`.
        assert_eq!(registry.storage.ops.get(), 3);
        assert_eq!(*registry.storage.put_sizes.borrow(), vec![1]);
        let data = registry.storage.inner.data.lock().unwrap();
        assert!(!data.contains_key(&format!("pk:{}", hex_pk("one"))));
        assert_eq!(
            data[&format!("pk:{}", hex_pk("k0"))],
            serde_json::json!([1])
        );
    });
}

/// A repeated `REQ` changes no routing key, so it writes `conn:` only: each row
/// written counts against the daily quota, and a client can repeat it at will.
#[test]
fn test_repeated_req_does_not_rewrite_its_routing_keys() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(CountingStorage::new(), test_limits(), test_now);
        let filters = hex_authors((0..10).map(|i| format!("k{i}")));
        registry
            .subscribe(1, "s".into(), filters.clone())
            .await
            .unwrap();
        registry.storage.put_sizes.borrow_mut().clear();

        registry.subscribe(1, "s".into(), filters).await.unwrap();

        assert_eq!(*registry.storage.put_sizes.borrow(), [1]);
    });
}

/// Sending the same `REQ` again restores a routing membership that was lost,
/// even though the connection's keys did not change.
#[test]
fn test_repeated_req_restores_a_lost_membership() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s".into(), authors_of(&["wallet"]))
            .await
            .unwrap();
        let key = format!("pk:{}", hex_pk("wallet"));
        registry.storage.data.lock().unwrap().remove(&key);

        registry
            .subscribe(1, "s".into(), authors_of(&["wallet"]))
            .await
            .unwrap();

        let data = registry.storage.data.lock().unwrap();
        assert_eq!(data.get(&key), Some(&serde_json::json!([1])));
    });
}

/// A connection receives one event for at most 10 of its subscriptions, and
/// its excess takes nothing from other connections.
#[test]
fn test_one_event_reaches_at_most_ten_subscriptions_per_connection() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        for (conn, subs) in [(1, 11), (2, 10), (3, 1)] {
            for sub in 0..subs {
                registry
                    .subscribe(conn, format!("s{sub:02}"), vec![authors_filter("wallet")])
                    .await
                    .unwrap();
            }
        }

        let event = crate::common::test_helpers::test_event("e", "wallet", 23194, vec![], 1000);
        let deliveries = registry.match_event(&event).await;

        let subs_of = |conn: u32| -> Vec<&str> {
            let of_conn = deliveries.iter().filter(|(id, _)| *id == conn);
            of_conn.map(|(_, sub)| sub.as_str()).collect()
        };
        let first_ten = [
            "s00", "s01", "s02", "s03", "s04", "s05", "s06", "s07", "s08", "s09",
        ];
        assert_eq!(subs_of(1), first_ten);
        assert_eq!(subs_of(2), first_ten);
        assert_eq!(subs_of(3), ["s00"]);
    });
}
