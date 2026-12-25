//! Counts the storage rows read, so they can be charged to the client whose
//! frame read them (see `docs/design/quota-budget.md`).
use super::wallet_registry::Storage;
use super::StorageError;
use async_trait::async_trait;
use serde_json::Value;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

/// A [`Storage`] that adds every row it reads to a shared count. Wrapping the
/// store, not its callers, means a new read path cannot go uncounted.
///
/// A key asked for counts whether or not it is found: Cloudflare does not say
/// whether a miss is billed, so the count errs on the high side. A listing
/// counts the rows it returns, and at least one.
pub struct ReadMeter<S: Storage> {
    inner: S,
    rows: Rc<Cell<u64>>,
}

impl<S: Storage> ReadMeter<S> {
    pub fn new(inner: S, rows: Rc<Cell<u64>>) -> Self {
        Self { inner, rows }
    }

    fn count(&self, rows: usize) {
        let rows = u64::try_from(rows).unwrap_or(u64::MAX);
        self.rows.set(self.rows.get().saturating_add(rows));
    }
}

#[async_trait(?Send)]
impl<S: Storage> Storage for ReadMeter<S> {
    async fn get(&self, key: &str) -> Result<Option<Value>, StorageError> {
        self.count(1);
        self.inner.get(key).await
    }
    async fn get_batch(&self, keys: Vec<String>) -> Result<HashMap<String, Value>, StorageError> {
        self.count(keys.len());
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
        let page = self.inner.list_page(prefix, start_after, limit).await;
        self.count(page.as_ref().map_or(1, |rows| rows.len().max(1)));
        page
    }
}

#[cfg(test)]
#[path = "read_meter_test.rs"]
mod read_meter_test;
