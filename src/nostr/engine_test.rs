use super::super::{ClientMessage, Tag};
use super::*;
use crate::common::test_helpers::{
    hex_key, new_test_engine, set_test_time, test_limits, test_now, MockStorage,
};

/// Sends `message` to the engine as the JSON text frame a client would, so
/// tests take the same path as `CloudflareTransport::websocket_message`.
async fn handle_typed(
    engine: &mut NostrEngine<MockStorage>,
    id: u32,
    message: ClientMessage,
) -> Vec<EngineResponse> {
    let frame = match message {
        ClientMessage::Event(event) => serde_json::json!(["EVENT", event]),
        ClientMessage::Req(sub_id, filters) => {
            let mut frame = vec![serde_json::json!("REQ"), serde_json::json!(sub_id)];
            frame.extend(filters.iter().map(|f| serde_json::json!(f)));
            serde_json::Value::Array(frame)
        }
        ClientMessage::Close(sub_id) => serde_json::json!(["CLOSE", sub_id]),
        ClientMessage::BadReq(..) => panic!("a refused REQ has no frame of its own"),
    };
    engine.handle_frame(id, &frame.to_string()).await
}

/// Acknowledges and routes `event` without verifying it, for tests that only
/// care about routing and use unsigned fixtures.
async fn route_verified(
    engine: &mut NostrEngine<MockStorage>,
    id: u32,
    event: Event,
) -> Vec<EngineResponse> {
    let mut responses = vec![EngineResponse::send(
        id,
        RelayMessage::Ok(event.id.clone(), true, String::new()),
    )];
    responses.extend(engine.route_verified_event(event).await.unwrap());
    responses
}

/// Whether a wallet info event is cached for `pubkey`.
async fn has_info(engine: &mut NostrEngine<MockStorage>, pubkey: &str) -> bool {
    engine.registry.info.get(pubkey).await.is_some()
}

#[test]
fn test_engine_req_storage() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        let req = format!(
            r#"["REQ", "sub1", {{"kinds": [23194], "authors": ["{}"]}}]"#,
            hex_key("pk1")
        );
        let msg = ClientMessage::from_json(&req).unwrap();
        let responses = handle_typed(&mut engine, 1, msg).await;

        assert!(responses
            .iter()
            .any(|r| matches!(r.message, RelayMessage::Eose(_))));
    });
}

#[test]
fn test_engine_info_event_routing() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        let event = Event {
            id: "id1".into(),
            pubkey: "pk1".into(),
            created_at: 1000,
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
        };

        engine.registry.info.cache(event).await;

        assert!(has_info(&mut engine, "pk1").await);
    });
}

#[test]
fn test_get_wallet_info_none() {
    let mut engine = new_test_engine();
    futures::executor::block_on(async {
        assert!(!has_info(&mut engine, "pk1").await);
    });
}

#[test]
fn test_virtual_connection_lifecycle() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        let id = 100;
        let _ = engine
            .process_req(
                id,
                "sub1".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    kinds: Some(vec![23194]),
                    ..Default::default()
                }],
            )
            .await;

        let event = Event {
            id: "event1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 23194,
            tags: vec![],
            content: "test".into(),
            sig: "sig".into(),
        };

        let responses = route_verified(&mut engine, 2, event).await;

        assert!(responses.iter().any(|r| {
            if let EngineResponse {
                recipient_id,
                message: RelayMessage::Event(_, event),
            } = r
            {
                *recipient_id == 100 && event.id == "event1"
            } else {
                false
            }
        }));

        engine.process_close(id, "sub1".into()).await;
        let responses_after = route_verified(
            &mut engine,
            2,
            Event {
                id: "event2".into(),
                pubkey: "alice".into(),
                created_at: test_now(),
                kind: 23194,
                tags: vec![],
                content: "test".into(),
                sig: "sig".into(),
            },
        )
        .await;
        assert!(
            !responses_after.iter().any(|r| {
                matches!(r, EngineResponse { recipient_id, .. } if *recipient_id == id)
            }),
            "closed subscription should not receive events"
        );
    });
}

#[test]
fn test_engine_wakeup_logic() {
    futures::executor::block_on(async {
        // 1. Seed the storage with a "hibernated" connection
        let id = 42;
        let pk = "hibernated_pk";
        let storage = MockStorage::new();
        crate::common::test_helpers::seed_subscription(
            &storage,
            id,
            "sub1",
            pk,
            vec![Filter {
                kinds: Some(vec![23194]),
                authors: Some(vec![pk.into()]),
                ..Default::default()
            }],
        )
        .await;

        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        // 2. Handle an event that targets the hibernated pubkey
        let event = Event {
            id: "event1".into(),
            pubkey: pk.into(),
            created_at: test_now(),
            kind: 23194,
            tags: vec![super::super::Tag::P(String::from(pk), vec![])],
            content: "wake up!".into(),
            sig: "sig".into(),
        };

        let responses = route_verified(&mut engine, 99, event).await;

        // 3. The subscription is loaded before matching, so the event reaches it
        assert!(responses.iter().any(|r| matches!(
            r,
            EngineResponse {
                recipient_id: 42,
                ..
            }
        )));
    });
}

#[test]
fn test_engine_uses_clock_for_event_verification() {
    futures::executor::block_on(async {
        let now = 1_700_000_000_u64;
        set_test_time(now);
        let mut engine = new_test_engine();

        let event_json = serde_json::json!(["EVENT", {
            "id": "fake_id",
            "pubkey": "pk1",
            "created_at": now + 901,
            "kind": 23194,
            "tags": [["p", "pk2"]],
            "content": "test",
            "sig": "badsig"
        }])
        .to_string();

        let msg = ClientMessage::from_json(&event_json).unwrap();
        let responses = handle_typed(&mut engine, 1, msg).await;

        let ok_response = responses.iter().find_map(|r| {
            if let EngineResponse {
                message: RelayMessage::Ok(_, success, msg),
                ..
            } = r
            {
                Some((success, msg.clone()))
            } else {
                None
            }
        });

        assert!(ok_response.is_some(), "should get an OK response");
        let (success, msg) = ok_response.unwrap();
        assert!(!success, "event too far in future should be rejected");
        assert!(
            msg.contains("too far"),
            "expected timestamp rejection, got: {msg}"
        );

        set_test_time(now + 901);
        let event_json_recent = serde_json::json!(["EVENT", {
            "id": "fake_id2",
            "pubkey": "pk1",
            "created_at": now + 901,
            "kind": 23194,
            "tags": [["p", "pk2"]],
            "content": "test",
            "sig": "badsig"
        }])
        .to_string();

        let msg = ClientMessage::from_json(&event_json_recent).unwrap();
        let responses = handle_typed(&mut engine, 1, msg).await;

        let ok_response = responses.iter().find_map(|r| {
            if let EngineResponse {
                message: RelayMessage::Ok(_, success, msg),
                ..
            } = r
            {
                Some((success, msg.clone()))
            } else {
                None
            }
        });

        assert!(ok_response.is_some(), "should get an OK response");
        let (success, msg) = ok_response.unwrap();
        assert!(
            msg.contains("invalid"),
            "event within tolerance should fail for id/sig, not timestamp, got: {msg}"
        );
        assert!(!success);
    });
}

#[test]
fn test_kind_5_deletion_with_e_tag() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        // Publish info event for alice
        let info_event = Event {
            id: "info1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
        };
        engine.registry.info.cache(info_event.clone()).await;
        assert!(has_info(&mut engine, "alice").await);

        // Delete it via kind 5 with e-tag referencing the info event
        let deletion_event = Event {
            id: "del1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 5,
            tags: vec![Tag::E("info1".into(), vec![])],
            content: "deleted".into(),
            sig: "sig2".into(),
        };
        engine
            .registry
            .info
            .apply_deletion(&deletion_event)
            .await
            .unwrap();

        // Info should be gone
        assert!(!has_info(&mut engine, "alice").await);
    });
}

#[test]
fn test_kind_5_deletion_unauthorized() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        // Publish info event for alice
        let info_event = Event {
            id: "info1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
        };
        engine.registry.info.cache(info_event.clone()).await;
        assert!(has_info(&mut engine, "alice").await);

        // Try to delete with wrong pubkey (bob)
        let deletion_event = Event {
            id: "del1".into(),
            pubkey: "bob".into(),
            created_at: test_now(),
            kind: 5,
            tags: vec![Tag::E("info1".into(), vec![])],
            content: "deleted".into(),
            sig: "sig2".into(),
        };
        engine
            .registry
            .info
            .apply_deletion(&deletion_event)
            .await
            .unwrap();

        // Info should still be there (bob can't delete alice's info)
        assert!(has_info(&mut engine, "alice").await);
    });
}

#[test]
fn test_kind_5_deletion_with_e_tag_after_hibernation() {
    futures::executor::block_on(async {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let data = Arc::new(Mutex::new(HashMap::new()));
        let storage = MockStorage {
            data: data.clone(),
            fail_put_batch: false.into(),
            ..MockStorage::new()
        };
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let sk = wallet_sk();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let info = signed_event(&sk, 13194, vec![Tag::P(String::from("app"), vec![])], "{}");
        engine.registry.info.cache(info.clone()).await;
        assert!(has_info(&mut engine, pk).await);
        assert!(
            !data.lock().unwrap().contains_key("info-p:app"),
            "caching a p-tagged info event must not write an alias"
        );

        // Simulate hibernation: only the persisted keys survive.
        let snapshot = data.lock().unwrap().clone();
        let restarted_storage = MockStorage::new();
        *restarted_storage.data.lock().unwrap() = snapshot;
        let mut restarted =
            NostrEngine::new_with_storage(restarted_storage, test_limits(), test_now);

        let deletion = signed_event(&sk, 5, vec![Tag::E(info.id.clone(), vec![])], "");
        restarted
            .registry
            .info
            .apply_deletion(&deletion)
            .await
            .unwrap();

        assert!(!has_info(&mut restarted, pk).await);
    });
}

#[test]
fn test_kind_5_deletion_with_e_tag_after_hibernation_unauthorized() {
    futures::executor::block_on(async {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let data = Arc::new(Mutex::new(HashMap::new()));
        let storage = MockStorage {
            data: data.clone(),
            fail_put_batch: false.into(),
            ..MockStorage::new()
        };
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let sk = wallet_sk();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let info = signed_event(&sk, 13194, vec![], "{}");
        engine.registry.info.cache(info.clone()).await;

        let snapshot = data.lock().unwrap().clone();
        let restarted_storage = MockStorage::new();
        *restarted_storage.data.lock().unwrap() = snapshot;
        let mut restarted =
            NostrEngine::new_with_storage(restarted_storage, test_limits(), test_now);

        // Another author cannot delete an event it did not sign.
        let attacker = Event {
            id: "del1".into(),
            pubkey: "attacker".into(),
            created_at: test_now(),
            kind: 5,
            tags: vec![Tag::E(info.id.clone(), vec![])],
            content: String::new(),
            sig: "sig".into(),
        };
        restarted
            .registry
            .info
            .apply_deletion(&attacker)
            .await
            .unwrap();

        assert!(has_info(&mut restarted, pk).await);
    });
}

