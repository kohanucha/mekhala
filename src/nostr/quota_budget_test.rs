use super::*;
use crate::common::storage_doubles::{CountingStorage, ReadFailure};
use crate::common::test_helpers::{set_test_time, test_limits, test_now, MockStorage};
use crate::nostr::Limits;
use futures::executor::block_on;

/// 2023-11-14, one second before midnight UTC.
const LAST_SECOND: u64 = 1_700_006_399;

/// Limits of `per_ip` and `per_asn` rows written.
fn limits(per_ip: u64, per_asn: u64) -> Limits {
    Limits {
        daily_units_per_ip: per_ip * ROW_WRITTEN_UNITS,
        daily_units_per_asn: per_asn * ROW_WRITTEN_UNITS,
        ..test_limits()
    }
}

fn budget_of<S: Storage>(storage: S, per_ip: u64, per_asn: u64) -> QuotaBudget<S> {
    QuotaBudget::new(Rc::new(storage), limits(per_ip, per_asn), test_now)
}

/// A budget woken over the same stored data.
fn woken(from: &QuotaBudget<MockStorage>) -> QuotaBudget<MockStorage> {
    QuotaBudget::new(Rc::clone(&from.storage), from.limits, test_now)
}

fn spent(name: &str) -> Result<(), RelayError> {
    Err(RelayError::RateLimited(format!(
        "daily quota share of this {name} is spent, it resets at 00:00 UTC"
    )))
}

// Each charge also pays one row for saving the usage: `charge_writes(n)` spends n + 1.

#[test]
fn test_address_may_spend_its_limit_and_no_more() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 10, 100);
        budget.bill_to(Some("a"), Some(1));

        assert_eq!(budget.charge_writes(5).await, Ok(()));
        assert_eq!(budget.charge_writes(4).await, spent("address"));
        assert_eq!(
            budget.charge_writes(3).await,
            Ok(()),
            "a refusal counts nothing"
        );
        assert_eq!(budget.charge_writes(0).await, spent("address"));

        budget.bill_to(Some("b"), Some(1));
        assert_eq!(budget.charge_writes(9).await, Ok(()), "another address");
    });
}

#[test]
fn test_addresses_of_one_network_share_its_limit() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 10, 15);
        budget.bill_to(Some("a"), Some(1));
        assert_eq!(budget.charge_writes(9).await, Ok(()));
        budget.bill_to(Some("b"), Some(1));
        assert_eq!(budget.charge_writes(5).await, spent("network"));
        assert_eq!(
            budget.charge_writes(4).await,
            Ok(()),
            "the refusal cost `b` nothing"
        );

        budget.bill_to(Some("c"), Some(2));
        assert_eq!(budget.charge_writes(9).await, Ok(()), "another network");
    });
}

#[test]
fn test_zero_disables_each_limit() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 0, 5);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge_writes(50).await, Ok(()));
        budget.bill_to(Some("a"), Some(1));
        assert_eq!(budget.charge_writes(5).await, spent("network"));

        let budget = budget_of(MockStorage::new(), 5, 0);
        budget.bill_to(None, Some(1));
        assert_eq!(budget.charge_writes(50).await, Ok(()));
        budget.bill_to(Some("a"), Some(1));
        assert_eq!(budget.charge_writes(5).await, spent("address"));
    });
}

#[test]
fn test_budget_starts_again_at_midnight_utc() {
    block_on(async {
        set_test_time(LAST_SECOND - 86_399);
        let budget = budget_of(MockStorage::new(), 10, 0);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge_writes(9).await, Ok(()));
        set_test_time(LAST_SECOND);
        assert_eq!(budget.charge_writes(0).await, spent("address"));

        set_test_time(LAST_SECOND + 1);
        assert_eq!(budget.charge_writes(9).await, Ok(()));
        assert_eq!(budget.charge_writes(0).await, spent("address"));

        set_test_time(LAST_SECOND + 86_401);
        let budget = woken(&budget);
        budget.bill_to(Some("a"), None);
        assert_eq!(
            budget.charge_writes(9).await,
            Ok(()),
            "stored usage is of yesterday"
        );
    });
}

/// Hibernation drops memory: a count that only lived there would let a client
/// start over by pausing.
#[test]
fn test_every_charge_is_saved_before_a_wake() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 10, 0);
        budget.bill_to(Some("a"), None);
        budget.charge_writes(7).await.unwrap();

        let budget = woken(&budget);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge_writes(2).await, spent("address"));
        assert_eq!(budget.charge_writes(1).await, Ok(()));
    });
}

