use super::*;
use crate::common::storage_doubles::{CountingStorage, ListFailure, PartialFailure, ReadFailure};
use crate::common::test_helpers::{
    seed_subscription, set_test_time, simulate_hibernation, test_limits, test_now, MockStorage,
};
use crate::nostr::Tag;

/// Connections the persisted `pk:` index wakes for an event authored by
/// `pubkey` — the storage half of `match_event`, which is how the relay finds
/// hibernated subscribers.
async fn woken_by(registry: &mut WalletRegistry<MockStorage>, pubkey: &str) -> Vec<u32> {
    let event = crate::common::test_helpers::test_event("probe", pubkey, 23194, vec![], 1_000);
    registry
        .match_event(&event)
        .await
        .into_iter()
        .filter_map(|response| match response {
            RegistryResponse::WakeUp(id) => Some(id),
            RegistryResponse::Send { .. } => None,
        })
        .collect()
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
            responses.contains(&RegistryResponse::WakeUp(1)),
            "hibernated connection must produce WakeUp"
        );
        assert!(
            responses.contains(&RegistryResponse::Send {
                recipient_id: 1,
                sub_id: "sub1".into()
            }),
            "hibernated connection must produce Send"
        );
    });
}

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
        registry.cache_info(info.clone()).await;

        let mut registry2 = simulate_hibernation(&registry.storage).await;

        let retrieved = registry2.get_info("alice").await;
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
            responses.contains(&RegistryResponse::WakeUp(1)),
            "hibernated connection must still produce WakeUp with info"
        );
        assert!(
            responses.contains(&RegistryResponse::Send {
                recipient_id: 1,
                sub_id: "sub1".into()
            }),
            "hibernated connection must still produce Send with info"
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
            !responses.contains(&RegistryResponse::Send {
                recipient_id: 1,
                sub_id: "sub1".into()
            }),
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
            responses2.contains(&RegistryResponse::WakeUp(1)),
            "bob event must produce WakeUp after re-subscribe"
        );
        assert!(
            responses2.contains(&RegistryResponse::Send {
                recipient_id: 1,
                sub_id: "sub1".into()
            }),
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
        assert!(matches.contains(&RegistryResponse::WakeUp(1)));
        assert!(matches.contains(&RegistryResponse::Send {
            recipient_id: 1,
            sub_id: "sub1".into()
        }));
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

        assert!(responses.contains(&RegistryResponse::WakeUp(conn_id)));
        assert!(responses.contains(&RegistryResponse::Send {
            recipient_id: conn_id,
            sub_id: "sub1".into()
        }));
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
            .filter_map(|r| match r {
                RegistryResponse::Send {
                    recipient_id,
                    sub_id,
                } if sub_id == "sub1" => Some(*recipient_id),
                _ => None,
            })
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
        registry.cache_info(event.clone()).await;

        let stored = registry.get_info("alice").await;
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
        registry.cache_info(event.clone()).await;

        let pk = registry.find_info_pubkey_by_id("id1").await;
        assert_eq!(pk, Some("alice".into()));

        let pk_missing = registry.find_info_pubkey_by_id("nonexistent").await;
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
        registry.cache_info(event.clone()).await;

        assert!(registry.get_info("alice").await.is_some());
        assert_eq!(
            registry.find_info_pubkey_by_id("id1").await,
            Some("alice".into())
        );

        registry.delete_info("alice").await;

        assert!(registry.get_info("alice").await.is_none());
        assert_eq!(registry.find_info_pubkey_by_id("id1").await, None);

        let data = registry.storage.data.lock().unwrap();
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
        registry.cache_info(event.clone()).await;

        registry.delete_info("alice").await;

        assert!(registry.get_info("alice").await.is_none());
        assert!(has_subscription(&registry, 1, "sub1"));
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
        assert!(!registry.load(1).await.unwrap());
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

        registry.storage.fail_put_batch = true;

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
fn test_delete_info_for_nonexistent_pubkey() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        registry.delete_info("nobody").await;
        assert!(registry.get_info("nobody").await.is_none());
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
            assert!(responses.contains(&RegistryResponse::WakeUp(1)));
            assert!(responses.contains(&RegistryResponse::Send {
                recipient_id: 1,
                sub_id: "wallet_sub".into()
            }));
            assert!(!responses.contains(&RegistryResponse::Send {
                recipient_id: 2,
                sub_id: "app_sub".into()
            }));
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
            assert!(responses2.contains(&RegistryResponse::WakeUp(2)));
            assert!(responses2.contains(&RegistryResponse::Send {
                recipient_id: 2,
                sub_id: "app_sub".into()
            }));
            assert!(!responses2.contains(&RegistryResponse::Send {
                recipient_id: 1,
                sub_id: "wallet_sub".into()
            }));
        }
    });
}

fn authors_filter(pk: &str) -> Filter {
    Filter {
        authors: Some(vec![pk.into()]),
        ..Default::default()
    }
}