#[test]
fn test_kind_5_deletion_by_old_e_tag_keeps_republished_info() {
    futures::executor::block_on(async {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let data = Arc::new(Mutex::new(HashMap::new()));
        let storage = MockStorage {
            data: data.clone(),
            fail_put_batch: false.into(),
            ..MockStorage::new()
        };
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let sk = wallet_sk();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let old = signed_event(&sk, 13194, vec![], "{}");
        engine.registry.info.cache(old.clone()).await;

        let snapshot = data.lock().unwrap().clone();
        let restarted_storage = MockStorage::new();
        *restarted_storage.data.lock().unwrap() = snapshot;
        let mut restarted =
            NostrEngine::new_with_storage(restarted_storage, test_limits(), test_now);

        // Republish, then delete using the superseded event id.
        set_test_time(test_now() + 1);
        let new = signed_event(&sk, 13194, vec![], "{}");
        restarted.registry.info.cache(new).await;

        let deletion = signed_event(&sk, 5, vec![Tag::E(old.id, vec![])], "");
        restarted
            .registry
            .info
            .apply_deletion(&deletion)
            .await
            .unwrap();

        assert!(
            has_info(&mut restarted, pk).await,
            "the newer info event must survive deletion of the old id"
        );
    });
}

#[test]
fn test_kind_5_deletion_with_k_tag() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        let info_event = Event {
            id: "info1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
        };
        engine.registry.info.cache(info_event.clone()).await;
        assert!(has_info(&mut engine, "alice").await);

        // Delete via k=13194 tag without e-tag
        let deletion_event = Event {
            id: "del1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 5,
            tags: vec![Tag::Other("k".into(), vec![serde_json::json!("13194")])],
            content: "deleted".into(),
            sig: "sig2".into(),
        };
        engine
            .registry
            .info
            .apply_deletion(&deletion_event)
            .await
            .unwrap();

        assert!(!has_info(&mut engine, "alice").await);
    });
}

/// A deletion without an `e` tag removes only info events up to its own
/// `created_at`, so replaying an old one cannot remove a republished event.
#[test]
fn test_kind_5_deletion_older_than_the_info_keeps_it() {
    futures::executor::block_on(async {
        let k_tag = Tag::Other("k".into(), vec![serde_json::json!("13194")]);
        for tags in [vec![k_tag], vec![]] {
            let mut engine = new_test_engine();
            let info_event = Event {
                id: "info1".into(),
                pubkey: "alice".into(),
                created_at: test_now(),
                kind: 13194,
                tags: vec![],
                content: String::new(),
                sig: "sig1".into(),
            };
            engine.registry.info.cache(info_event).await;

            let deletion_event = Event {
                id: "del1".into(),
                pubkey: "alice".into(),
                created_at: test_now() - 1,
                kind: 5,
                tags,
                content: String::new(),
                sig: "sig2".into(),
            };
            engine
                .registry
                .info
                .apply_deletion(&deletion_event)
                .await
                .unwrap();

            assert!(has_info(&mut engine, "alice").await);
        }
    });
}

#[test]
fn test_validate_event_rejects_invalid_kind() {
    let engine = new_test_engine();
    let event = Event {
        id: "id1".into(),
        pubkey: "pk1".into(),
        created_at: test_now(),
        kind: 1,
        tags: vec![],
        content: String::new(),
        sig: "sig".into(),
    };
    let result = engine.validate_event(&event);
    assert!(result.is_err());
    assert!(result.unwrap_err().1.contains("kind not allowed"));
}

#[test]
fn test_validate_event_accepts_valid_kind() {
    let engine = new_test_engine();
    let event = Event {
        id: "id1".into(),
        pubkey: "pk1".into(),
        created_at: test_now(),
        kind: 13194,
        tags: vec![],
        content: String::new(),
        sig: "badsig".into(),
    };
    let result = engine.validate_event(&event);
    assert!(result.is_err()); // fails at signature, not kind
    assert!(!result.unwrap_err().1.contains("kind not allowed"));
}

#[test]
fn test_route_verified_event_with_info_kind() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        // Subscribe to track info events
        let info_event = Event {
            id: "info1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 13194,
            tags: vec![],
            content: "wallet info".into(),
            sig: "sig1".into(),
        };

        let _ = engine
            .route_verified_event(info_event.clone())
            .await
            .unwrap();
        // route_verified_event does NOT send OK (caller's job) — just caches + routes
        // Verify info was cached
        assert!(has_info(&mut engine, "alice").await);
    });
}

#[test]
fn test_handle_close_removes_subscription() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        let msg = ClientMessage::Close("sub1".into());
        let responses = handle_typed(&mut engine, 1, msg).await;
        // Close should not produce any responses
        assert_eq!(responses, []);
    });
}

#[test]
fn test_on_terminate_removes_state() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        let _ = engine
            .process_req(
                1,
                "sub1".into(),
                vec![Filter {
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await;

        engine.on_terminate(1).await;
        let responses_after = route_verified(
            &mut engine,
            2,
            Event {
                id: "event2".into(),
                pubkey: "alice".into(),
                created_at: test_now(),
                kind: 23194,
                tags: vec![],
                content: "test".into(),
                sig: "sig".into(),
            },
        )
        .await;
        assert!(
            !responses_after.iter().any(|r| {
                matches!(r, EngineResponse { recipient_id, .. } if *recipient_id == 1)
            }),
            "terminated connection should not receive events"
        );
    });
}

/// The internal RPC session must leave no persisted state,
/// or `load_indexed` resurrects it on the next round trip.
#[test]
fn test_internal_rpc_session_terminate_leaves_no_state() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let _ = engine
            .handle_req(
                42,
                "rpc_sub".to_string(),
                vec![Filter {
                    e_tags: Some(vec!["req-1".into()]),
                    p_tags: Some(vec!["app-pk".into()]),
                    ..Default::default()
                }],
            )
            .await;

        engine.on_terminate(42).await;

        let keys: Vec<String> = data.lock().unwrap().keys().cloned().collect();
        assert!(
            keys.is_empty(),
            "terminated session leaked persisted state: {keys:?}"
        );
        assert!(
            !engine.registry.has_subscriptions(42).await,
            "terminated session must not restore"
        );
    });
}

/// Success path: `CLOSE` alone must prune `etag:`.
#[test]
fn test_close_prunes_internal_rpc_indexes() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let _ = engine
            .handle_req(
                7,
                "rpc_sub".to_string(),
                vec![Filter {
                    e_tags: Some(vec!["req-9".into()]),
                    p_tags: Some(vec!["app-pk".into()]),
                    ..Default::default()
                }],
            )
            .await;

        let _ = engine.process_close(7, "rpc_sub".to_string()).await;

        let keys: Vec<String> = data.lock().unwrap().keys().cloned().collect();
        assert!(
            keys.is_empty(),
            "CLOSE left persisted state behind: {keys:?}"
        );
        assert!(!engine.registry.has_subscriptions(7).await);
    });
}

#[test]
fn test_req_filter_too_broad() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        let msg = ClientMessage::Req("sub1".into(), vec![Filter::default()]);
        let responses = handle_typed(&mut engine, 1, msg).await;
        assert!(responses
            .iter()
            .any(|r| matches!(r.message, RelayMessage::Closed(_, _))));
    });
}

#[test]
fn test_handle_req_returns_closed_on_storage_failure() {
    futures::executor::block_on(async {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        let storage = crate::common::test_helpers::MockStorage {
            data: Arc::new(Mutex::new(HashMap::new())),
            fail_put_batch: true.into(),
            ..MockStorage::new()
        };
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let responses = engine
            .handle_req(
                1,
                "sub1".into(),
                vec![Filter {
                    kinds: Some(vec![23194]),
                    authors: Some(vec![hex_key("alice")]),
                    ..Default::default()
                }],
            )
            .await;

        assert_eq!(responses.len(), 1, "should only have CLOSED response");
        let EngineResponse {
            recipient_id,
            message,
        } = &responses[0];
        assert_eq!(*recipient_id, 1);
        match message {
            RelayMessage::Closed(sub_id, reason) => {
                assert_eq!(sub_id, "sub1");
                assert_eq!(reason, "error: could not save subscription");
            }
            other => panic!("expected CLOSED, got: {other:?}"),
        }
    });
}

#[test]
fn test_handle_req_internal_returns_closed_on_storage_failure() {
    futures::executor::block_on(async {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        let storage = crate::common::test_helpers::MockStorage {
            data: Arc::new(Mutex::new(HashMap::new())),
            fail_put_batch: true.into(),
            ..MockStorage::new()
        };
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let responses = engine
            .handle_req(
                1,
                "sub1".into(),
                vec![Filter {
                    kinds: Some(vec![23194]),
                    authors: Some(vec![hex_key("alice")]),
                    ..Default::default()
                }],
            )
            .await;

        assert_eq!(responses.len(), 1, "should only have CLOSED response");
        let EngineResponse {
            recipient_id,
            message,
        } = &responses[0];
        assert_eq!(*recipient_id, 1);
        match message {
            RelayMessage::Closed(sub_id, reason) => {
                assert_eq!(sub_id, "sub1");
                assert_eq!(reason, "error: could not save subscription");
            }
            other => panic!("expected CLOSED, got: {other:?}"),
        }
    });
}

#[test]
fn test_kind_5_deletion_no_tags() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();

        let info_event = Event {
            id: "info1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig1".into(),
        };
        engine.registry.info.cache(info_event.clone()).await;
        assert!(has_info(&mut engine, "alice").await);

        // Delete with no e/k tags (delete all events by this author)
        let deletion_event = Event {
            id: "del1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 5,
            tags: vec![],
            content: "deleted".into(),
            sig: "sig2".into(),
        };
        engine
            .registry
            .info
            .apply_deletion(&deletion_event)
            .await
            .unwrap();

        assert!(!has_info(&mut engine, "alice").await);
    });
}

use crate::common::signing::{signed_event, wallet_sk};
use crate::common::storage_doubles::InfoReads;
use k256::schnorr::{signature::hazmat::PrehashSigner, SigningKey};

fn ok_response(responses: &[EngineResponse]) -> (bool, String) {
    responses
        .iter()
        .find_map(|r| match r {
            EngineResponse {
                message: RelayMessage::Ok(_, success, msg),
                ..
            } => Some((*success, msg.clone())),
            _ => None,
        })
        .expect("expected an OK response")
}

