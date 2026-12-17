//! Storage doubles for tests that need more than `MockStorage`: counting the
//! calls, recording reads, or failing part of a save or a listing.

use super::test_helpers::{test_now, MockStorage};
use crate::nostr::wallet_registry::{Storage, WalletRegistry};
use crate::nostr::{Limits, StorageError};
use serde_json::Value;
use std::collections::HashMap;

/// `MockStorage` plus counters for the calls a test cares about: how often the
/// info cache was enumerated (and in how many pages), and how many storage operations the registry
/// issued at all. Every publish is attacker-controlled, so an enumeration per
/// publish would be an amplification vector; the in-memory hint exists to
/// avoid it. The operation counter is what proves a message that changes
/// nothing issues no storage call.
pub struct CountingStorage {
    pub inner: MockStorage,
    pub list_calls: std::rc::Rc<std::cell::Cell<usize>>,
    pub list_pages: std::rc::Rc<std::cell::Cell<usize>>,
    pub ops: std::rc::Rc<std::cell::Cell<usize>>,
    pub put_sizes: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
}

impl CountingStorage {
    pub fn new() -> Self {
        Self {
            inner: MockStorage::new(),
            list_calls: std::rc::Rc::new(std::cell::Cell::new(0)),
            list_pages: std::rc::Rc::new(std::cell::Cell::new(0)),
            put_sizes: std::rc::Rc::default(),
            ops: std::rc::Rc::new(std::cell::Cell::new(0)),
        }
    }

    pub fn info_list_calls(&self) -> usize {
        self.list_calls.get()
    }

    pub fn info_list_pages(&self) -> usize {
        self.list_pages.get()
    }

    pub fn reset_ops(&self) {
        self.ops.set(0);
    }

    pub fn count_op(&self) {
        self.ops.set(self.ops.get() + 1);
    }
}

#[async_trait::async_trait(?Send)]
impl Storage for CountingStorage {
    async fn get(&self, key: &str) -> Result<Option<Value>, StorageError> {
        self.count_op();
        self.inner.get(key).await
    }
    async fn get_batch(&self, keys: Vec<String>) -> Result<HashMap<String, Value>, StorageError> {
        self.count_op();
        self.inner.get_batch(keys).await
    }
    async fn put_batch(
        &self,
        entries: std::collections::HashMap<String, Value>,
    ) -> Result<(), StorageError> {
        self.count_op();
        self.put_sizes.borrow_mut().push(entries.len());
        self.inner.put_batch(entries).await
    }
    async fn delete_batch(&self, keys: Vec<String>) -> Result<(), StorageError> {
        self.count_op();
        self.inner.delete_batch(keys).await
    }
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Value)>, crate::nostr::StorageError> {
        self.count_op();
        if prefix == "info:" {
            if start_after.is_none() {
                self.list_calls.set(self.list_calls.get() + 1);
            }
            self.list_pages.set(self.list_pages.get() + 1);
        }
        self.inner.list_page(prefix, start_after, limit).await
    }
}

/// `MockStorage` whose puts fail by content once armed: either the put that
/// carries `conn:` or every put that does not. A save split over several puts
/// can then commit only in part, as a real store might.
pub struct PartialFailure {
    pub inner: MockStorage,
    /// `Some(true)`: fail the put holding `conn:`; `Some(false)`: fail the others.
    pub fail_conn_put: std::rc::Rc<std::cell::Cell<Option<bool>>>,
}

#[async_trait::async_trait(?Send)]
impl Storage for PartialFailure {
    async fn get(&self, key: &str) -> Result<Option<Value>, StorageError> {
        self.inner.get(key).await
    }
    async fn get_batch(&self, keys: Vec<String>) -> Result<HashMap<String, Value>, StorageError> {
        self.inner.get_batch(keys).await
    }
    async fn put_batch(&self, entries: HashMap<String, Value>) -> Result<(), StorageError> {
        let holds_conn = entries.keys().any(|k| k.starts_with("conn:"));
        if self.fail_conn_put.get() == Some(holds_conn) {
            return Err(StorageError::from("partial failure"));
        }
        self.inner.put_batch(entries).await
    }
    async fn delete_batch(&self, keys: Vec<String>) -> Result<(), StorageError> {
        self.inner.delete_batch(keys).await
    }
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Value)>, crate::nostr::StorageError> {
        self.inner.list_page(prefix, start_after, limit).await
    }
}