fn send_targets(responses: &[RegistryResponse]) -> Vec<(u32, String)> {
    responses
        .iter()
        .filter_map(|r| match r {
            RegistryResponse::Send {
                recipient_id,
                sub_id,
            } => Some((*recipient_id, sub_id.clone())),
            RegistryResponse::WakeUp(_) => None,
        })
        .collect()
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
            send_targets(&registry.match_event(&event).await),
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
fn test_delete_info_removes_id_index_entry() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let info = crate::common::test_helpers::test_event("info1", "wallet", 13194, vec![], 0);

        registry.cache_info(info).await;
        assert_eq!(
            registry.find_info_pubkey_by_id("info1").await,
            Some("wallet".to_string())
        );

        registry.delete_info("wallet").await;
        assert_eq!(registry.find_info_pubkey_by_id("info1").await, None);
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
        let mut targets = send_targets(&registry.match_event(&event).await);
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
        let mut targets = send_targets(&registry.match_event(&event).await);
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
            send_targets(&registry.match_event(&event).await),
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
fn test_saved_connection_state_has_no_info_event_copy() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut registry = WalletRegistry::new(storage, test_limits(), test_now);
        let info = crate::common::test_helpers::test_event("info1", "pk", 13194, vec![], 0);

        registry.cache_info(info).await;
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
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("wallet")])
            .await
            .unwrap();

        let mut restarted = simulate_hibernation(&registry.storage).await;
        restarted
            .cache_info(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        // Restoring the old connection must not clobber the newer event.
        assert!(restarted.load(1).await.unwrap());
        assert_eq!(
            restarted.index.get_info("wallet").map(|e| e.id),
            Some("info2".into()),
            "stale connection snapshot overwrote the republished info event"
        );
        assert_eq!(
            restarted.get_info("wallet").await.map(|e| e.id),
            Some("info2".into())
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
        assert!(registry.load(42).await.unwrap());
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
        assert!(registry.load(2).await.unwrap());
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
        assert!(registry.load(3).await.unwrap());
        registry.on_terminate(3).await;

        assert!(!data.lock().unwrap().contains_key("conn:3"));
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
        assert!(registry.get_info("pk").await.is_none());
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
fn test_unsubscribe_keeps_pk_index_while_info_is_cached() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let info = crate::common::test_helpers::test_event("info1", "pk", 13194, vec![], 0);
        registry.cache_info(info).await;
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();

        registry.unsubscribe(1, "s1".into()).await;

        // The last subscription is gone, but the pk index entry still owns the
        // cached info event and must survive.
        assert!(
            registry.index.get_info("pk").is_some(),
            "cached info was dropped with the last subscription"
        );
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
fn test_delete_info_keeps_pk_index_while_subscriptions_remain() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .subscribe(1, "s1".into(), vec![authors_filter("pk")])
            .await
            .unwrap();
        let info = crate::common::test_helpers::test_event("info1", "pk", 13194, vec![], 0);
        registry.cache_info(info).await;

        registry.delete_info("pk").await;

        // Info is gone, but the entry still carries a live subscription.
        assert!(registry.index.get_info("pk").is_none());
        assert!(
            registry.index.pk_index.contains_key("pk"),
            "subscription lost its pk index entry with the deleted info"
        );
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
        assert!(registry.load(42).await.unwrap());
        registry.on_terminate(42).await;

        assert_eq!(
            data.lock().unwrap().get("pk:pk"),
            Some(&serde_json::json!([99])),
            "terminating one connection must keep the others indexed"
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
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        // The author resolves, both in memory and through storage.
        assert_eq!(
            registry.index.get_info("wallet").map(|e| e.id),
            Some("info1".into())
        );
        assert_eq!(
            registry.get_info("wallet").await.map(|e| e.id),
            Some("info1".into())
        );

        // The `p` tag names an app the wallet announced itself to. It is not
        // a lookup key, so app-scoped discovery finds nothing.
        assert!(registry.index.get_info("app").is_none());
        assert!(registry.get_info("app").await.is_none());

        let keys = stored_keys(&registry);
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
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        // Fresh process: only persisted keys are available.
        let mut restarted = simulate_hibernation(&registry.storage).await;

        assert!(
            restarted.get_info("app").await.is_none(),
            "the app in the p tag must not resolve to the wallet"
        );
        assert_eq!(
            restarted.get_info("wallet").await.map(|e| e.id),
            Some("info1".into())
        );
    });
}

#[test]
fn test_prune_retired_keys_removes_only_retired_families() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        // State written by a version that indexed `p` tags, and by the
        // Lightning Address callback limiter that used to live here.
        let mut entries = std::collections::HashMap::new();
        entries.insert("info-p:app".to_string(), serde_json::json!("wallet"));
        entries.insert("info-p:other".to_string(), serde_json::json!("wallet2"));
        entries.insert(
            "rate:abc".to_string(),
            serde_json::json!({"window_start": 1, "count": 1}),
        );
        registry.storage.put_batch(entries).await.unwrap();

        assert_eq!(registry.prune_retired_keys().await, 3);

        let keys = stored_keys(&registry);
        assert!(!keys.contains(&"info-p:app".to_string()));
        assert!(!keys.contains(&"info-p:other".to_string()));
        assert!(!keys.contains(&"rate:abc".to_string()));
        assert!(keys.contains(&"info:wallet".to_string()));
        assert!(keys.contains(&"infoid:info1".to_string()));

        // Already clean: a second pass is a no-op.
        assert_eq!(registry.prune_retired_keys().await, 0);
    });
}