#[test]
fn test_handle_typed_caches_info_event() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();

        let event = signed_event(
            &wallet_sk(),
            13194,
            vec![Tag::Other(
                "encryption".into(),
                vec![serde_json::json!("nip44_v2")],
            )],
            "{}",
        );
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(event)).await;

        assert!(ok_response(&responses).0);
        assert!(
            has_info(&mut engine, crate::common::test_helpers::TEST_WALLET_PK).await,
            "info event must be cached"
        );
    });
}

#[test]
fn test_handle_typed_deletion_removes_cached_info() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();
        let sk = wallet_sk();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;

        let info = signed_event(&sk, 13194, vec![], "{}");
        engine.registry.info.cache(info.clone()).await;
        assert!(has_info(&mut engine, pk).await);

        let deletion = signed_event(&sk, 5, vec![Tag::E(info.id, vec![])], "");
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(deletion)).await;

        assert!(ok_response(&responses).0);
        assert!(!has_info(&mut engine, pk).await);
    });
}

#[test]
fn test_handle_typed_blocks_disallowed_kind() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();

        // A correctly signed kind 1 event is still rejected by the allow list.
        let event = signed_event(&wallet_sk(), 1, vec![], "text");
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(event)).await;
        let (success, msg) = ok_response(&responses);
        assert!(!success);
        assert!(msg.contains("kind not allowed"), "{msg}");

        // A disallowed kind with a broken signature still reports the kind
        // rejection, because the kind check runs before verification.
        let mut broken = signed_event(&wallet_sk(), 1, vec![], "text");
        broken.id = "tampered".into();
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(broken)).await;
        let (success, msg) = ok_response(&responses);
        assert!(!success);
        assert!(msg.contains("kind not allowed"), "{msg}");
    });
}

#[test]
fn test_route_verified_event_deletion_removes_cached_info() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();
        let sk = wallet_sk();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;

        let info = signed_event(&sk, 13194, vec![], "{}");
        engine.registry.info.cache(info.clone()).await;

        let deletion = signed_event(&sk, 5, vec![Tag::E(info.id, vec![])], "");
        let responses = engine.route_verified_event(deletion).await.unwrap();

        assert!(!responses.iter().any(|r| matches!(
            r,
            EngineResponse {
                message: RelayMessage::Ok(..),
                ..
            }
        )));
        assert!(!has_info(&mut engine, pk).await);
    });
}

#[test]
fn test_validate_event_accepts_nwc_kinds() {
    set_test_time(crate::util::now());
    let engine = new_test_engine();
    let sk = wallet_sk();

    for kind in [23194u64, 23195, 23196, 23197] {
        let tags = match kind {
            23195 => vec![
                Tag::P(String::from("recipient"), vec![]),
                Tag::E("event".into(), vec![]),
            ],
            _ => vec![Tag::P(String::from("recipient"), vec![])],
        };
        let event = signed_event(&sk, kind, tags, "");
        assert_eq!(engine.validate_event(&event), Ok(()), "kind {kind}");
    }
}

#[test]
fn test_route_verified_event_delivers_to_subscriber() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;

        let responses = handle_typed(
            &mut engine,
            2,
            ClientMessage::Req(
                "sub1".into(),
                vec![Filter {
                    kinds: Some(vec![23194]),
                    authors: Some(vec![pk.into()]),
                    ..Default::default()
                }],
            ),
        )
        .await;
        assert!(responses.iter().any(|r| matches!(
            r,
            EngineResponse {
                message: RelayMessage::Eose(_),
                ..
            }
        )));

        let event = signed_event(&wallet_sk(), 23194, vec![], "payload");
        let event_id = event.id.clone();
        let responses = engine.route_verified_event(event).await.unwrap();

        assert!(
            responses.iter().any(|r| matches!(
                r,
                EngineResponse {
                    recipient_id: 2,
                    message: RelayMessage::Event(sub_id, e),
                } if sub_id == "sub1" && e.id == event_id
            )),
            "subscriber must receive the event: {responses:?}"
        );
    });
}

#[test]
fn test_route_verified_event_wakes_hibernated_subscriber() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let storage = MockStorage::new();
        crate::common::test_helpers::seed_subscription(
            &storage,
            42,
            "sub1",
            crate::common::test_helpers::TEST_WALLET_PK,
            vec![Filter {
                kinds: Some(vec![23194]),
                authors: Some(vec![crate::common::test_helpers::TEST_WALLET_PK.into()]),
                ..Default::default()
            }],
        )
        .await;
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let event = signed_event(&wallet_sk(), 23194, vec![], "payload");
        let responses = engine.route_verified_event(event).await.unwrap();

        assert!(
            matches!(
                responses.as_slice(),
                [EngineResponse {
                    recipient_id: 42,
                    message: RelayMessage::Event(..),
                }]
            ),
            "{responses:?}"
        );
    });
}

#[test]
fn test_process_req_replays_cached_info() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;

        let info = Event {
            id: "info1".into(),
            pubkey: pk.into(),
            created_at: test_now(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig".into(),
        };
        engine.registry.info.cache(info.clone()).await;

        let responses = engine
            .process_req(
                1,
                "sub1".into(),
                vec![Filter {
                    kinds: Some(vec![13194]),
                    authors: Some(vec![pk.into()]),
                    ..Default::default()
                }],
            )
            .await;

        let event_count = responses
            .iter()
            .filter(|r| {
                matches!(
                    r,
                    EngineResponse {
                        message: RelayMessage::Event(..),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(
            event_count, 1,
            "cached info must be replayed: {responses:?}"
        );
        assert!(matches!(
            responses.last(),
            Some(EngineResponse { message: RelayMessage::Eose(sub), .. }) if sub == "sub1"
        ));
    });
}

#[test]
fn test_process_req_limit_stops_after_cached_info() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        for (i, pk) in ["pk1", "pk2"].iter().enumerate() {
            let info = Event {
                id: format!("info{i}"),
                pubkey: (*pk).into(),
                created_at: test_now(),
                kind: 13194,
                tags: vec![],
                content: String::new(),
                sig: "sig".into(),
            };
            engine.registry.info.cache(info).await;
        }

        let responses = engine
            .process_req(
                1,
                "sub1".into(),
                vec![Filter {
                    kinds: Some(vec![13194]),
                    authors: Some(vec!["pk1".into(), "pk2".into()]),
                    limit: Some(1),
                    ..Default::default()
                }],
            )
            .await;

        let events = responses
            .iter()
            .filter(|r| {
                matches!(
                    r,
                    EngineResponse {
                        message: RelayMessage::Event(..),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(events, 1, "limit must cap replayed info events");
        assert!(matches!(
            responses.last(),
            Some(EngineResponse {
                message: RelayMessage::Eose(_),
                ..
            })
        ));
    });
}

#[test]
fn test_engine_subscribe_then_load() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let filters = vec![Filter {
            authors: Some(vec!["alice".into()]),
            ..Default::default()
        }];
        engine
            .registry
            .subscribe(9, "sub1".into(), filters)
            .await
            .unwrap();
        assert!(engine.registry.has_subscriptions(9).await);

        let responses = route_verified(
            &mut engine,
            1,
            Event {
                id: "e1".into(),
                pubkey: "alice".into(),
                created_at: test_now(),
                kind: 23194,
                tags: vec![],
                content: String::new(),
                sig: "sig".into(),
            },
        )
        .await;
        assert!(responses.iter().any(|r| matches!(
            r,
            EngineResponse {
                recipient_id: 9,
                ..
            }
        )));
    });
}

#[test]
fn test_kind_5_deletion_with_unknown_e_tag() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let info = Event {
            id: "info1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig".into(),
        };
        engine.registry.info.cache(info).await;

        let deletion = Event {
            id: "del1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 5,
            tags: vec![Tag::E("unknown_event".into(), vec![])],
            content: String::new(),
            sig: "sig".into(),
        };
        engine
            .registry
            .info
            .apply_deletion(&deletion)
            .await
            .unwrap();

        assert!(has_info(&mut engine, "alice").await);
    });
}

#[test]
fn test_kind_5_deletion_with_unrelated_k_tag() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let info = Event {
            id: "info1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 13194,
            tags: vec![],
            content: String::new(),
            sig: "sig".into(),
        };
        engine.registry.info.cache(info).await;

        let deletion = Event {
            id: "del1".into(),
            pubkey: "alice".into(),
            created_at: test_now(),
            kind: 5,
            tags: vec![Tag::Other("k".into(), vec![serde_json::json!("23194")])],
            content: String::new(),
            sig: "sig".into(),
        };
        engine
            .registry
            .info
            .apply_deletion(&deletion)
            .await
            .unwrap();

        assert!(has_info(&mut engine, "alice").await);
    });
}

// ── Filter reach: `#p` info replay, `#e` / `ids`-only subscriptions ──

fn info_event_for(id: &str, p_tags: Vec<Tag>) -> Event {
    Event {
        id: id.into(),
        pubkey: hex_key("wallet"),
        created_at: test_now(),
        kind: 13194,
        tags: p_tags,
        content: "get_info".into(),
        sig: "sig".into(),
    }
}

fn replay_events(responses: &[EngineResponse]) -> Vec<(String, String)> {
    responses
        .iter()
        .filter_map(|r| match r {
            EngineResponse {
                message: RelayMessage::Event(sub_id, event),
                ..
            } => Some((sub_id.clone(), event.id.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn test_req_does_not_replay_info_for_a_p_tag_scoped_app() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        engine
            .registry
            .info
            .cache(info_event_for(
                "info1",
                vec![Tag::P(hex_key("app"), vec![])],
            ))
            .await;

        // A wallet announcing itself to an app through a `p` tag is not a
        // discovery path this relay serves: the info event is cached under its
        // author only, so an app-scoped REQ gets EOSE and nothing else.
        let req = format!(
            r##"["REQ","nwa",{{"kinds":[13194],"#p":["{}"]}}]"##,
            hex_key("app")
        );
        let msg = ClientMessage::from_json(&req).unwrap();
        let responses = handle_typed(&mut engine, 1, msg).await;

        assert_eq!(replay_events(&responses), []);
        assert!(responses.iter().any(|r| matches!(
            r,
            EngineResponse {
                message: RelayMessage::Eose(_),
                ..
            }
        )));

        // The same event still reaches a subscriber that names the author.
        let req = format!(
            r#"["REQ","author",{{"kinds":[13194],"authors":["{}"]}}]"#,
            hex_key("wallet")
        );
        let msg = ClientMessage::from_json(&req).unwrap();
        let responses = handle_typed(&mut engine, 1, msg).await;
        assert_eq!(
            replay_events(&responses),
            vec![("author".to_string(), "info1".to_string())]
        );
    });
}

#[test]
fn test_req_replays_info_once_when_author_and_p_tag_match() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        // Both filter values resolve to the same cached event, so the replay
        // must deduplicate them.
        engine
            .registry
            .info
            .cache(info_event_for(
                "info1",
                vec![Tag::P(hex_key("wallet"), vec![])],
            ))
            .await;

        let wallet = hex_key("wallet");
        let req = format!(
            r##"["REQ","both",{{"kinds":[13194],"authors":["{wallet}"],"#p":["{wallet}"]}}]"##
        );
        let msg = ClientMessage::from_json(&req).unwrap();
        let responses = handle_typed(&mut engine, 1, msg).await;

        assert_eq!(
            replay_events(&responses).len(),
            1,
            "the same cached info event must not be replayed twice"
        );
    });
}

