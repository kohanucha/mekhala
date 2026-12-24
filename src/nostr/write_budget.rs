//! How many storage rows one client may write per day. See
//! `docs/design/write-budget.md`.
use super::wallet_registry::Storage;
use super::{Limits, RelayError};
use crate::{log_error, log_warn};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Where the day's usage is stored: one key for every client, so saving it
/// writes one row.
const USAGE_KEY: &str = "write_budget";

/// Cloudflare resets the Free plan's quota at 00:00 UTC, so a day here is a
/// UTC day too.
const SECONDS_PER_DAY: u64 = 86_400;

/// Rows charged per account (`ip:<tag>`, `asn:<number>`) on one UTC day.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Usage {
    day: u64,
    rows: HashMap<String, u64>,
}

/// One thing a client is charged as, and its daily limit.
struct Account {
    key: String,
    limit: u64,
    /// What the client is told this account is.
    name: &'static str,
}

#[derive(Default)]
struct State {
    /// `None` until read from storage after a wake.
    usage: Option<Usage>,
    /// Accounts of the client whose frame is being handled.
    accounts: Vec<Account>,
    /// Accounts already logged as over budget: one warning each, however many
    /// frames are refused.
    warned: HashSet<String>,
}

/// The daily write budget of every address and network.
///
/// Usage is saved with every charge, in one row that the charge pays for: kept
/// only in memory, it would be lost each time the relay hibernates, and a
/// client could start over by pausing.
pub struct WriteBudget<S: Storage> {
    storage: Rc<S>,
    limits: Limits,
    clock: fn() -> u64,
    state: RefCell<State>,
}

impl<S: Storage> WriteBudget<S> {
    pub fn new(storage: Rc<S>, limits: Limits, clock: fn() -> u64) -> Self {
        Self {
            storage,
            limits,
            clock,
            state: RefCell::default(),
        }
    }

    /// Names the client that later charges belong to. A client with neither an
    /// address nor a network is not limited.
    pub fn bill_to(&self, ip_tag: Option<&str>, asn: Option<u32>) {
        let address = ip_tag.map(|tag| Account {
            key: format!("ip:{tag}"),
            limit: self.limits.max_daily_rows_per_ip,
            name: "address",
        });
        let network = asn.map(|asn| Account {
            key: format!("asn:{asn}"),
            limit: self.limits.max_daily_rows_per_asn,
            name: "network",
        });
        self.state.borrow_mut().accounts = address
            .into_iter()
            .chain(network)
            .filter(|account| account.limit > 0)
            .collect();
    }

    /// Charges `rows`, plus the row that saves the usage, to the client named
    /// by [`Self::bill_to`], before they are written. A charge over the limit
    /// counts nothing.
    ///
    /// # Errors
    ///
    /// [`RelayError::RateLimited`] when an account would pass its limit, and
    /// [`RelayError::Generic`] when the stored usage cannot be read or saved.
    pub async fn charge(&self, rows: u64) -> Result<(), RelayError> {
        if self.state.borrow().accounts.is_empty() {
            return Ok(());
        }
        self.load().await?;
        self.count(rows.saturating_add(1))?;
        self.save().await
    }

    /// Counts `rows` in memory.
    fn count(&self, rows: u64) -> Result<(), RelayError> {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let usage = state.usage.get_or_insert_default();
        let day = (self.clock)() / SECONDS_PER_DAY;
        if usage.day != day {
            *usage = Usage {
                day,
                rows: HashMap::new(),
            };
            state.warned.clear();
        }

        let used = |account: &Account| usage.rows.get(&account.key).copied().unwrap_or(0);
        let spent = state
            .accounts
            .iter()
            .find(|account| used(account).saturating_add(rows) > account.limit);
        if let Some(Account { key, limit, name }) = spent {
            if state.warned.insert(key.clone()) {
                log_warn!("daily write budget spent: {} (max {} rows)", key, limit);
            }
            return Err(RelayError::RateLimited(format!(
                "daily write budget of this {name} is spent, it resets at 00:00 UTC"
            )));
        }

        for Account { key, .. } in &state.accounts {
            let used = usage.rows.entry(key.clone()).or_default();
            *used = used.saturating_add(rows);
        }
        Ok(())
    }

    /// Reads the stored usage once per wake.
    async fn load(&self) -> Result<(), RelayError> {
        if self.state.borrow().usage.is_some() {
            return Ok(());
        }
        // Counting from zero instead would save over the real usage.
        let stored = self.storage.get(USAGE_KEY).await.map_err(|e| {
            log_error!("write budget read failed: {}", e);
            RelayError::Generic("could not read the write budget".to_string())
        })?;
        let usage = stored.and_then(|value| serde_json::from_value(value).ok());
        self.state.borrow_mut().usage = Some(usage.unwrap_or_default());
        Ok(())
    }

    /// Saves the usage. A failure refuses the charge but keeps it counted in
    /// memory, so the next save includes it.
    async fn save(&self) -> Result<(), RelayError> {
        let usage = serde_json::json!(self.state.borrow().usage);
        let entries = HashMap::from([(USAGE_KEY.to_string(), usage)]);
        self.storage.put_batch(entries).await.map_err(|e| {
            log_error!("write budget save failed: {}", e);
            RelayError::Generic("could not save the write budget".to_string())
        })
    }
}

#[cfg(test)]
#[path = "write_budget_test.rs"]
mod write_budget_test;