#[test]
fn test_prune_retired_keys_drains_in_bounded_batches() {
    futures::executor::block_on(async {
        let registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        // More keys than one pass may delete: the sweep has to keep going on
        // the next alarm instead of dropping the rest.
        let seeded = RETIRED_KEY_SWEEP_LIMIT + 2;
        let mut entries = std::collections::HashMap::new();
        for i in 0..seeded {
            entries.insert(format!("info-p:app{i}"), serde_json::json!("wallet"));
        }
        // Seeded straight into storage: more keys than one put may carry.
        registry.storage.data.lock().unwrap().extend(entries);

        let mut passes = 0usize;
        let mut removed = registry.prune_retired_keys().await;
        assert_eq!(
            removed, RETIRED_KEY_SWEEP_LIMIT,
            "one pass must stop at the limit"
        );
        passes += 1;
        // Bounded: a sweep whose deletes do nothing must fail here, not hang.
        while removed > 0 && passes < 3 {
            removed = registry.prune_retired_keys().await;
            if removed > 0 {
                passes += 1;
            }
        }

        assert_eq!(passes, 2, "the remainder drains on one more pass");
        let keys = stored_keys(&registry);
        assert!(
            keys.iter().all(|key| !key.starts_with("info-p:")),
            "the sweep must drain every legacy key: {keys:?}"
        );
    });
}

#[test]
fn test_prune_retired_keys_shares_one_budget_across_families() {
    futures::executor::block_on(async {
        let registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        // A full pass of `info-p:` keys plus two `rate:` keys: the first pass
        // must stop at the limit instead of deleting both families' keys.
        let mut entries = std::collections::HashMap::new();
        for i in 0..RETIRED_KEY_SWEEP_LIMIT {
            entries.insert(format!("info-p:app{i}"), serde_json::json!("wallet"));
        }
        entries.insert("rate:a".to_string(), serde_json::json!({}));
        entries.insert("rate:b".to_string(), serde_json::json!({}));
        // Seeded straight into storage: more keys than one put may carry.
        registry.storage.data.lock().unwrap().extend(entries);

        assert_eq!(registry.prune_retired_keys().await, RETIRED_KEY_SWEEP_LIMIT);
        let keys = stored_keys(&registry);
        assert!(keys.iter().all(|key| !key.starts_with("info-p:")));
        assert_eq!(
            keys.iter().filter(|key| key.starts_with("rate:")).count(),
            2,
            "the second family waits for the next pass: {keys:?}"
        );

        assert_eq!(registry.prune_retired_keys().await, 2);
        assert_eq!(registry.prune_retired_keys().await, 0);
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
        assert_eq!(send_targets(&responses), vec![(1, "sub-e".into())]);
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
        assert_eq!(send_targets(&registry.match_event(&deletion).await), []);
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

        assert!(responses.contains(&RegistryResponse::WakeUp(1)));
        assert!(responses.contains(&RegistryResponse::Send {
            recipient_id: 1,
            sub_id: "sub-e".into()
        }));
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
        assert_eq!(send_targets(&responses), vec![(1, "sub-id".into())]);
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

        assert!(responses.contains(&RegistryResponse::WakeUp(1)));
        assert!(responses.contains(&RegistryResponse::Send {
            recipient_id: 1,
            sub_id: "sub-id".into()
        }));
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
        assert_eq!(send_targets(&responses), vec![(1, "sub-b".into())]);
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

#[test]
fn test_index_delete_info_returns_removed_event() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        let removed = registry.index.delete_info("wallet");
        assert_eq!(removed.map(|e| e.id), Some("info1".into()));
        // A second delete finds nothing left to remove.
        assert!(registry.index.delete_info("wallet").is_none());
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
            send_targets(&registry.match_event(&alice).await).is_empty(),
            "the replaced filter must no longer route"
        );
        let bob = crate::common::test_helpers::test_event("e2", "bob", 23194, vec![], 0);
        assert_eq!(
            send_targets(&registry.match_event(&bob).await),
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

        let mut keys = stored_keys(&registry);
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

        let keys = stored_keys(&registry);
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
        registry.storage.fail_put_batch = true;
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

// ── persisted `infoid:` reverse index ──

#[test]
fn test_cache_info_persists_infoid_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        assert_eq!(
            registry.index.find_info_pubkey_by_id("info1").as_deref(),
            Some("wallet")
        );
        let data = registry.storage.data.lock().unwrap();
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
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        let restarted = simulate_hibernation(&registry.storage).await;
        assert!(restarted.index.info_id_index.is_empty());
        assert_eq!(
            restarted.find_info_pubkey_by_id("info1").await.as_deref(),
            Some("wallet"),
            "the lookup must fall back to the persisted infoid key"
        );
        assert!(restarted.find_info_pubkey_by_id("missing").await.is_none());
    });
}

#[test]
fn test_republish_moves_infoid_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;
        registry
            .cache_info(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        assert!(
            registry.index.find_info_pubkey_by_id("info1").is_none(),
            "the superseded event id must leave the in-memory index"
        );
        assert_eq!(
            registry.find_info_pubkey_by_id("info1").await,
            None,
            "the superseded event id must leave storage too"
        );
        assert_eq!(
            registry.find_info_pubkey_by_id("info2").await.as_deref(),
            Some("wallet")
        );
        let data = registry.storage.data.lock().unwrap();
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
            .cache_info(info_with_p_tags("info1", "wallet", &["app1", "shared"]))
            .await;

        // Fresh index: the republish can only learn the old event from storage.
        let mut restarted = simulate_hibernation(&registry.storage).await;
        restarted
            .cache_info(republished(info_with_p_tags(
                "info2",
                "wallet",
                &["app2", "shared"],
            )))
            .await;

        assert_eq!(
            restarted.find_info_pubkey_by_id("info1").await,
            None,
            "the stale reverse index must be deleted from storage"
        );
        assert_eq!(
            restarted.find_info_pubkey_by_id("info2").await.as_deref(),
            Some("wallet")
        );
        let data = restarted.storage.data.lock().unwrap();
        assert!(data.get("info-p:app1").is_none());
        assert!(data.get("infoid:info1").is_none());
    });
}