#[test]
fn test_a_charge_writes_one_row_and_a_refusal_none() {
    block_on(async {
        let budget = budget_of(CountingStorage::new(), 3, 0);
        budget.bill_to(Some("a"), None);
        budget.charge_writes(1).await.unwrap();
        budget.bill_to(Some("b"), None);
        budget.charge_writes(1).await.unwrap();
        assert_eq!(*budget.storage.put_sizes.borrow(), [1, 1]);

        assert_eq!(budget.charge_writes(5).await, spent("address"));
        assert_eq!(*budget.storage.put_sizes.borrow(), [1, 1]);
    });
}

#[test]
fn test_failed_save_refuses_and_is_saved_with_the_next() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 10, 0);
        budget.bill_to(Some("a"), None);
        budget.storage.fail_put_batch.set(true);
        let unsaved = RelayError::Generic("could not save the quota budget".into());
        assert_eq!(budget.charge_writes(7).await, Err(unsaved));

        budget.storage.fail_put_batch.set(false);
        assert_eq!(
            budget.charge_writes(2).await,
            spent("address"),
            "still counted"
        );
        assert_eq!(budget.charge_writes(1).await, Ok(()));
        let budget = woken(&budget);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge_writes(0).await, spent("address"));
    });
}

/// Counting from zero after a failed read would save over the real usage.
#[test]
fn test_unreadable_usage_refuses_and_is_read_again() {
    block_on(async {
        let asleep = budget_of(MockStorage::new(), 10, 0);
        asleep.bill_to(Some("a"), None);
        asleep.charge_writes(7).await.unwrap();

        let fail_reads = Rc::new(std::cell::Cell::new(true));
        let storage = ReadFailure {
            inner: MockStorage {
                data: asleep.storage.data.clone(),
                ..MockStorage::new()
            },
            fail_reads: Rc::clone(&fail_reads),
            prefix: "",
        };
        let budget = budget_of(storage, 10, 0);
        budget.bill_to(Some("a"), None);
        let unreadable = RelayError::Generic("could not read the quota budget".into());
        assert_eq!(budget.charge_writes(0).await, Err(unreadable));

        fail_reads.set(false);
        assert_eq!(budget.charge_writes(2).await, spent("address"));
        assert_eq!(budget.charge_writes(1).await, Ok(()));
    });
}

/// A row costs 100 units: a limit between two rows' worth stops at the lower.
#[test]
fn test_rows_are_charged_in_units() {
    block_on(async {
        let budget = QuotaBudget::new(
            Rc::new(MockStorage::new()),
            Limits {
                daily_units_per_ip: 1_099,
                ..test_limits()
            },
            test_now,
        );
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge_writes(9).await, Ok(()), "1,000 units");
        assert_eq!(budget.charge_writes(0).await, spent("address"));
    });
}

/// Usage saved in rows before the unit change is not read as units.
#[test]
fn test_usage_saved_in_rows_counts_as_empty() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 10, 0);
        let day = test_now() / 86_400;
        let old = serde_json::json!({"day": day, "rows": {"ip:a": 10}});
        budget
            .storage
            .data
            .lock()
            .unwrap()
            .insert(USAGE_KEY.into(), old);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge_writes(9).await, Ok(()));
        assert_eq!(budget.charge_writes(0).await, spent("address"));
    });
}

#[test]
fn test_daily_share_reads_a_percentage_into_units() {
    let share = |text: &str| text.parse::<DailyShare>().map(|share| share.0);
    assert_eq!(share("10"), Ok(1_000_000));
    assert_eq!(share("0"), Ok(0));
    assert_eq!(share("0.01"), Ok(1_000));
    assert_eq!(share("2.5"), Ok(250_000));
    assert_eq!(share("0.00001"), Ok(1));
    assert_eq!(share("100.00000"), Ok(10_000_000));
    for refused in [
        "",
        ".5",
        "5.",
        "0.000001",
        "+5",
        "-1",
        "1,5",
        "1.2.3",
        " 5",
        "ten",
        "184467440737096", // overflows once in units
    ] {
        assert_eq!(share(refused), Err(()), "{refused:?}");
    }
}