#[test]
fn test_e_tag_only_subscription_receives_event() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();

        let request_id = hex_key("req1");
        let req = format!(r##"["REQ","sub-e",{{"kinds":[23195],"#e":["{request_id}"]}}]"##);
        let msg = ClientMessage::from_json(&req).unwrap();
        let _ = handle_typed(&mut engine, 1, msg).await;

        let event = signed_event(
            &wallet_sk(),
            23195,
            vec![
                Tag::P(
                    String::from(crate::common::test_helpers::TEST_WALLET_PK),
                    vec![],
                ),
                Tag::E(request_id, vec![]),
            ],
            "ciphertext",
        );
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(event.clone())).await;

        assert!(ok_response(&responses).0, "event must be accepted");
        assert_eq!(
            replay_events(&responses),
            vec![("sub-e".to_string(), event.id)]
        );
    });
}

#[test]
fn test_ids_only_subscription_receives_event() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();

        let event = signed_event(
            &wallet_sk(),
            23195,
            vec![
                Tag::P(
                    String::from(crate::common::test_helpers::TEST_WALLET_PK),
                    vec![],
                ),
                Tag::E("req1".into(), vec![]),
            ],
            "ciphertext",
        );
        let msg =
            ClientMessage::from_json(&format!(r#"["REQ","sub-id",{{"ids":["{}"]}}]"#, event.id))
                .unwrap();
        let _ = handle_typed(&mut engine, 1, msg).await;

        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(event.clone())).await;

        assert_eq!(
            replay_events(&responses),
            vec![("sub-id".to_string(), event.id)]
        );
    });
}

#[test]
fn test_route_delivers_to_every_subscribed_connection() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;

        for (conn, sub_id) in [(1u32, "app_a"), (2, "app_b")] {
            engine
                .handle_req(
                    conn,
                    sub_id.into(),
                    vec![Filter {
                        kinds: Some(vec![23194]),
                        authors: Some(vec![pk.into()]),
                        ..Default::default()
                    }],
                )
                .await;
        }

        let event = signed_event(&wallet_sk(), 23194, vec![], "payload");
        let event_id = event.id.clone();
        let responses = engine.route_verified_event(event).await.unwrap();

        let mut recipients: Vec<(u32, String)> = responses
            .iter()
            .filter_map(|r| match r {
                EngineResponse {
                    recipient_id,
                    message: RelayMessage::Event(sub_id, e),
                } if e.id == event_id => Some((*recipient_id, sub_id.clone())),
                _ => None,
            })
            .collect();
        recipients.sort();
        assert_eq!(
            recipients,
            vec![(1, "app_a".to_string()), (2, "app_b".to_string())],
            "both subscribers must receive the event: {responses:?}"
        );
    });
}

#[test]
fn test_route_delivers_to_same_sub_id_on_two_connections() {
    futures::executor::block_on(async {
        set_test_time(crate::util::now());
        let mut engine = new_test_engine();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let filter = Filter {
            kinds: Some(vec![23194]),
            authors: Some(vec![pk.into()]),
            ..Default::default()
        };

        for conn in [1u32, 2] {
            engine
                .handle_req(conn, "sub1".into(), vec![filter.clone()])
                .await;
        }

        let event = signed_event(&wallet_sk(), 23194, vec![], "payload");
        let event_id = event.id.clone();
        let responses = engine.route_verified_event(event).await.unwrap();

        let mut recipients: Vec<u32> = responses
            .iter()
            .filter_map(|r| match r {
                EngineResponse {
                    recipient_id,
                    message: RelayMessage::Event(_, e),
                } if e.id == event_id => Some(*recipient_id),
                _ => None,
            })
            .collect();
        recipients.sort_unstable();
        assert_eq!(recipients, vec![1, 2]);
    });
}

#[test]
fn test_handle_req_rejects_filter_with_too_many_values() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let authors: Vec<String> = (0..11).map(|i| format!("author{i}")).collect();
        let responses = engine
            .handle_req(
                1,
                "sub1".into(),
                vec![Filter {
                    kinds: Some(vec![23194]),
                    authors: Some(authors),
                    ..Default::default()
                }],
            )
            .await;

        assert_eq!(responses.len(), 1, "expected only a CLOSED: {responses:?}");
        match &responses[0] {
            EngineResponse {
                recipient_id: 1,
                message: RelayMessage::Closed(sub_id, reason),
            } => {
                assert_eq!(sub_id, "sub1");
                assert_eq!(
                    reason,
                    "invalid: filter too large (max 10 values per field)"
                );
            }
            other => panic!("expected CLOSED, got: {other:?}"),
        }
        assert!(
            data.lock().unwrap().is_empty(),
            "a rejected filter must not write routing keys"
        );
    });
}

#[test]
fn test_handle_req_rejects_oversized_sub_id() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);

        let sub_id = "s".repeat(crate::nostr::limits::MAX_SUB_ID_LENGTH + 1);
        let responses = engine
            .handle_req(
                1,
                sub_id.clone(),
                vec![Filter {
                    kinds: Some(vec![23194]),
                    authors: Some(vec!["alice".into()]),
                    ..Default::default()
                }],
            )
            .await;

        assert_eq!(responses.len(), 1, "expected only a CLOSED: {responses:?}");
        match &responses[0] {
            EngineResponse {
                recipient_id: 1,
                message: RelayMessage::Closed(closed_sub_id, reason),
            } => {
                assert_eq!(closed_sub_id, &sub_id);
                assert!(
                    reason.starts_with("invalid: subscription id too long"),
                    "unexpected reason: {reason}"
                );
            }
            other => panic!("expected CLOSED, got: {other:?}"),
        }
        assert!(
            data.lock().unwrap().is_empty(),
            "a rejected subscription must not write routing keys"
        );
    });
}

#[test]
fn test_handle_req_rejects_routing_key_budget_overrun() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let limits = Limits {
            max_routing_keys_per_connection: 5,
            ..test_limits()
        };
        let mut engine = NostrEngine::new_with_storage(storage, limits, test_now);

        // 4 authors + 4 `#p` values = 8 routing keys, all inside the
        // per-field cap but over the connection budget.
        let responses = engine
            .handle_req(
                1,
                "sub1".into(),
                vec![Filter {
                    authors: Some((0..4).map(|i| hex_key(&format!("author{i}"))).collect()),
                    kinds: Some(vec![23194]),
                    p_tags: Some((0..4).map(|i| hex_key(&format!("payee{i}"))).collect()),
                    ..Default::default()
                }],
            )
            .await;

        assert_eq!(responses.len(), 1, "expected only a CLOSED: {responses:?}");
        match &responses[0] {
            EngineResponse {
                recipient_id: 1,
                message: RelayMessage::Closed(sub_id, reason),
            } => {
                assert_eq!(sub_id, "sub1");
                assert!(
                    reason.contains("too many routing keys"),
                    "unexpected reason: {reason}"
                );
            }
            other => panic!("expected CLOSED, got: {other:?}"),
        }
        assert!(
            data.lock().unwrap().is_empty(),
            "a rejected subscription must not write routing keys"
        );
    });
}

#[test]
fn test_engine_has_subscriptions_tracks_req_and_close() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        assert!(!engine.has_subscriptions(1).await);

        let req = format!(
            r#"["REQ", "sub1", {{"kinds": [23194], "authors": ["{}"]}}]"#,
            hex_key("pk1")
        );
        let msg = ClientMessage::from_json(&req).unwrap();
        handle_typed(&mut engine, 1, msg).await;
        assert!(engine.has_subscriptions(1).await);

        let close = r#"["CLOSE", "sub1"]"#;
        let msg = ClientMessage::from_json(close).unwrap();
        handle_typed(&mut engine, 1, msg).await;
        assert!(!engine.has_subscriptions(1).await);
    });
}

type StoredData =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>>>;

/// An engine whose info events expire after a minute, and its stored data.
fn engine_with_short_ttl() -> (NostrEngine<MockStorage>, StoredData) {
    let storage = MockStorage::new();
    let data = storage.data.clone();
    let limits = Limits {
        info_ttl_seconds: 60,
        ..test_limits()
    };
    (
        NostrEngine::new_with_storage(storage, limits, test_now),
        data,
    )
}

async fn cache_expired_info(engine: &mut NostrEngine<MockStorage>, wallet: &str) {
    let event = Event {
        id: format!("info-{wallet}"),
        pubkey: hex_key(wallet),
        created_at: test_now() - 61,
        kind: 13194,
        tags: vec![],
        content: String::new(),
        sig: "sig".into(),
    };
    engine.registry.info.cache(event).await;
}

fn stores(data: &StoredData, key: &str) -> bool {
    data.lock().unwrap().contains_key(key)
}

/// A dead connection pins its wallet's info event until its state is removed,
/// so the trim must come after the orphan sweep to expire it in one run.
#[test]
fn test_maintenance_removes_orphans_before_it_trims() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let (mut engine, data) = engine_with_short_ttl();
        engine
            .handle_req(1, "s".into(), vec![author_filter("wallet")])
            .await;
        cache_expired_info(&mut engine, "wallet").await;
        let info_key = format!("info:{}", hex_key("wallet"));

        let live = HashSet::from([1]);
        assert_eq!(engine.run_maintenance(&live, 3600, 0).await, 0);
        assert!(stores(&data, &info_key), "pinned by a live connection");

        set_test_time(1_700_003_600);
        assert_eq!(engine.run_maintenance(&HashSet::new(), 3600, 0).await, 1);
        assert!(!stores(&data, "conn:1"));
        assert!(!stores(&data, &info_key));
    });
}

#[test]
fn test_maintenance_trims_once_per_info_interval() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let (mut engine, data) = engine_with_short_ttl();
        let live = HashSet::new();
        let first = format!("info:{}", hex_key("first"));
        let second = format!("info:{}", hex_key("second"));

        cache_expired_info(&mut engine, "first").await;
        engine.run_maintenance(&live, 0, 3600).await;
        assert!(!stores(&data, &first));

        cache_expired_info(&mut engine, "second").await;
        set_test_time(1_700_003_599);
        engine.run_maintenance(&live, 0, 3600).await;
        assert!(stores(&data, &second), "one second early");

        set_test_time(1_700_003_600);
        engine.run_maintenance(&live, 0, 3600).await;
        assert!(!stores(&data, &second));
    });
}