#[test]
fn test_delete_info_removes_infoid_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        registry.delete_info("wallet").await;

        assert!(registry.index.find_info_pubkey_by_id("info1").is_none());
        assert!(registry.find_info_pubkey_by_id("info1").await.is_none());
        let data = registry.storage.data.lock().unwrap();
        assert!(data.get("infoid:info1").is_none());
    });
}

#[test]
fn test_delete_info_by_event_after_hibernation() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        let mut restarted = simulate_hibernation(&registry.storage).await;
        assert!(restarted.delete_info_by_event("info1", "wallet").await);

        assert!(restarted.get_info("wallet").await.is_none());
        assert!(restarted.get_info("app").await.is_none());
        assert!(restarted.find_info_pubkey_by_id("info1").await.is_none());
        let data = restarted.storage.data.lock().unwrap();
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
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        assert!(!registry.delete_info_by_event("info1", "attacker").await);
        assert_eq!(
            registry.get_info("wallet").await.map(|e| e.id),
            Some("info1".into())
        );
    });
}

#[test]
fn test_delete_info_by_event_ignores_superseded_id() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;
        registry
            .cache_info(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        assert!(
            !registry.delete_info_by_event("info1", "wallet").await,
            "an old event id must not delete the republished event"
        );
        assert_eq!(
            registry.get_info("wallet").await.map(|e| e.id),
            Some("info2".into())
        );
    });
}

#[test]
fn test_delete_info_by_event_after_hibernation_ignores_superseded_id() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(info_with_p_tags("info1", "wallet", &["app"]))
            .await;

        let mut restarted = simulate_hibernation(&registry.storage).await;
        restarted
            .cache_info(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        assert!(!restarted.delete_info_by_event("info1", "wallet").await);
        assert_eq!(
            restarted.get_info("wallet").await.map(|e| e.id),
            Some("info2".into())
        );
    });
}

#[test]
fn test_delete_info_by_event_unknown_id() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        assert!(!registry.delete_info_by_event("missing", "wallet").await);
    });
}

#[test]
fn test_delete_info_by_event_ignores_stale_reverse_index() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry
            .cache_info(republished(info_with_p_tags("info2", "wallet", &["app"])))
            .await;

        // Simulate a leftover reverse mapping for a superseded event id (e.g.
        // legacy state written before republishing cleaned it up). The mapping
        // resolves, but the current event is `info2`, so the delete must be
        // refused instead of removing the newer event.
        let mut leftover = std::collections::HashMap::new();
        leftover.insert("infoid:info1".to_string(), serde_json::json!("wallet"));
        registry.storage.put_batch(leftover).await.unwrap();

        assert!(!registry.delete_info_by_event("info1", "wallet").await);
        assert_eq!(
            registry.get_info("wallet").await.map(|e| e.id),
            Some("info2".into())
        );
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

fn stored_keys(registry: &WalletRegistry<MockStorage>) -> Vec<String> {
    registry
        .storage
        .data
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

#[test]
fn test_info_cache_evicts_the_oldest_event_beyond_the_cap() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(2), test_now);

        for i in 1..=3 {
            registry
                .cache_info(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        assert!(
            registry.get_info("wallet1").await.is_none(),
            "the oldest event is the one evicted"
        );
        assert_eq!(
            registry.get_info("wallet2").await.map(|e| e.id),
            Some("id2".into())
        );
        assert_eq!(
            registry.get_info("wallet3").await.map(|e| e.id),
            Some("id3".into())
        );

        let keys = stored_keys(&registry);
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
                .cache_info(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        // One publish over the cap trims back to 90% of it, so the next nine
        // publishes do not have to enumerate the cache again.
        let info_keys = stored_keys(&registry)
            .into_iter()
            .filter(|key| key.starts_with("info:"))
            .count();
        assert_eq!(info_keys, 9);
        assert!(registry.get_info("wallet1").await.is_none());
        assert!(registry.get_info("wallet2").await.is_none());
        assert!(registry.get_info("wallet3").await.is_some());
        assert!(registry.get_info("wallet11").await.is_some());
    });
}

#[test]
fn test_info_cache_cap_zero_keeps_every_event() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(0), test_now);

        for i in 1..=5 {
            registry
                .cache_info(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        for i in 1..=5 {
            assert!(registry.get_info(&format!("wallet{i}")).await.is_some());
        }
    });
}

#[test]
fn test_info_cache_expiry_hides_and_deletes_an_old_event() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(60), test_now);
        registry.cache_info(info_at("id1", "wallet", 999_980)).await;
        // A trim makes the pins known; until then a read keeps the event.
        registry.prune_info_cache().await;

        assert!(
            registry.get_info("wallet").await.is_some(),
            "20s old, inside the 60s lifetime"
        );

        set_test_time(1_000_061);
        assert!(
            registry.get_info("wallet").await.is_none(),
            "81s old, past the 60s lifetime"
        );

        let keys = stored_keys(&registry);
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
        registry.cache_info(info_at("id1", "wallet", 1_000)).await;

        assert_eq!(
            registry.get_info("wallet").await.map(|e| e.id),
            Some("id1".into())
        );
    });
}

