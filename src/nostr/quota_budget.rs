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

/// A row read: 5,000,000 a day.
pub const ROW_READ_UNITS: u64 = 2;

/// A frame: Cloudflare bills 20 WebSocket messages as one of the 100,000
/// requests a day.
pub const FRAME_UNITS: u64 = 5;

/// Unsaved units past which an account's usage is saved without waiting for
/// a write: a socket that vanishes without a close event loses at most this.
const SAVE_THRESHOLD_UNITS: u64 = 50_000;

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
    /// Units per account counted since the last save, the sockets' share of
    /// which their attachments hold.
    unsaved: HashMap<String, u64>,
    /// Units restored from attachments, added to the usage once it is read.
    restored: HashMap<String, u64>,
    /// What the current frame added since the last save.
    frame_unsaved: u64,
    /// Whether every attachment's unsaved units are now saved (or of a past day).
    saved: bool,
}

/// What a frame left for the transport to record on its socket.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FrameEnd {
    /// Units this frame added that are not saved yet.
    pub unsaved: u64,
    /// Whether the usage was saved (or a new day began): every socket's
    /// unsaved units are then counted and go back to 0.
    pub saved: bool,
}

/// The daily quota share of every address and network.
///
/// Writes are charged before they happen and saved with the charge, in one
/// row the charge pays for. Reads are known only once a frame is done, so
/// they are counted after it and kept, until the next save, in the
/// attachments of the sockets that caused them, which survive hibernation at
/// no storage cost. Kept only in memory, usage would be lost each time the
/// relay hibernates, and a client could start over by pausing.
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
        let accounts = self.accounts_of(ip_tag, asn);
        self.state.borrow_mut().accounts = accounts;
    }

    fn accounts_of(&self, ip_tag: Option<&str>, asn: Option<u32>) -> Vec<Account> {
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
        address
            .into_iter()
            .chain(network)
            .filter(|account| account.limit > 0)
            .collect()
    }

    /// Adds the unsaved units a socket's attachment carried across
    /// hibernation, before the stored usage is read.
    pub fn restore_unsaved(&self, ip_tag: Option<&str>, asn: Option<u32>, units: u64) {
        let accounts = self.accounts_of(ip_tag, asn);
        let mut state = self.state.borrow_mut();
        for Account { key, .. } in accounts {
            let restored = state.restored.entry(key).or_default();
            *restored = restored.saturating_add(units);
        }
    }

    /// Refuses the client's frame when an account already used its share.
    ///
    /// # Errors
    ///
    /// [`RelayError::RateLimited`] when an account is spent, and
    /// [`RelayError::Generic`] when the stored usage cannot be read.
    pub async fn check(&self) -> Result<(), RelayError> {
        if self.state.borrow().accounts.is_empty() {
            return Ok(());
        }
        self.load().await?;
        self.refuse_past(0)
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
        let units = rows.saturating_add(1).saturating_mul(ROW_WRITTEN_UNITS);
        self.refuse_past(units)?;
        self.add(units);
        self.save().await
    }

    /// Charges a frame that is done and the `rows` it read, so never refuses;
    /// an account then past its share is refused from its next frame. Saves
    /// when an account's unsaved units pass [`SAVE_THRESHOLD_UNITS`].
    pub async fn charge_frame(&self, rows: u64) {
        if self.state.borrow().accounts.is_empty() || self.load().await.is_err() {
            return;
        }
        self.add(
            rows.saturating_mul(ROW_READ_UNITS)
                .saturating_add(FRAME_UNITS),
        );
        let over = {
            let state = self.state.borrow();
            state.accounts.iter().any(|account| {
                state.unsaved.get(&account.key).copied().unwrap_or(0) > SAVE_THRESHOLD_UNITS
            })
        };
        if over {
            self.add(ROW_WRITTEN_UNITS);
            let _ = self.save().await;
        }
    }

    /// Saves the usage for a socket that closes with unsaved units, which no
    /// attachment would hold any more. Cleaning up is never refused.
    pub async fn save_for_close(&self) {
        if self.state.borrow().accounts.is_empty() || self.load().await.is_err() {
            return;
        }
        self.add(ROW_WRITTEN_UNITS);
        let _ = self.save().await;
    }

    /// What the frame left unsaved; starts the count for the next one.
    pub fn end_frame(&self) -> FrameEnd {
        let mut state = self.state.borrow_mut();
        FrameEnd {
            unsaved: std::mem::take(&mut state.frame_unsaved),
            saved: std::mem::take(&mut state.saved),
        }
    }

    /// Refuses when adding `units` would take an account past its limit
    /// (with 0: when it is already at it).
    fn refuse_past(&self, units: u64) -> Result<(), RelayError> {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        self.roll_day(state);
        let usage = state.usage.get_or_insert_default();
        let used = |account: &Account| usage.units.get(&account.key).copied().unwrap_or(0);
        let spent = state.accounts.iter().find(|account| {
            let after = used(account).saturating_add(units);
            after > account.limit || (units == 0 && after >= account.limit)
        });
        let Some(Account { key, limit, name }) = spent else {
            return Ok(());
        };
        if state.warned.insert(key.clone()) {
            log_warn!("daily quota share spent: {} (max {} units)", key, limit);
        }
        Err(RelayError::RateLimited(format!(
            "daily quota share of this {name} is spent, it resets at 00:00 UTC"
        )))
    }

    /// Counts `units` in memory, as used and as not yet saved.
    fn add(&self, units: u64) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        self.roll_day(state);
        let usage = state.usage.get_or_insert_default();
        for Account { key, .. } in &state.accounts {
            for count in [
                usage.units.entry(key.clone()).or_default(),
                state.unsaved.entry(key.clone()).or_default(),
            ] {
                *count = count.saturating_add(units);
            }
        }
        state.frame_unsaved = state.frame_unsaved.saturating_add(units);
    }

    /// Starts a new day at 00:00 UTC. Unsaved units of the past day are
    /// dropped, so the attachments holding them are reset too.
    fn roll_day(&self, state: &mut State) {
        let day = (self.clock)() / SECONDS_PER_DAY;
        let usage = state.usage.get_or_insert_default();
        if usage.day == day {
            return;
        }
        *usage = Usage {
            day,
            units: HashMap::new(),
        };
        state.warned.clear();
        state.unsaved.clear();
        state.frame_unsaved = 0;
        state.saved = true;
    }

    /// Reads the stored usage once per wake, and adds what the attachments
    /// carried.
    async fn load(&self) -> Result<(), RelayError> {
        if self.state.borrow().usage.is_some() {
            return Ok(());
        }
        // Counting from zero instead would save over the real usage.
        let stored = self.storage.get(USAGE_KEY).await.map_err(|e| {
            log_error!("quota budget read failed: {}", e);
            RelayError::Generic("could not read the quota budget".to_string())
        })?;
        let today = (self.clock)() / SECONDS_PER_DAY;
        let mut usage: Usage = stored
            .and_then(|value| serde_json::from_value(value).ok())
            .filter(|usage: &Usage| usage.day == today)
            .unwrap_or(Usage {
                day: today,
                units: HashMap::new(),
            });
        // Counted as today's: a relay asleep across midnight may still hold
        // some of yesterday's, which only errs on the high side.
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        for (key, units) in std::mem::take(&mut state.restored) {
            let used = usage.units.entry(key.clone()).or_default();
            *used = used.saturating_add(units);
            state.unsaved.insert(key, units);
        }
        state.usage = Some(usage);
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
        })?;
        let mut state = self.state.borrow_mut();
        state.unsaved.clear();
        state.frame_unsaved = 0;
        state.saved = true;
        Ok(())
    }
}

#[cfg(test)]
#[path = "quota_budget_test.rs"]
mod quota_budget_test;