/// 0 means "never" for the orphan sweep and "every time" for the trim.
#[test]
fn test_maintenance_zero_intervals() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let (mut engine, data) = engine_with_short_ttl();
        engine
            .handle_req(1, "s".into(), vec![author_filter("other")])
            .await;

        for wallet in ["first", "second"] {
            cache_expired_info(&mut engine, wallet).await;
            assert_eq!(engine.run_maintenance(&HashSet::new(), 0, 0).await, 0);
            assert!(!stores(&data, &format!("info:{}", hex_key(wallet))));
        }
        assert!(stores(&data, "conn:1"), "the orphan sweep is off");
    });
}

fn closed_reason(responses: &[EngineResponse]) -> Option<String> {
    responses.iter().find_map(|r| match r {
        EngineResponse {
            message: RelayMessage::Closed(_, reason),
            ..
        } => Some(reason.clone()),
        _ => None,
    })
}

fn author_filter(label: &str) -> Filter {
    Filter {
        kinds: Some(vec![23194]),
        authors: Some(vec![hex_key(label)]),
        ..Default::default()
    }
}

#[test]
fn test_req_over_the_filter_limit_is_closed_and_writes_nothing() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
        let max = test_limits().max_filters_per_req;

        let filters = (0..=max).map(|i| author_filter(&format!("w{i}"))).collect();
        let responses = engine.handle_req(1, "big".into(), filters).await;
        assert_eq!(
            closed_reason(&responses),
            Some(format!("invalid: too many filters (max {max})"))
        );
        assert!(data.lock().unwrap().is_empty());

        let filters = (0..max).map(|i| author_filter(&format!("w{i}"))).collect();
        let responses = engine.handle_req(1, "fits".into(), filters).await;
        assert_eq!(closed_reason(&responses), None);
    });
}

#[test]
fn test_req_with_a_too_broad_filter_is_closed() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let filter = Filter {
            kinds: Some(vec![23194]),
            ..Default::default()
        };
        let responses = engine.handle_req(1, "s".into(), vec![filter]).await;
        assert_eq!(
            closed_reason(&responses).as_deref(),
            Some("invalid: filter too broad")
        );
    });
}

#[test]
fn test_req_with_a_non_hex_filter_value_is_closed_and_writes_nothing() {
    futures::executor::block_on(async {
        let good = hex_key("wallet");
        let bad_values = [
            "alice".to_string(),
            good.to_uppercase(),
            good[..63].to_string(),
            format!("{good}0"),
        ];
        for bad in bad_values {
            for field in ["ids", "authors", "#p", "#e"] {
                let storage = MockStorage::new();
                let data = storage.data.clone();
                let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
                let filter: Filter = serde_json::from_value(serde_json::json!({
                    "kinds": [23194],
                    field: [bad],
                }))
                .unwrap();
                let responses = engine.handle_req(1, "s".into(), vec![filter]).await;
                let reason = closed_reason(&responses).unwrap_or_default();
                assert!(
                    reason.starts_with("invalid: filter values"),
                    "{field}={bad}: {reason}"
                );
                assert!(data.lock().unwrap().is_empty(), "{field}={bad}");
            }
        }
    });
}

#[test]
fn test_replay_reads_each_wallet_once_however_many_filters_name_it() {
    futures::executor::block_on(async {
        let keys = std::rc::Rc::default();
        let storage = InfoReads {
            inner: MockStorage::new(),
            keys: std::rc::Rc::clone(&keys),
        };
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
        let wallet = hex_key("wallet");
        let named_twice = Filter {
            kinds: Some(vec![13194]),
            authors: Some(vec![wallet.clone()]),
            p_tags: Some(vec![wallet.clone()]),
            ..Default::default()
        };

        let filters = vec![named_twice.clone(), named_twice.clone(), named_twice];
        engine.handle_req(1, "s".into(), filters).await;

        assert_eq!(*keys.borrow(), vec![format!("info:{wallet}")]);
    });
}

/// An NWC filter can never receive an info event, so reading `info:` for its
/// authors and `#p` would only cost storage rows.
#[test]
fn test_replay_reads_no_wallet_for_filters_without_the_info_kind() {
    futures::executor::block_on(async {
        let keys = std::rc::Rc::default();
        let storage = InfoReads {
            inner: MockStorage::new(),
            keys: std::rc::Rc::clone(&keys),
        };
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
        let (wallet, app, any) = (hex_key("wallet"), hex_key("app"), hex_key("any"));
        let requests = Filter {
            kinds: Some(vec![23194]),
            p_tags: Some(vec![wallet]),
            ..Default::default()
        };
        let responses = Filter {
            kinds: Some(vec![23195, 13194]),
            authors: Some(vec![app.clone()]),
            ..Default::default()
        };
        let no_kinds = Filter {
            p_tags: Some(vec![any.clone()]),
            ..Default::default()
        };

        engine
            .handle_req(1, "s".into(), vec![requests, responses, no_kinds])
            .await;

        assert_eq!(
            *keys.borrow(),
            vec![format!("info:{app}"), format!("info:{any}")]
        );
    });
}

fn info_req(sub_id: &str, filter: &serde_json::Value) -> ClientMessage {
    ClientMessage::from_json(&serde_json::json!(["REQ", sub_id, filter]).to_string()).unwrap()
}

/// A forged info event: the id is right for the wallet's key, but another key
/// signed it. Without the signature check anyone could replace a wallet's
/// advertised methods and encryption.
#[test]
fn test_forged_info_event_is_refused_and_not_cached() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
        let other_key = SigningKey::from_slice(&[2u8; 32]).unwrap();
        let mut forged = signed_event(&wallet_sk(), 13194, vec![], "nip04");
        let (_, id_bytes) = Event::compute_id(
            &forged.pubkey,
            forged.created_at,
            forged.kind,
            &forged.tags,
            &forged.content,
        )
        .unwrap();
        forged.sig = hex::encode(other_key.sign_prehash(&id_bytes).unwrap().to_bytes());

        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(forged)).await;

        assert_eq!(
            ok_response(&responses),
            (false, "invalid: signature verification failed".to_string())
        );
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        assert!(!data.lock().unwrap().contains_key(&format!("info:{pk}")));
        assert!(!has_info(&mut engine, pk).await);
    });
}

/// Anyone can send a wallet's older info event again, so it must not reach
/// live subscribers any more than it may replace the cache.
#[test]
fn test_superseded_info_event_is_not_sent_to_live_subscribers() {
    futures::executor::block_on(async {
        let now = 1_700_000_000;
        set_test_time(now);
        let mut engine = new_test_engine();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let req = info_req(
            "info",
            &serde_json::json!({"kinds": [13194], "authors": [pk]}),
        );
        handle_typed(&mut engine, 1, req).await;

        let newer = signed_event(&wallet_sk(), 13194, vec![], "newer");
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(newer.clone())).await;
        assert_eq!(
            replay_events(&responses),
            vec![("info".to_string(), newer.id.clone())]
        );

        set_test_time(now - 10);
        let older = signed_event(&wallet_sk(), 13194, vec![], "older");
        set_test_time(now);
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(older.clone())).await;
        assert_eq!(ok_response(&responses), (true, String::new()));
        assert_eq!(replay_events(&responses), vec![]);

        let cached = engine.registry.info.get(pk).await.unwrap();
        assert_eq!(cached.id, newer.id);

        // The current event sent again is still current.
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(newer.clone())).await;
        assert_eq!(
            replay_events(&responses),
            vec![("info".to_string(), newer.id)]
        );
    });
}

/// Replay is by author key, but the event must still match the filter.
#[test]
fn test_replay_sends_only_cached_info_that_matches_the_filter() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let mut engine = new_test_engine();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let info = signed_event(&wallet_sk(), 13194, vec![], "pay_invoice");
        handle_typed(&mut engine, 1, ClientMessage::Event(info.clone())).await;

        let other_kind = serde_json::json!({"kinds": [23195], "authors": [pk]});
        let too_new =
            serde_json::json!({"kinds": [13194], "authors": [pk], "since": info.created_at + 1});
        for (sub_id, filter) in [("other-kind", other_kind), ("too-new", too_new)] {
            let responses = handle_typed(&mut engine, 1, info_req(sub_id, &filter)).await;
            assert!(replay_events(&responses).is_empty(), "{sub_id}");
        }

        let matching = serde_json::json!({"kinds": [13194], "authors": [pk]});
        let responses = handle_typed(&mut engine, 1, info_req("match", &matching)).await;
        assert_eq!(
            replay_events(&responses),
            vec![("match".to_string(), info.id)]
        );
    });
}

/// With an `e` tag the deletion is by id only: a `k` tag next to it must not
/// widen it into deleting the author's info event.
#[test]
fn test_deletion_with_e_and_k_tags_deletes_by_id_only() {
    futures::executor::block_on(async {
        set_test_time(1_700_000_000);
        let mut engine = new_test_engine();
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let info = signed_event(&wallet_sk(), 13194, vec![], "pay_invoice");
        handle_typed(&mut engine, 1, ClientMessage::Event(info)).await;

        let deletion = signed_event(
            &wallet_sk(),
            5,
            vec![
                Tag::E(hex_key("some other event"), vec![]),
                Tag::Other("k".into(), vec![serde_json::json!("13194")]),
            ],
            "",
        );
        let responses = handle_typed(&mut engine, 1, ClientMessage::Event(deletion)).await;

        assert!(ok_response(&responses).0);
        assert!(has_info(&mut engine, pk).await);
    });
}

/// The longest allowed sub id is accepted; one byte more is not.
#[test]
fn test_handle_req_accepts_a_sub_id_of_the_maximum_length() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let sub_id = "s".repeat(crate::nostr::limits::MAX_SUB_ID_LENGTH);
        let filter = Filter {
            kinds: Some(vec![23194]),
            authors: Some(vec![hex_key("alice")]),
            ..Default::default()
        };

        let responses = engine.handle_req(1, sub_id.clone(), vec![filter]).await;

        assert_eq!(closed_reason(&responses), None);
        assert!(responses.iter().any(|r| matches!(
            r,
            EngineResponse { message: RelayMessage::Eose(id), .. } if *id == sub_id
        )));
    });
}

// ── frames as the transport hands them over ──

fn notice_of(responses: &[EngineResponse]) -> Option<&str> {
    match responses {
        [EngineResponse {
            message: RelayMessage::Notice(text),
            ..
        }] => Some(text),
        _ => None,
    }
}