#[test]
fn test_prune_info_cache_removes_expired_events_and_reports_them() {
    futures::executor::block_on(async {
        set_test_time(2_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(100), test_now);

        registry
            .cache_info(info_at("old", "old-wallet", 1_000_000))
            .await;
        registry
            .cache_info(info_at("fresh", "fresh-wallet", 1_999_950))
            .await;

        assert_eq!(registry.prune_info_cache().await, 1);

        let keys = stored_keys(&registry);
        assert!(!keys.contains(&"info:old-wallet".to_string()));
        assert!(keys.contains(&"info:fresh-wallet".to_string()));
        assert!(registry.get_info("old-wallet").await.is_none());
        assert!(registry.get_info("fresh-wallet").await.is_some());

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_prune_info_cache_drops_unreadable_entries() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let mut registry = WalletRegistry::new(storage, expiring(100), test_now);

        let mut entries = std::collections::HashMap::new();
        entries.insert("info:junk".to_string(), serde_json::json!("not an event"));
        registry.storage.put_batch(entries).await.unwrap();

        assert_eq!(registry.prune_info_cache().await, 0);
        assert!(!stored_keys(&registry).contains(&"info:junk".to_string()));
    });
}

#[test]
fn test_prune_info_cache_is_a_noop_when_both_bounds_are_off() {
    futures::executor::block_on(async {
        let limits = Limits {
            max_unpinned_info_events: 0,
            info_ttl_seconds: 0,
            ..Limits::default()
        };
        let mut registry = WalletRegistry::new(MockStorage::new(), limits, test_now);
        registry.cache_info(info_at("id1", "wallet", 1_000)).await;

        assert_eq!(registry.prune_info_cache().await, 0);
        assert!(registry.get_info("wallet").await.is_some());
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
                .cache_info(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        assert_eq!(
            registry.storage.info_list_calls(),
            1,
            "only the first publish has to discover how full the cache is"
        );
        assert!(registry.get_info("wallet10").await.is_some());
    });
}

#[test]
fn test_info_cache_publish_above_the_cap_evicts_and_reseeds_the_hint() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        let mut registry = WalletRegistry::new(storage, capped(10), test_now);

        for i in 1..=11 {
            registry
                .cache_info(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }

        assert_eq!(
            registry.storage.info_list_calls(),
            2,
            "the publish that crosses the cap enumerates once, not once per publish"
        );

        let info_keys = registry
            .storage
            .inner
            .data
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with("info:"))
            .count();
        assert_eq!(info_keys, 9, "a trim frees a tenth of the cap at a time");
        assert!(registry.get_info("wallet1").await.is_none());
        assert!(registry.get_info("wallet11").await.is_some());
    });
}

#[test]
fn test_info_cache_delete_frees_a_slot_for_the_next_publish() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        let mut registry = WalletRegistry::new(storage, capped(3), test_now);

        for i in 1..=3 {
            registry
                .cache_info(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
        }
        assert_eq!(registry.storage.info_list_calls(), 1);

        // `wallet1` was evicted-free only if the hint follows the delete; a
        // stale hint would treat the cache as full and enumerate again.
        registry.delete_info("wallet3").await;
        registry.cache_info(info_at("id4", "wallet4", 1_004)).await;

        assert_eq!(
            registry.storage.info_list_calls(),
            1,
            "a delete should free a slot without forcing an enumeration"
        );
        assert!(registry.get_info("wallet4").await.is_some());
        assert!(registry.get_info("wallet3").await.is_none());
    });
}

