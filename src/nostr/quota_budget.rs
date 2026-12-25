//! The share of the Free plan's daily quota one client may use. See
//! `docs/design/quota-budget.md` and `docs/design/write-budget.md`.
use super::wallet_registry::Storage;
use super::{Limits, RelayError};
use crate::{log_error, log_warn};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::str::FromStr;

/// Where the day's usage is stored: one key for every client, so saving it
/// writes one row. Named before the budget counted more than writes.
const USAGE_KEY: &str = "write_budget";

/// Units in one percent of a day: a day is 10,000,000 units.
const UNITS_PER_PERCENT: u64 = 100_000;

/// A row written, deletes included: 100,000 a day.
pub const ROW_WRITTEN_UNITS: u64 = 100;

/// Decimal places a share may have: 0.00001% is one unit.
const SHARE_DECIMALS: usize = 5;

/// A share of the day, read from a percentage such as `10` or `0.01`, in
/// units. Parsed as fixed point, so every unit is exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DailyShare(pub u64);

impl FromStr for DailyShare {
    type Err = ();

    fn from_str(percent: &str) -> Result<Self, ()> {
        let (whole, fraction) = match percent.split_once('.') {
            Some((_, "")) => return Err(()),
            Some(parts) => parts,
            None => (percent, ""),
        };
        // `u64::from_str` alone would take a leading `+`.
        let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        if whole.is_empty() || !digits(whole) || !digits(fraction) {
            return Err(());
        }
        if fraction.len() > SHARE_DECIMALS {
            return Err(());
        }
        let whole: u64 = whole.parse().map_err(|_| ())?;
        let fraction: u64 = format!("{fraction:0<SHARE_DECIMALS$}")
            .parse()
            .map_err(|_| ())?;
        whole
            .checked_mul(UNITS_PER_PERCENT)
            .and_then(|units| units.checked_add(fraction))
            .map(DailyShare)
            .ok_or(())
    }
}

/// Cloudflare resets the Free plan's quota at 00:00 UTC, so a day here is a
/// UTC day too.
const SECONDS_PER_DAY: u64 = 86_400;

/// Units charged per account (`ip:<tag>`, `asn:<number>`) on one UTC day.
/// A record saved in rows, before units, does not parse and counts as empty.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Usage {
    day: u64,
    units: HashMap<String, u64>,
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

/// The daily quota share of every address and network.
///
/// Usage is saved with every charge, in one row that the charge pays for: kept
/// only in memory, it would be lost each time the relay hibernates, and a
/// client could start over by pausing.
pub struct QuotaBudget<S: Storage> {
    storage: Rc<S>,
    limits: Limits,
    clock: fn() -> u64,
    state: RefCell<State>,
}

impl<S: Storage> QuotaBudget<S> {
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
            limit: self.limits.daily_units_per_ip,
            name: "address",
        });
        let network = asn.map(|asn| Account {
            key: format!("asn:{asn}"),
            limit: self.limits.daily_units_per_asn,
            name: "network",
        });
        self.state.borrow_mut().accounts = address
            .into_iter()
            .chain(network)
            .filter(|account| account.limit > 0)
            .collect();
    }

    /// Charges `rows` written, plus the row that saves the usage, to the
    /// client named by [`Self::bill_to`], before they are written. A charge
    /// over the limit counts nothing.
    ///
    /// # Errors
    ///
    /// [`RelayError::RateLimited`] when an account would pass its limit, and
    /// [`RelayError::Generic`] when the stored usage cannot be read or saved.
    pub async fn charge_writes(&self, rows: u64) -> Result<(), RelayError> {
        if self.state.borrow().accounts.is_empty() {
            return Ok(());
        }
        self.load().await?;
        self.count(rows.saturating_add(1).saturating_mul(ROW_WRITTEN_UNITS))?;
        self.save().await
    }

    /// Counts `units` in memory.
    fn count(&self, units: u64) -> Result<(), RelayError> {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let usage = state.usage.get_or_insert_default();
        let day = (self.clock)() / SECONDS_PER_DAY;
        if usage.day != day {
            *usage = Usage {
                day,
                units: HashMap::new(),
            };
            state.warned.clear();
        }

        let used = |account: &Account| usage.units.get(&account.key).copied().unwrap_or(0);
        let spent = state
            .accounts
            .iter()
            .find(|account| used(account).saturating_add(units) > account.limit);
        if let Some(Account { key, limit, name }) = spent {
            if state.warned.insert(key.clone()) {
                log_warn!("daily quota share spent: {} (max {} units)", key, limit);
            }
            return Err(RelayError::RateLimited(format!(
                "daily quota share of this {name} is spent, it resets at 00:00 UTC"
            )));
        }

        for Account { key, .. } in &state.accounts {
            let used = usage.units.entry(key.clone()).or_default();
            *used = used.saturating_add(units);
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
            log_error!("quota budget read failed: {}", e);
            RelayError::Generic("could not read the quota budget".to_string())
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
            log_error!("quota budget save failed: {}", e);
            RelayError::Generic("could not save the quota budget".to_string())
        })
    }
}

#[cfg(test)]
#[path = "quota_budget_test.rs"]
mod quota_budget_test;