#[test]
fn test_frame_that_is_not_json_gets_a_notice() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let responses = engine.handle_frame(1, "not json").await;
        assert!(
            notice_of(&responses).is_some_and(|text| text.starts_with("parse failed:")),
            "{responses:?}"
        );
    });
}

#[test]
fn test_frame_of_unknown_type_gets_a_notice() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let responses = engine.handle_frame(1, r#"["AUTH","x"]"#).await;
        assert!(
            notice_of(&responses).is_some_and(|text| text.starts_with("parse failed:")),
            "{responses:?}"
        );
    });
}

/// A `REQ` the relay refuses names its subscription, so the client knows which
/// one failed, and stores nothing.
#[test]
fn test_refused_req_frame_gets_closed() {
    futures::executor::block_on(async {
        let storage = MockStorage::new();
        let data = storage.data.clone();
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
        let pk = hex_key("wallet");
        let frames = [
            (
                format!(r##"["REQ","t",{{"kinds":[23194],"#p":["{pk}"],"#t":["x"]}}]"##),
                "unsupported: filter field #t",
            ),
            (
                r#"["REQ","bad",{"kinds":"x"}]"#.to_string(),
                "invalid: parse failed: ",
            ),
        ];
        for (frame, reason) in frames {
            let responses = engine.handle_frame(1, &frame).await;
            match responses.as_slice() {
                [EngineResponse {
                    recipient_id: 1,
                    message: RelayMessage::Closed(_, got),
                }] => assert!(got.starts_with(reason), "{frame}: {got}"),
                other => panic!("{frame}: expected CLOSED, got {other:?}"),
            }
        }
        assert!(data.lock().unwrap().is_empty());
    });
}

/// An `EVENT` that does not parse but whose id can be read is answered with
/// `OK false` for that id, so the client learns which event failed.
#[test]
fn test_malformed_event_with_a_readable_id_gets_ok_false() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let responses = engine
            .handle_frame(1, r#"["EVENT",{"id":"abc","kind":"not a number"}]"#)
            .await;
        match responses.as_slice() {
            [EngineResponse {
                recipient_id: 1,
                message: RelayMessage::Ok(id, false, reason),
            }] => {
                assert_eq!(id, "abc");
                assert!(reason.starts_with("invalid: parse failed:"), "{reason}");
            }
            other => panic!("expected OK false, got {other:?}"),
        }
    });
}

/// The sender's `OK` comes before every response the event causes.
#[test]
fn test_ok_comes_before_the_delivered_event() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let event = signed_event(
            &wallet_sk(),
            23194,
            vec![Tag::P(hex_key("wallet"), vec![])],
            "x",
        );
        let req = serde_json::json!(["REQ", "s", {"kinds": [23194], "authors": [event.pubkey]}])
            .to_string();
        let subscribed = engine.handle_frame(2, &req).await;
        assert!(
            matches!(
                subscribed.last(),
                Some(EngineResponse {
                    message: RelayMessage::Eose(_),
                    ..
                })
            ),
            "{subscribed:?}"
        );

        let frame = serde_json::json!(["EVENT", event]).to_string();
        let responses = engine.handle_frame(1, &frame).await;

        let sends: Vec<(u32, &RelayMessage)> = responses
            .iter()
            .map(|r| (r.recipient_id, &r.message))
            .collect();
        assert!(
            matches!(
                sends.as_slice(),
                [
                    (1, RelayMessage::Ok(_, true, _)),
                    (2, RelayMessage::Event(..))
                ]
            ),
            "{sends:?}"
        );
    });
}

/// Contents of the events `responses` deliver to `id`, in order.
fn delivered(responses: &[EngineResponse], id: u32) -> Vec<&str> {
    responses
        .iter()
        .filter(|r| r.recipient_id == id)
        .filter_map(|r| match &r.message {
            RelayMessage::Event(_, event) => Some(event.content.as_str()),
            _ => None,
        })
        .collect()
}

/// An unsigned info event whose content names it.
fn info_at(pubkey: &str, content: &str, created_at: u64) -> Event {
    Event {
        id: hex_key(content),
        pubkey: pubkey.into(),
        created_at,
        kind: 13194,
        tags: vec![],
        content: content.into(),
        sig: "sig".into(),
    }
}

#[test]
fn test_replay_applies_each_filter_limit_on_its_own() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let (a, b) = (hex_key("wallet a"), hex_key("wallet b"));
        engine.registry.info.cache(info_at(&a, "a", 2_000)).await;
        engine.registry.info.cache(info_at(&b, "b", 1_000)).await;
        let info = |author: &String, limit| Filter {
            kinds: Some(vec![13194]),
            authors: Some(vec![author.clone()]),
            limit,
            ..Default::default()
        };
        let responses_only = Filter {
            kinds: Some(vec![23195]),
            authors: Some(vec![a.clone()]),
            limit: Some(0),
            ..Default::default()
        };

        let filters = vec![info(&a, None), responses_only.clone()];
        let responses = engine.process_req(1, "s".into(), filters).await;
        assert_eq!(delivered(&responses, 1), ["a"]);

        let filters = vec![info(&a, Some(0)), info(&b, Some(1))];
        let responses = engine.process_req(1, "s".into(), filters).await;
        assert_eq!(delivered(&responses, 1), ["b"]);

        // An event two filters pick is sent once.
        let filters = vec![info(&a, Some(1)), info(&a, None)];
        let responses = engine.process_req(1, "s".into(), filters).await;
        assert_eq!(delivered(&responses, 1), ["a"]);
    });
}

#[test]
fn test_replay_limit_keeps_the_newest_events() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        let wallets = [("old", 1_000), ("newest", 3_000), ("middle", 2_000)];
        for (name, created_at) in wallets {
            let info = info_at(&hex_key(name), name, created_at);
            engine.registry.info.cache(info).await;
        }
        let mut filter = Filter {
            kinds: Some(vec![13194]),
            authors: Some(wallets.iter().map(|(name, _)| hex_key(name)).collect()),
            limit: Some(2),
            ..Default::default()
        };

        let responses = engine
            .process_req(1, "s".into(), vec![filter.clone()])
            .await;
        assert_eq!(delivered(&responses, 1), ["newest", "middle"]);

        filter.limit = None;
        let responses = engine.process_req(1, "s".into(), vec![filter]).await;
        assert_eq!(delivered(&responses, 1), ["newest", "middle", "old"]);
    });
}

#[test]
fn test_kind_5_deletion_by_address_removes_only_what_it_names() {
    futures::executor::block_on(async {
        let wallet = hex_key("wallet");
        let other = hex_key("other");
        let tag = |name: &str, value: String| Tag::Other(name.into(), vec![value.into()]);
        let cases = [
            (vec![tag("a", format!("30023:{wallet}:post"))], true),
            (vec![tag("a", format!("13194:{other}:"))], true),
            (vec![tag("a", format!("13194:{wallet}:"))], false),
            (vec![tag("a", format!("13194:{wallet}"))], false),
            // Any other tag names nothing, so the deletion still applies.
            (vec![tag("client", "app".into())], false),
            (
                vec![
                    tag("a", format!("30023:{wallet}:post")),
                    tag("k", "30023".into()),
                ],
                true,
            ),
            // An `e` tag for another event does not hide the `a` tag.
            (
                vec![
                    Tag::E(hex_key("old info"), vec![]),
                    tag("a", format!("13194:{wallet}:")),
                ],
                false,
            ),
            (
                vec![
                    Tag::E(hex_key("old info"), vec![]),
                    tag("a", format!("30023:{wallet}:post")),
                ],
                true,
            ),
        ];
        for (tags, kept) in cases {
            let mut engine = new_test_engine();
            engine
                .registry
                .info
                .cache(info_at(&wallet, "info", 1_000))
                .await;
            let label = format!("{tags:?}");
            let deletion = Event {
                kind: 5,
                tags,
                ..info_at(&wallet, "deletion", 2_000)
            };
            route_verified(&mut engine, 1, deletion).await;
            assert_eq!(has_info(&mut engine, &wallet).await, kept, "{label}");
        }
    });
}

/// A wallet told `OK true` has no reason to send its info event again, and an
/// app could not find it until it did.
#[test]
fn test_info_event_that_was_not_saved_is_answered_with_an_error() {
    futures::executor::block_on(async {
        let storage = crate::common::storage_doubles::PartialFailure {
            inner: MockStorage::new(),
            fail_conn_put: std::rc::Rc::new(None.into()),
        };
        let fail_put = std::rc::Rc::clone(&storage.fail_conn_put);
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let req = serde_json::json!(["REQ", "live", {"kinds": [13194], "authors": [pk]}]);
        engine.handle_frame(2, &req.to_string()).await;
        let info = signed_event(&wallet_sk(), 13194, vec![], "pay_invoice");
        let frame = serde_json::json!(["EVENT", info]).to_string();

        // `Some(false)` fails every put but the one holding `conn:`.
        fail_put.set(Some(false));
        let responses = engine.handle_frame(1, &frame).await;
        let error = (false, "error: could not save info event".to_string());
        assert_eq!(ok_response(&responses), error);
        assert_eq!(responses.len(), 1, "a refused event must not be routed");

        fail_put.set(None);
        let responses = engine.handle_frame(1, &frame).await;
        assert_eq!(ok_response(&responses), (true, String::new()));
        assert_eq!(delivered(&responses, 2), ["pay_invoice"]);
        assert!(engine.registry.info.get(pk).await.is_some());
    });
}

/// With the cached event unreadable nothing tells whether this one is older,
/// so it is refused too, not stored or routed.
#[test]
fn test_info_event_is_refused_while_the_cached_one_cannot_be_read() {
    futures::executor::block_on(async {
        let storage = crate::common::storage_doubles::ReadFailure {
            inner: MockStorage::new(),
            fail_reads: std::rc::Rc::new(true.into()),
            prefix: "info:",
        };
        let fail_reads = std::rc::Rc::clone(&storage.fail_reads);
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
        let info = signed_event(&wallet_sk(), 13194, vec![], "pay_invoice");
        let frame = serde_json::json!(["EVENT", info]).to_string();

        let responses = engine.handle_frame(1, &frame).await;
        let error = (false, "error: could not save info event".to_string());
        assert_eq!(ok_response(&responses), error);
        assert_eq!(responses.len(), 1);

        fail_reads.set(false);
        let responses = engine.handle_frame(1, &frame).await;
        assert_eq!(ok_response(&responses), (true, String::new()));
    });
}