#[test]
fn test_info_cache_hint_matches_the_stored_keys() {
    futures::executor::block_on(async {
        let storage = CountingStorage::new();
        let mut registry = WalletRegistry::new(storage, capped(4), test_now);

        let count_stored = |registry: &WalletRegistry<CountingStorage>| {
            registry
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
                .cache_info(info_at(&format!("id{i}"), &format!("wallet{i}"), 1_000 + i))
                .await;
            assert_eq!(registry.info_count, Some(count_stored(&registry)));
        }

        registry.delete_info("wallet5").await;
        assert_eq!(registry.info_count, Some(count_stored(&registry)));

        // Republishing replaces the author's entry, so it adds no key.
        registry
            .cache_info(info_at("id6-v2", "wallet6", 1_100))
            .await;
        assert_eq!(registry.info_count, Some(count_stored(&registry)));
        assert_eq!(registry.info_count, Some(3));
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

// ── trimming reads the cache a page at a time ──

/// Writes an info event straight into storage, the way an earlier version (or
/// an earlier publish) left it, without going through `cache_info`.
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

        assert_eq!(registry.prune_info_cache().await, 120);

        // 128 + 128 + 44: memory is bounded by one page, not by the cache.
        assert_eq!(registry.storage.info_list_pages(), 3);
        assert_eq!(registry.info_count, Some(180));
        assert!(registry.get_info("wallet179").await.is_some());
        assert!(registry.get_info("wallet180").await.is_none());
        let data = registry.storage.inner.data.lock().unwrap();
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

        assert_eq!(registry.prune_info_cache().await, 1);

        let mut keys = stored_keys(&registry);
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
        assert_eq!(registry.info_count, Some(2));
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

        let keys = stored_keys(&registry);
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
        registry.storage.fail_put_batch = true;

        assert!(registry
            .subscribe(1, "lost".into(), vec![authors_filter("bob")])
            .await
            .is_err());

        assert!(!has_subscription(&registry, 1, "lost"));
        assert_eq!(registry.index.sub_count(1), 1);
        let bob = crate::common::test_helpers::test_event("e1", "bob", 23194, vec![], 0);
        assert_eq!(send_targets(&registry.match_event(&bob).await), []);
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
        registry.storage.fail_put_batch = true;

        assert!(registry
            .subscribe(1, "s".into(), vec![authors_filter("bob")])
            .await
            .is_err());

        let alice = crate::common::test_helpers::test_event("e1", "alice", 23194, vec![], 0);
        assert_eq!(
            send_targets(&registry.match_event(&alice).await),
            vec![(1, "s".to_string())]
        );
        let bob = crate::common::test_helpers::test_event("e2", "bob", 23194, vec![], 0);
        assert_eq!(send_targets(&registry.match_event(&bob).await), []);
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
            let mut keys = stored_keys(&registry);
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

        let keys = stored_keys(&registry);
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
        assert!(stored_keys(&registry).contains(&"conn:1".to_string()));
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
        assert!(stored_keys(&registry)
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
        assert!(!stored_keys(&registry).contains(&"conn:99".to_string()));
    });
}

// ── kind 13194 is replaceable: only a newer event replaces the cached one ──

fn cached_info_id(registry: &WalletRegistry<MockStorage>, author: &str) -> Option<String> {
    let data = registry.storage.data.lock().unwrap();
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
        registry.cache_info(info_at("old", "wallet", 100)).await;
        registry.cache_info(info_at("new", "wallet", 200)).await;

        registry.cache_info(info_at("old", "wallet", 100)).await;

        assert_eq!(cached_info_id(&registry, "wallet").as_deref(), Some("new"));
        assert_eq!(
            registry.get_info("wallet").await.map(|e| e.id).as_deref(),
            Some("new")
        );
        let keys = stored_keys(&registry);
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
        registry.cache_info(info_at("new", "wallet", 200)).await;
        let mut registry = simulate_hibernation(&registry.storage).await;

        registry.cache_info(info_at("old", "wallet", 100)).await;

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
                registry.cache_info(info_at(id, "wallet", 100)).await;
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
        registry.cache_info(info_at("old", "wallet", 100)).await;
        registry.cache_info(info_at("new", "wallet", 101)).await;
        assert_eq!(cached_info_id(&registry, "wallet").as_deref(), Some("new"));
        assert!(!stored_keys(&registry).contains(&"infoid:old".to_string()));
    });
}

/// Sending the cached event again changes nothing, so it costs no write.
#[test]
fn test_resending_the_cached_info_event_writes_nothing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(CountingStorage::new(), capped(10), test_now);
        registry.cache_info(info_at("same", "wallet", 100)).await;
        registry.storage.reset_ops();

        registry.cache_info(info_at("same", "wallet", 100)).await;

        assert_eq!(
            registry.storage.ops.get(),
            0,
            "a repeat must not touch storage"
        );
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
        .all(|(handles, _)| *handles == HashSet::from([handle])));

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
        let before = stored_keys(&registry).len();

        let too_big = hex_authors((0..1000).map(|i| format!("b{i}")));
        let err = registry
            .subscribe(2, "big".into(), too_big)
            .await
            .unwrap_err()
            .to_string();

        assert!(err.starts_with("error: subscriptions too large"), "{err}");
        assert_eq!(
            stored_keys(&registry).len(),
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
                .cache_info(info_at(&format!("a{i}"), &format!("wa{i}"), 1_000 + i))
                .await;
        }
        registry.info_count = None; // as after a wake

        fail.set(Some(1));
        registry.cache_info(info_at("b", "wb", 2_000)).await;
        fail.set(None);
        for i in 0..9 {
            registry
                .cache_info(info_at(&format!("c{i}"), &format!("wc{i}"), 3_000 + i))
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
        assert_eq!(registry.prune_info_cache().await, 0);
        assert_eq!(info_keys(&data), 200);
        assert_eq!(registry.info_count, None);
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

/// When the new info event cannot be written, the previous one stays whole:
/// in memory, in `info:`, and in its `infoid:` mapping.
#[test]
fn test_failed_info_write_keeps_the_previous_event() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.cache_info(info_at("old", "w", 1_000)).await;

        registry.storage.fail_put_batch = true;
        registry.cache_info(info_at("new", "w", 2_000)).await;
        registry.storage.fail_put_batch = false;

        assert_eq!(registry.get_info("w").await.unwrap().id, "old");
        let data = registry.storage.data.lock().unwrap();
        assert_eq!(data.get("infoid:old"), Some(&serde_json::json!("w")));
        assert!(!data.contains_key("infoid:new"));
    });
}