/// `MockStorage` whose listings fail once armed, from the `n`th call on
/// (counting from 1 after arming).
pub struct ListFailure {
    pub inner: MockStorage,
    pub fail_from_call: std::rc::Rc<std::cell::Cell<Option<usize>>>,
    pub calls: std::cell::Cell<usize>,
}

impl ListFailure {
    pub fn new() -> (Self, std::rc::Rc<std::cell::Cell<Option<usize>>>) {
        let fail = std::rc::Rc::new(std::cell::Cell::new(None));
        let storage = Self {
            inner: MockStorage::new(),
            fail_from_call: std::rc::Rc::clone(&fail),
            calls: std::cell::Cell::new(0),
        };
        (storage, fail)
    }
}

#[async_trait::async_trait(?Send)]
impl Storage for ListFailure {
    async fn get(&self, key: &str) -> Result<Option<Value>, StorageError> {
        self.inner.get(key).await
    }
    async fn get_batch(&self, keys: Vec<String>) -> Result<HashMap<String, Value>, StorageError> {
        self.inner.get_batch(keys).await
    }
    async fn put_batch(&self, entries: HashMap<String, Value>) -> Result<(), StorageError> {
        self.inner.put_batch(entries).await
    }
    async fn delete_batch(&self, keys: Vec<String>) -> Result<(), StorageError> {
        self.inner.delete_batch(keys).await
    }
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Value)>, StorageError> {
        match self.fail_from_call.get() {
            Some(n) => {
                self.calls.set(self.calls.get() + 1);
                if self.calls.get() >= n {
                    return Err(StorageError::from("list failed"));
                }
            }
            None => self.calls.set(0),
        }
        self.inner.list_page(prefix, start_after, limit).await
    }
}

/// `MockStorage` that records which `info:` keys were read.
pub struct InfoReads {
    pub inner: MockStorage,
    pub keys: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

#[async_trait::async_trait(?Send)]
impl Storage for InfoReads {
    async fn get(&self, key: &str) -> Result<Option<Value>, StorageError> {
        if key.starts_with("info:") {
            self.keys.borrow_mut().push(key.to_string());
        }
        self.inner.get(key).await
    }
    async fn get_batch(&self, keys: Vec<String>) -> Result<HashMap<String, Value>, StorageError> {
        self.inner.get_batch(keys).await
    }
    async fn put_batch(
        &self,
        entries: std::collections::HashMap<String, serde_json::Value>,
    ) -> Result<(), crate::nostr::error::StorageError> {
        self.inner.put_batch(entries).await
    }
    async fn delete_batch(&self, keys: Vec<String>) -> Result<(), StorageError> {
        self.inner.delete_batch(keys).await
    }
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, serde_json::Value)>, crate::nostr::StorageError> {
        self.inner.list_page(prefix, start_after, limit).await
    }
}

/// `MockStorage` whose reads of keys starting with `prefix` fail while
/// `fail_reads` is set (`""` fails every read): `get` of such a key, or a
/// `get_batch` that asks for one, returns `Err`. Writes still succeed, so a caller that took the failure for
/// a missing key would overwrite or prune.
pub struct ReadFailure {
    pub inner: MockStorage,
    pub fail_reads: std::rc::Rc<std::cell::Cell<bool>>,
    pub prefix: &'static str,
}

impl ReadFailure {
    fn fails(&self, key: &str) -> bool {
        self.fail_reads.get() && key.starts_with(self.prefix)
    }
}

#[async_trait::async_trait(?Send)]
impl Storage for ReadFailure {
    async fn get(&self, key: &str) -> Result<Option<Value>, StorageError> {
        if self.fails(key) {
            return Err(StorageError::from("read failed"));
        }
        self.inner.get(key).await
    }
    async fn get_batch(&self, keys: Vec<String>) -> Result<HashMap<String, Value>, StorageError> {
        if keys.iter().any(|k| self.fails(k)) {
            return Err(StorageError::from("read failed"));
        }
        self.inner.get_batch(keys).await
    }
    async fn put_batch(&self, entries: HashMap<String, Value>) -> Result<(), StorageError> {
        self.inner.put_batch(entries).await
    }
    async fn delete_batch(&self, keys: Vec<String>) -> Result<(), StorageError> {
        self.inner.delete_batch(keys).await
    }
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Value)>, StorageError> {
        self.inner.list_page(prefix, start_after, limit).await
    }
}

/// A registry woken over `from`'s data whose reads of `prefix` keys fail
/// until the returned switch is turned off.
pub fn woken_with_failing_reads(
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