/// A sender told `OK true` would not send the deletion again, and the relay
/// would go on serving the event.
#[test]
fn test_deletion_that_storage_refuses_is_answered_with_an_error() {
    futures::executor::block_on(async {
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let info = signed_event(&wallet_sk(), 13194, vec![], "pay_invoice");
        for tag in [
            Tag::E(info.id.clone(), vec![]),
            Tag::Other("a".into(), vec![format!("13194:{pk}:").into()]),
        ] {
            let storage = MockStorage::new();
            let fail_delete = std::rc::Rc::clone(&storage.fail_delete_batch);
            let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
            engine.registry.info.cache(info.clone()).await;
            let req = serde_json::json!(["REQ", "live", {"kinds": [5], "authors": [pk]}]);
            engine.handle_frame(2, &req.to_string()).await;
            let deletion = signed_event(&wallet_sk(), 5, vec![tag], "");
            let frame = serde_json::json!(["EVENT", deletion]).to_string();

            fail_delete.set(true);
            let responses = engine.handle_frame(1, &frame).await;
            let error = (false, "error: could not delete info event".to_string());
            assert_eq!(ok_response(&responses), error);
            assert_eq!(responses.len(), 1, "a refused event must not be routed");
            assert!(has_info(&mut engine, pk).await);

            fail_delete.set(false);
            let responses = engine.handle_frame(1, &frame).await;
            assert_eq!(ok_response(&responses), (true, String::new()));
            assert_eq!(responses.len(), 2, "the deletion reaches its subscriber");
            assert!(!has_info(&mut engine, pk).await);
        }
    });
}

/// After a wake the deletion has to read the event first; a failed read must
/// not count as "nothing to delete".
#[test]
fn test_deletion_is_refused_while_the_info_event_cannot_be_read() {
    futures::executor::block_on(async {
        let pk = crate::common::test_helpers::TEST_WALLET_PK;
        let info = signed_event(&wallet_sk(), 13194, vec![], "pay_invoice");
        let by_id = Tag::E(info.id.clone(), vec![]);
        let by_address = Tag::Other("a".into(), vec![format!("13194:{pk}:").into()]);
        for tag in [by_id, by_address] {
            let storage = MockStorage::new();
            let data = storage.data.clone();
            let mut asleep = NostrEngine::new_with_storage(storage, test_limits(), test_now);
            asleep.registry.info.cache(info.clone()).await;
            let fail_reads = std::rc::Rc::new(std::cell::Cell::new(true));
            let storage = crate::common::storage_doubles::ReadFailure {
                inner: MockStorage {
                    data,
                    ..MockStorage::new()
                },
                fail_reads: std::rc::Rc::clone(&fail_reads),
                prefix: "info:",
            };
            let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
            let deletion = signed_event(&wallet_sk(), 5, vec![tag], "");
            let frame = serde_json::json!(["EVENT", deletion]).to_string();

            let responses = engine.handle_frame(1, &frame).await;
            let error = (false, "error: could not delete info event".to_string());
            assert_eq!(ok_response(&responses), error);

            fail_reads.set(false);
            let responses = engine.handle_frame(1, &frame).await;
            assert_eq!(ok_response(&responses), (true, String::new()));
            assert!(engine.registry.info.get(pk).await.is_none());
        }
    });
}

/// Every delivery of an event shares one copy of it: a copy per subscription
/// let one large event exhaust the Durable Object's memory.
#[test]
fn test_deliveries_share_one_event() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        for conn in [1, 2] {
            let filter = crate::common::test_helpers::authors_filter("wallet");
            engine
                .registry
                .subscribe(conn, "s".into(), vec![filter])
                .await
                .unwrap();
        }
        let event = crate::common::test_helpers::test_event("e", "wallet", 23194, vec![], 1000);

        let responses = engine.route_verified_event(event).await.unwrap();

        let events: Vec<&Rc<Event>> = responses
            .iter()
            .filter_map(|r| match &r.message {
                RelayMessage::Event(_, event) => Some(event),
                _ => None,
            })
            .collect();
        assert_eq!(events.len(), 2);
        assert!(Rc::ptr_eq(events[0], events[1]));
    });
}

// ── requests whose response cannot arrive ──

const UNANSWERABLE: &str =
    "error: request not sent to the wallet, no subscription would receive its response";

fn hex(label: &str) -> String {
    crate::common::test_helpers::hex_key(label)
}

/// A signed request to the wallet `wallet`.
fn nwc_request(content: &str) -> Event {
    let tags = vec![Tag::P(hex("wallet"), vec![])];
    signed_event(&wallet_sk(), 23194, tags, content)
}

async fn send<S: Storage>(
    engine: &mut NostrEngine<S>,
    conn_id: u32,
    event: &Event,
) -> (bool, String) {
    let frame = serde_json::json!(["EVENT", event]).to_string();
    ok_response(&engine.handle_frame(conn_id, &frame).await)
}

/// Sends a `REQ` and says whether it was accepted.
async fn req<S: Storage>(
    engine: &mut NostrEngine<S>,
    conn_id: u32,
    filter: serde_json::Value,
) -> bool {
    let frame = serde_json::json!(["REQ", "s", filter]).to_string();
    let responses = engine.handle_frame(conn_id, &frame).await;
    !matches!(responses[0].message, RelayMessage::Closed(..))
}

fn accepted() -> (bool, String) {
    (true, String::new())
}

fn refused() -> (bool, String) {
    (false, UNANSWERABLE.to_string())
}

/// Whichever check refuses the `REQ`, the wallet must not get the request.
#[test]
fn test_request_is_refused_when_the_req_for_its_response_was() {
    futures::executor::block_on(async {
        let too_broad = serde_json::json!({"kinds": [1]});
        let unsupported =
            serde_json::json!({"kinds": [23195], "authors": [hex("wallet")], "#t": ["x"]});
        for filter in [too_broad, unsupported] {
            let mut engine = new_test_engine();
            let wallet = serde_json::json!({"kinds": [23194], "#p": [hex("wallet")]});
            assert!(req(&mut engine, 9, wallet).await);
            assert_eq!(
                send(&mut engine, 1, &nwc_request("before")).await,
                accepted()
            );

            assert!(!req(&mut engine, 1, filter).await);
            let request = nwc_request("after");
            let frame = serde_json::json!(["EVENT", request]).to_string();
            let responses = engine.handle_frame(1, &frame).await;
            assert_eq!(ok_response(&responses), refused());
            assert_eq!(responses.len(), 1, "the wallet gets nothing");

            assert_eq!(
                send(&mut engine, 2, &request).await,
                accepted(),
                "another client"
            );
        }
    });
}

/// The case that costs money today: storage is down or over its quota.
#[test]
fn test_request_is_refused_when_its_req_could_not_be_saved() {
    futures::executor::block_on(async {
        let storage = MockStorage::with_fail();
        let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
        let request = nwc_request("pay");
        let responses = serde_json::json!({"kinds": [23195], "#e": [request.id]});
        assert!(!req(&mut engine, 1, responses).await);
        assert_eq!(send(&mut engine, 1, &request).await, refused());
    });
}

/// An unrelated refused `REQ` must not stop an app that can hear the wallet.
#[test]
fn test_request_passes_when_another_subscription_covers_its_response() {
    futures::executor::block_on(async {
        let request = nwc_request("pay");
        let app = request.pubkey.clone();
        let wallet = hex("wallet");
        for (filter, covers) in [
            (
                serde_json::json!({"kinds": [23195], "authors": [wallet]}),
                true,
            ),
            (serde_json::json!({"kinds": [23195], "#p": [app]}), true),
            (
                serde_json::json!({"kinds": [23195], "#e": [request.id]}),
                true,
            ),
            (
                serde_json::json!({"kinds": [23195], "#p": [app], "since": test_now()}),
                true,
            ),
            (
                serde_json::json!({"kinds": [23195], "#e": [hex("other")]}),
                false,
            ),
            (
                serde_json::json!({"kinds": [23196], "authors": [wallet], "#p": [app]}),
                false,
            ),
        ] {
            let mut engine = new_test_engine();
            assert!(!req(&mut engine, 1, serde_json::json!({"kinds": [1]})).await);
            assert!(req(&mut engine, 1, filter.clone()).await);
            let expected = if covers { accepted() } else { refused() };
            assert_eq!(send(&mut engine, 1, &request).await, expected, "{filter}");
        }
    });
}

/// What a wallet sends is an answer already: it always passes.
#[test]
fn test_responses_pass_after_a_refused_req() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        assert!(!req(&mut engine, 1, serde_json::json!({"kinds": [1]})).await);
        let tags = vec![Tag::P(hex("app"), vec![]), Tag::E(hex("request"), vec![])];
        let response = signed_event(&wallet_sk(), 23195, tags, "paid");
        assert_eq!(send(&mut engine, 1, &response).await, accepted());
    });
}

/// After a wake the subscription that covers the response is only in storage.
#[test]
fn test_stored_subscription_covers_the_response_unless_unreadable() {
    futures::executor::block_on(async {
        for (readable, expected) in [(true, accepted()), (false, refused())] {
            let storage = MockStorage::new();
            let data = storage.data.clone();
            let mut asleep = NostrEngine::new_with_storage(storage, test_limits(), test_now);
            let responses = serde_json::json!({"kinds": [23195], "authors": [hex("wallet")]});
            assert!(req(&mut asleep, 1, responses).await);

            let storage = crate::common::storage_doubles::ReadFailure {
                inner: MockStorage {
                    data,
                    ..MockStorage::new()
                },
                fail_reads: Rc::new(std::cell::Cell::new(!readable)),
                prefix: "conn:",
            };
            let mut engine = NostrEngine::new_with_storage(storage, test_limits(), test_now);
            assert!(!req(&mut engine, 1, serde_json::json!({"kinds": [1]})).await);
            assert_eq!(send(&mut engine, 1, &nwc_request("pay")).await, expected);
        }
    });
}

#[test]
fn test_terminated_connection_is_forgotten_as_refused() {
    futures::executor::block_on(async {
        let mut engine = new_test_engine();
        assert!(!req(&mut engine, 1, serde_json::json!({"kinds": [1]})).await);
        assert_eq!(engine.refused_req.len(), 1);
        engine.on_terminate(1).await;
        assert!(engine.refused_req.is_empty());
    });
}

// ── daily quota budget ──

/// An engine whose client may write `rows` storage rows today.
fn engine_with_budget(rows: u64) -> (NostrEngine<MockStorage>, StoredData) {
    let limits = Limits {
        daily_units_per_ip: rows * crate::nostr::quota_budget::ROW_WRITTEN_UNITS,
        ..test_limits()
    };
    let storage = MockStorage::new();
    let data = storage.data.clone();
    let engine = NostrEngine::new_with_storage(storage, limits, test_now);
    engine.quota_budget().bill_to(Some("client"), None);
    (engine, data)
}

fn nwc_responses_of(wallet: &str) -> Filter {
    Filter {
        kinds: Some(vec![23195]),
        ..crate::common::test_helpers::authors_filter(wallet)
    }
}