/// A failed listing of the retired families removes nothing; the next pass
/// still removes them.
#[test]
fn test_failed_retired_key_listing_removes_nothing() {
    futures::executor::block_on(async {
        let (storage, fail) = ListFailure::new();
        let data = storage.inner.data.clone();
        {
            let mut data = data.lock().unwrap();
            for prefix in RETIRED_KEY_PREFIXES {
                data.insert(format!("{prefix}x"), serde_json::json!(1));
            }
        }
        let registry = WalletRegistry::new(storage, test_limits(), test_now);

        fail.set(Some(1));
        assert_eq!(registry.prune_retired_keys().await, 0);
        assert_eq!(data.lock().unwrap().len(), RETIRED_KEY_PREFIXES.len());

        fail.set(None);
        assert_eq!(
            registry.prune_retired_keys().await,
            RETIRED_KEY_PREFIXES.len()
        );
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
            .cache_info(info_at("edge", "wallet", 1_000_000))
            .await;

        assert_eq!(registry.prune_info_cache().await, 0);
        assert!(registry.get_info("wallet").await.is_some());

        set_test_time(1_000_101);
        assert!(registry.get_info("wallet").await.is_none());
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
            uncapped.cache_info(event.clone()).await;
            at_cap.cache_info(event).await;
        }

        assert_eq!(uncapped.prune_info_cache().await, 0);
        assert_eq!(at_cap.prune_info_cache().await, 0);
        for i in 0..10 {
            assert!(uncapped.get_info(&format!("w{i}")).await.is_some());
            assert!(at_cap.get_info(&format!("w{i}")).await.is_some());
        }
        set_test_time(1_700_000_000);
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
        let mut sent: Vec<u32> = send_targets(&responses).iter().map(|t| t.0).collect();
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
        assert_eq!(send_targets(&responses), vec![(1, "s".to_string())]);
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
        let keys = stored_keys(&registry);
        assert!(
            !keys.iter().any(|k| k.starts_with("pk:")),
            "a key whose every id is gone must be deleted: {keys:?}"
        );
    });
}

// ── a failed read is not a missing key ──

/// A registry woken over `from`'s data whose reads of `prefix` keys fail
/// until the returned switch is turned off.
fn woken_with_failing_reads(
    from: &MockStorage,
    prefix: &'static str,
    limits: Limits,
) -> (
    WalletRegistry<ReadFailure>,
    std::rc::Rc<std::cell::Cell<bool>>,
) {
    let fail_reads = std::rc::Rc::new(std::cell::Cell::new(true));
    let storage = ReadFailure {
        inner: MockStorage::new(),
        fail_reads: std::rc::Rc::clone(&fail_reads),
        prefix,
    };
    let data = from.data.lock().unwrap().clone();
    storage.inner.data.lock().unwrap().extend(data);
    (WalletRegistry::new(storage, limits, test_now), fail_reads)
}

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

/// Without the cached event, an older replayed one could replace it, so an
/// unreadable `info:` stores nothing.
#[test]
fn test_unreadable_info_event_is_not_replaced() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.cache_info(info_at("new", "wallet", 200)).await;
        let (mut registry, fail) = woken_with_failing_reads(&registry.storage, "info:", capped(10));

        registry.cache_info(info_at("old", "wallet", 100)).await;
        fail.set(false);

        let data = registry.storage.inner.data.lock().unwrap();
        assert_eq!(data["info:wallet"]["id"], "new");
        assert!(!data.contains_key("infoid:old"));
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

        assert!(registry.load(1).await.unwrap());
        assert_eq!(registry.storage.ops.get(), 0);
    });
}

/// Reads of the info cache that fail answer "nothing cached" for this call
/// and change nothing; a deletion still removes `info:`.
#[test]
fn test_unreadable_info_reads_change_nothing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        registry.cache_info(info_at("e1", "wallet", 200)).await;
        let (mut registry, fail) = woken_with_failing_reads(&registry.storage, "info", capped(10));

        assert!(registry.get_info("wallet").await.is_none());
        assert!(registry.find_info_pubkey_by_id("e1").await.is_none());
        assert!(!registry.delete_info_by_event("e1", "wallet").await);
        assert!(registry
            .storage
            .inner
            .data
            .lock()
            .unwrap()
            .contains_key("info:wallet"));

        registry.delete_info("wallet").await;
        fail.set(false);
        let data = registry.storage.inner.data.lock().unwrap();
        assert!(!data.contains_key("info:wallet"));
        assert!(
            data.contains_key("infoid:e1"),
            "kept: its event was unreadable"
        );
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
            .cache_info(info_at("wallet-info", "wallet", 1_000))
            .await;

        for i in 0..30 {
            registry
                .cache_info(info_at(
                    &format!("x{i}"),
                    &format!("attacker{i:02}"),
                    2_000 + i,
                ))
                .await;
        }

        assert!(
            registry.get_info("wallet").await.is_some(),
            "the oldest event, but pinned"
        );
        let authors = stored_info_authors(&registry.storage);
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
            .cache_info(info_at("live-info", "live", 900_000))
            .await;
        registry
            .cache_info(info_at("gone-info", "gone", 900_000))
            .await;

        assert_eq!(registry.prune_info_cache().await, 1);
        assert_eq!(stored_info_authors(&registry.storage), vec!["live"]);
        assert!(registry.get_info("live").await.is_some());
        assert_eq!(
            stored_info_authors(&registry.storage),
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
            .cache_info(info_at("old-info", "wallet", 900_000))
            .await;
        assert_eq!(
            registry.pinned_authors, None,
            "as after a wake: no trim yet"
        );

        assert!(registry.get_info("wallet").await.is_some());
        assert_eq!(stored_info_authors(&registry.storage), vec!["wallet"]);

        // The next trim decides: nobody subscribes, so it goes.
        assert_eq!(registry.prune_info_cache().await, 1);
        assert!(registry.get_info("wallet").await.is_none());

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_expired_info_of_a_wallet_that_subscribed_after_the_trim_is_kept() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(60), test_now);
        registry.prune_info_cache().await;
        assert!(registry.pinned_authors.is_some(), "pins known, none pinned");

        // A wallet reconnects, subscribes, and republishes an old event.
        subscribe_as_wallet(&mut registry, 7, "nwc", "wallet").await;
        registry
            .cache_info(info_at("old-info", "wallet", 900_000))
            .await;

        assert!(registry.get_info("wallet").await.is_some());
        assert_eq!(stored_info_authors(&registry.storage), vec!["wallet"]);

        set_test_time(1_700_000_000);
    });
}

