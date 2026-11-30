//! Signed events for tests that go through `Event::verify`.

use super::test_helpers::{test_now, TEST_WALLET_SK};
use crate::nostr::{Event, Tag};
use k256::schnorr::{signature::hazmat::PrehashSigner, SigningKey};

/// The key behind `TEST_WALLET_PK`.
pub fn wallet_sk() -> SigningKey {
    let bytes = hex::decode(TEST_WALLET_SK).unwrap();
    let arr: [u8; 32] = bytes.try_into().unwrap();
    SigningKey::from_slice(&arr).unwrap()
}

/// A key other than the wallet's, distinct per `seed`.
pub fn key(seed: u8) -> SigningKey {
    SigningKey::from_slice(&[seed; 32]).unwrap()
}

/// An event signed by `sk` at the test clock's time, with the id and
/// signature a client would send.
pub fn signed_event(sk: &SigningKey, kind: u64, tags: Vec<Tag>, content: &str) -> Event {
    signed_event_at(sk, kind, tags, content, test_now())
}

/// Like [`signed_event`], dated `created_at`.
pub fn signed_event_at(
    sk: &SigningKey,
    kind: u64,
    tags: Vec<Tag>,
    content: &str,
    created_at: u64,
) -> Event {
    let pubkey = hex::encode(sk.verifying_key().to_bytes());
    let (id, id_bytes) = Event::compute_id(&pubkey, created_at, kind, &tags, content).unwrap();
    let sig = hex::encode(sk.sign_prehash(&id_bytes).unwrap().to_bytes());
    Event {
        id,
        pubkey,
        created_at,
        kind,
        tags,
        content: content.into(),
        sig,
    }
}