/// Subscribes `sub_id` to the events of `author`; returns the relay's answer.
async fn req_author(
    engine: &mut NostrEngine<MockStorage>,
    sub_id: &str,
    author: &str,
) -> RelayMessage {
    let author = crate::common::test_helpers::hex_key(author);
    let filters = vec![nwc_responses_of(&author)];
    let mut responses = engine.handle_req(1, sub_id.into(), filters).await;
    responses.pop().expect("an answer").message
}

fn eose(sub_id: &str) -> RelayMessage {
    RelayMessage::Eose(sub_id.into())
}

const SPENT: &str =
    "rate-limited: daily quota share of this address is spent, it resets at 00:00 UTC";

/// A `REQ` pays for `conn:` and each key it adds, written now and removed
/// later, plus the row that saves the usage.
#[test]
fn test_req_is_charged_for_the_rows_it_adds() {
    futures::executor::block_on(async {
        let (mut engine, _) = engine_with_budget(16);
        assert_eq!(req_author(&mut engine, "a", "a").await, eose("a")); // 5 rows
        assert_eq!(req_author(&mut engine, "a", "a").await, eose("a")); // 3: no new key
        assert_eq!(req_author(&mut engine, "b", "b").await, eose("b")); // 5

        let refused = RelayMessage::Closed("c".into(), SPENT.into());
        assert_eq!(req_author(&mut engine, "c", "c").await, refused);
        assert_eq!(req_author(&mut engine, "b", "b").await, eose("b")); // 3, now spent
        let refused = RelayMessage::Closed("b".into(), SPENT.into());
        assert_eq!(req_author(&mut engine, "b", "b").await, refused);
    });
}

/// A client over its budget still routes requests and can always clean up.
#[test]
fn test_spent_budget_keeps_routing_and_removal() {
    futures::executor::block_on(async {
        let (mut engine, data) = engine_with_budget(8);
        let info = signed_event(&wallet_sk(), 13194, vec![], "pay_invoice");
        let wallet = info.pubkey.clone();
        engine.route_verified_event(info).await.unwrap(); // 3 rows
        let filters = vec![nwc_responses_of(&wallet)];
        engine.handle_req(1, "app".into(), filters).await; // 5 rows, now spent

        let response = signed_event(&wallet_sk(), 23195, vec![Tag::P("app".into(), vec![])], "x");
        let routed = engine.route_verified_event(response).await.unwrap();
        assert_eq!(routed.len(), 1, "an NWC event writes nothing, so it passes");

        let deletion = signed_event(&wallet_sk(), 5, vec![], "");
        engine.route_verified_event(deletion).await.unwrap();
        assert!(!has_info(&mut engine, &wallet).await);

        engine.process_close(1, "app".into()).await;
        let left: Vec<String> = data.lock().unwrap().keys().cloned().collect();
        assert_eq!(left, ["write_budget"], "nothing else is left behind");
    });
}

/// A new info event is charged twice, one already cached not at all.
#[test]
fn test_info_event_is_charged_and_refused_over_budget() {
    futures::executor::block_on(async {
        let (mut engine, _) = engine_with_budget(3);
        let first = signed_event(&wallet_sk(), 13194, vec![], "pay_invoice");
        let other_key = crate::common::signing::key(7);
        let second = signed_event(&other_key, 13194, vec![], "pay_invoice");
        engine.route_verified_event(first.clone()).await.unwrap();

        let refused = engine.route_verified_event(second.clone()).await;
        assert_eq!(refused.unwrap_err().to_string(), SPENT);
        assert!(!has_info(&mut engine, &second.pubkey).await);

        engine.route_verified_event(first).await.unwrap();
    });
}

/// A `REQ` refused by the budget is a refused `REQ`: the wallet is not asked
/// to pay for a request whose response could not arrive.
#[test]
fn test_requests_are_refused_after_a_req_over_budget() {
    futures::executor::block_on(async {
        let (mut engine, _) = engine_with_budget(1);
        let filter = serde_json::json!({"kinds": [23195], "authors": [hex("wallet")]});
        assert!(!req(&mut engine, 1, filter).await);
        let refusal = (false, UNANSWERABLE.to_string());
        assert_eq!(send(&mut engine, 1, &nwc_request("pay")).await, refusal);
    });
}

// ── rows read, charged per frame ──

/// An engine whose client may use `units` of the day.
fn engine_with_units(units: u64) -> (NostrEngine<MockStorage>, StoredData) {
    let limits = Limits {
        daily_units_per_ip: units,
        ..test_limits()
    };
    let storage = MockStorage::new();
    let data = storage.data.clone();
    let engine = NostrEngine::new_with_storage(storage, limits, test_now);
    engine.quota_budget().bill_to(Some("client"), None);
    (engine, data)
}

/// A deletion naming 5 pubkeys and 5 events: 12 routing keys plus the
/// author's `info:` key, none of which it writes.
fn deletion_frame(seed: u8) -> String {
    let tags = (0..5)
        .flat_map(|i| {
            [
                Tag::P(hex_key(&format!("p{seed}{i}")), vec![]),
                Tag::E(hex_key(&format!("e{seed}{i}")), vec![]),
            ]
        })
        .collect();
    let event = signed_event(&crate::common::signing::key(seed), 5, tags, "");
    serde_json::json!(["EVENT", event]).to_string()
}

fn unsaved(units: u64) -> crate::nostr::quota_budget::FrameEnd {
    crate::nostr::quota_budget::FrameEnd {
        unsaved: units,
        saved: false,
    }
}

#[test]
fn test_rows_a_frame_reads_are_charged_to_its_client() {
    futures::executor::block_on(async {
        let (mut engine, data) = engine_with_units(1_000_000);
        engine.handle_frame(1, &deletion_frame(1)).await;
        // 5 for the frame and 2 a row: 13 rows, and the usage read once a wake.
        assert_eq!(engine.end_frame().budget, unsaved(33));
        engine.handle_frame(1, &deletion_frame(2)).await;
        assert_eq!(engine.end_frame().budget, unsaved(31));
        assert!(
            data.lock().unwrap().is_empty(),
            "reads are not saved one by one"
        );

        engine.quota_budget().bill_to(None, None);
        engine.handle_frame(1, &deletion_frame(3)).await;
        assert_eq!(engine.end_frame().budget, unsaved(0), "unlimited");
    });
}

/// Reads between frames, such as the alarm's sweeps, are nobody's.
#[test]
fn test_sweep_reads_are_not_charged() {
    futures::executor::block_on(async {
        let (mut engine, _) = engine_with_units(1_000_000);
        engine.handle_frame(1, &deletion_frame(1)).await;
        engine.quota_budget().end_frame();
        engine.run_maintenance(&HashSet::new(), 1, 0).await;
        engine.handle_frame(1, &deletion_frame(2)).await;
        assert_eq!(engine.end_frame().budget, unsaved(31));
    });
}

/// Reads are charged once the frame is done, so a client passes its share by
/// at most one frame; from the next, everything but `CLOSE` is refused.
#[test]
fn test_spent_share_refuses_every_frame_but_close() {
    futures::executor::block_on(async {
        let (mut engine, _) = engine_with_units(50);
        engine.quota_budget().bill_to(None, None);
        let wallet = hex_key("wallet");
        engine
            .handle_req(1, "kept".into(), vec![nwc_responses_of(&wallet)])
            .await;
        engine.quota_budget().bill_to(Some("client"), None);

        engine.handle_frame(1, &deletion_frame(1)).await; // 33 units
        let second = engine.handle_frame(1, &deletion_frame(2)).await; // 64
        assert!(matches!(&second[0].message, RelayMessage::Ok(_, true, _)));
        assert!(!engine.end_frame().spent, "past the share only from now on");

        let event: Vec<serde_json::Value> = serde_json::from_str(&deletion_frame(3)).unwrap();
        let id = event[1]["id"].as_str().unwrap().to_string();
        let refused = engine.handle_frame(1, &deletion_frame(3)).await;
        assert_eq!(
            refused[0].message,
            RelayMessage::Ok(id, false, SPENT.into())
        );
        assert!(engine.end_frame().spent, "the socket is to be closed");
        let refused = engine
            .handle_frame(
                1,
                &serde_json::json!(["REQ", "new", {"kinds": [23195]}]).to_string(),
            )
            .await;
        assert_eq!(
            refused[0].message,
            RelayMessage::Closed("new".into(), SPENT.into())
        );
        assert!(engine.refused_req.contains(&1));
        let refused = engine.handle_frame(1, "not json").await;
        assert_eq!(refused[0].message, RelayMessage::Notice(SPENT.into()));

        assert!(engine.has_subscriptions(1).await);
        let closed = engine.handle_frame(1, r#"["CLOSE","kept"]"#).await;
        assert_eq!(closed, []);
        assert!(!engine.end_frame().spent);
        assert!(!engine.has_subscriptions(1).await, "CLOSE still runs");
    });
}

/// A usage that cannot be read refuses the frame but spends nothing: the
/// socket stays open for when storage answers again.
#[test]
fn test_unreadable_usage_refuses_without_closing() {
    futures::executor::block_on(async {
        let fail_reads = std::rc::Rc::new(std::cell::Cell::new(true));
        let storage = crate::common::storage_doubles::ReadFailure {
            inner: MockStorage::new(),
            fail_reads: std::rc::Rc::clone(&fail_reads),
            prefix: "write_budget",
        };
        let limits = Limits {
            daily_units_per_ip: 1_000,
            ..test_limits()
        };
        let mut engine = NostrEngine::new_with_storage(storage, limits, test_now);
        engine.quota_budget().bill_to(Some("client"), None);
        let refused = engine.handle_frame(1, "not json").await;
        assert!(
            matches!(&refused[0].message, RelayMessage::Notice(reason) if !reason.starts_with("rate-limited"))
        );
        assert!(!engine.end_frame().spent);
    });
}

/// The transport keeps the count in the attachment, so it is reported only
/// by the frames that change it and load the connection's state.
#[test]
fn test_frames_that_change_subscriptions_report_their_count() {
    futures::executor::block_on(async {
        let (mut engine, _) = engine_with_units(0);
        let req = |sub: &str, wallet: &str| {
            serde_json::json!(["REQ", sub, nwc_responses_of(&hex_key(wallet))]).to_string()
        };
        engine.handle_frame(1, &req("a", "w1")).await;
        assert_eq!(engine.end_frame().subscriptions, Some(1));
        engine.handle_frame(1, &req("b", "w2")).await;
        assert_eq!(engine.end_frame().subscriptions, Some(2));
        engine.handle_frame(1, &deletion_frame(1)).await;
        assert_eq!(engine.end_frame().subscriptions, None);
        engine.handle_frame(1, r#"["CLOSE","a"]"#).await;
        assert_eq!(engine.end_frame().subscriptions, Some(1));
        assert_eq!(engine.end_frame().subscriptions, None, "taken once");
    });
}