#[test]
fn test_subscription_without_pubkeys_keeps_the_pins_known() {
    futures::executor::block_on(async {
        set_test_time(1_000_000);
        let mut registry = WalletRegistry::new(MockStorage::new(), expiring(60), test_now);
        registry
            .cache_info(info_at("old-info", "gone", 900_000))
            .await;
        registry.prune_info_cache().await;
        registry
            .cache_info(info_at("old-info-2", "gone", 900_001))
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

        assert!(registry.get_info("gone").await.is_none());
        assert_eq!(stored_info_authors(&registry.storage), Vec::<String>::new());

        set_test_time(1_700_000_000);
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

        registry.prune_info_cache().await;

        let mut expected: Vec<String> = (0..80).map(|i| format!("w{i:03}")).collect();
        expected.push("w100".into());
        // Unpinned events are trimmed to 90% of the cap: the 9 newest.
        expected.extend((141..150).map(|i| format!("w{i:03}")));
        assert_eq!(stored_info_authors(&registry.storage), expected);
        assert_eq!(registry.pinned_info_count, 81);
        assert_eq!(registry.info_count, Some(90));
    });
}

#[test]
fn test_closed_connection_pins_nothing() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(2), test_now);
        subscribe_as_wallet(&mut registry, 7, "nwc", "wallet").await;
        registry.on_terminate(7).await;
        registry
            .cache_info(info_at("wallet-info", "wallet", 1_000))
            .await;

        for i in 0..3 {
            registry
                .cache_info(info_at(
                    &format!("x{i}"),
                    &format!("attacker{i}"),
                    2_000 + i,
                ))
                .await;
        }

        assert!(!stored_info_authors(&registry.storage).contains(&"wallet".to_string()));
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

        assert_eq!(registry.prune_info_cache().await, 0);
        assert_eq!(
            stored_info_authors(&registry.storage.inner),
            vec!["w0", "w1", "w2"]
        );
        assert_eq!(registry.info_count, None, "the hint stays unknown");
        assert_eq!(registry.pinned_authors, None);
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
                .cache_info(info_at(&format!("p{i}"), &wallet, 1_000))
                .await;
        }
        registry.prune_info_cache().await;
        let before = registry.storage.info_list_calls();

        for i in 0..100u64 {
            registry
                .cache_info(info_at(&format!("x{i}"), &format!("x{i:03}"), 2_000 + i))
                .await;
        }

        // One trim frees a tenth of the cap, so at most one per 10 publishes.
        let listings = registry.storage.info_list_calls() - before;
        assert!(listings <= 10, "{listings} listings for 100 publishes");
        assert!(registry.get_info("pinned000").await.is_some());
    });
}

#[test]
fn test_deletion_removes_a_pinned_event() {
    futures::executor::block_on(async {
        let mut registry = WalletRegistry::new(MockStorage::new(), capped(10), test_now);
        subscribe_as_wallet(&mut registry, 7, "nwc", "wallet").await;
        registry
            .cache_info(info_at("wallet-info", "wallet", 1_000))
            .await;
        registry.prune_info_cache().await;
        assert_eq!(registry.pinned_info_count, 1);

        assert!(registry.delete_info_by_event("wallet-info", "wallet").await);

        assert_eq!(stored_info_authors(&registry.storage), Vec::<String>::new());
        assert_eq!(registry.pinned_info_count, 0);
    });
}

// ── the info cache sweep runs once per interval ──

#[test]
fn test_info_sweep_is_due_once_per_interval() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        assert!(registry.info_sweep_due(3600).await, "never ran: due");

        registry.record_info_sweep(3600).await;
        set_test_time(1_700_003_599);
        assert!(!registry.info_sweep_due(3600).await, "one second early");
        set_test_time(1_700_003_600);
        assert!(registry.info_sweep_due(3600).await, "a full interval later");
    });
}

#[test]
fn test_info_sweep_zero_interval_runs_every_time_and_records_nothing() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        registry.record_info_sweep(0).await;
        assert!(registry.info_sweep_due(0).await);
        assert!(!registry
            .storage
            .data
            .lock()
            .unwrap()
            .contains_key(INFO_SWEEP_KEY));
    });
}

#[test]
fn test_info_sweep_waits_when_its_last_run_is_unreadable() {
    futures::executor::block_on(async {
        let registry = WalletRegistry::new(MockStorage::new(), test_limits(), test_now);
        let (registry, _fail) =
            woken_with_failing_reads(&registry.storage, INFO_SWEEP_KEY, test_limits());
        assert!(!registry.info_sweep_due(3600).await);
    });
}

/// A sweep time that cannot be saved leaves the sweep due, so the next alarm
/// runs it again rather than skipping it for an interval it never recorded.
#[test]
fn test_info_sweep_stays_due_when_its_time_cannot_be_saved() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let registry = WalletRegistry::new(MockStorage::with_fail(), test_limits(), test_now);
        registry.record_info_sweep(3600).await;
        assert!(registry.info_sweep_due(3600).await);
    });
}
