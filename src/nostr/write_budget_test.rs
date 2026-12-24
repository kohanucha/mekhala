use super::*;
use crate::common::storage_doubles::{CountingStorage, ReadFailure};
use crate::common::test_helpers::{set_test_time, test_limits, test_now, MockStorage};
use crate::nostr::Limits;
use futures::executor::block_on;

/// 2023-11-14, one second before midnight UTC.
const LAST_SECOND: u64 = 1_700_006_399;

fn limits(per_ip: u64, per_asn: u64) -> Limits {
    Limits {
        max_daily_rows_per_ip: per_ip,
        max_daily_rows_per_asn: per_asn,
        ..test_limits()
    }
}

fn budget_of<S: Storage>(storage: S, per_ip: u64, per_asn: u64) -> WriteBudget<S> {
    WriteBudget::new(Rc::new(storage), limits(per_ip, per_asn), test_now)
}

/// A budget woken over the same stored data.
fn woken(from: &WriteBudget<MockStorage>) -> WriteBudget<MockStorage> {
    WriteBudget::new(Rc::clone(&from.storage), from.limits, test_now)
}

fn spent(name: &str) -> Result<(), RelayError> {
    Err(RelayError::RateLimited(format!(
        "daily write budget of this {name} is spent, it resets at 00:00 UTC"
    )))
}

// Each charge also pays one row for saving the usage: `charge(n)` spends n + 1.

#[test]
fn test_address_may_spend_its_limit_and_no_more() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 10, 100);
        budget.bill_to(Some("a"), Some(1));

        assert_eq!(budget.charge(5).await, Ok(()));
        assert_eq!(budget.charge(4).await, spent("address"));
        assert_eq!(budget.charge(3).await, Ok(()), "a refusal counts nothing");
        assert_eq!(budget.charge(0).await, spent("address"));

        budget.bill_to(Some("b"), Some(1));
        assert_eq!(budget.charge(9).await, Ok(()), "another address");
    });
}

#[test]
fn test_addresses_of_one_network_share_its_limit() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 10, 15);
        budget.bill_to(Some("a"), Some(1));
        assert_eq!(budget.charge(9).await, Ok(()));
        budget.bill_to(Some("b"), Some(1));
        assert_eq!(budget.charge(5).await, spent("network"));
        assert_eq!(
            budget.charge(4).await,
            Ok(()),
            "the refusal cost `b` nothing"
        );

        budget.bill_to(Some("c"), Some(2));
        assert_eq!(budget.charge(9).await, Ok(()), "another network");
    });
}

#[test]
fn test_zero_disables_each_limit() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 0, 5);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge(50).await, Ok(()));
        budget.bill_to(Some("a"), Some(1));
        assert_eq!(budget.charge(5).await, spent("network"));

        let budget = budget_of(MockStorage::new(), 5, 0);
        budget.bill_to(None, Some(1));
        assert_eq!(budget.charge(50).await, Ok(()));
        budget.bill_to(Some("a"), Some(1));
        assert_eq!(budget.charge(5).await, spent("address"));
    });
}

#[test]
fn test_budget_starts_again_at_midnight_utc() {
    block_on(async {
        set_test_time(LAST_SECOND - 86_399);
        let budget = budget_of(MockStorage::new(), 10, 0);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge(9).await, Ok(()));
        set_test_time(LAST_SECOND);
        assert_eq!(budget.charge(0).await, spent("address"));

        set_test_time(LAST_SECOND + 1);
        assert_eq!(budget.charge(9).await, Ok(()));
        assert_eq!(budget.charge(0).await, spent("address"));

        set_test_time(LAST_SECOND + 86_401);
        let budget = woken(&budget);
        budget.bill_to(Some("a"), None);
        assert_eq!(
            budget.charge(9).await,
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
        budget.charge(7).await.unwrap();

        let budget = woken(&budget);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge(2).await, spent("address"));
        assert_eq!(budget.charge(1).await, Ok(()));
    });
}

#[test]
fn test_a_charge_writes_one_row_and_a_refusal_none() {
    block_on(async {
        let budget = budget_of(CountingStorage::new(), 3, 0);
        budget.bill_to(Some("a"), None);
        budget.charge(1).await.unwrap();
        budget.bill_to(Some("b"), None);
        budget.charge(1).await.unwrap();
        assert_eq!(*budget.storage.put_sizes.borrow(), [1, 1]);

        assert_eq!(budget.charge(5).await, spent("address"));
        assert_eq!(*budget.storage.put_sizes.borrow(), [1, 1]);
    });
}

#[test]
fn test_failed_save_refuses_and_is_saved_with_the_next() {
    block_on(async {
        let budget = budget_of(MockStorage::new(), 10, 0);
        budget.bill_to(Some("a"), None);
        budget.storage.fail_put_batch.set(true);
        let unsaved = RelayError::Generic("could not save the write budget".into());
        assert_eq!(budget.charge(7).await, Err(unsaved));

        budget.storage.fail_put_batch.set(false);
        assert_eq!(budget.charge(2).await, spent("address"), "still counted");
        assert_eq!(budget.charge(1).await, Ok(()));
        let budget = woken(&budget);
        budget.bill_to(Some("a"), None);
        assert_eq!(budget.charge(0).await, spent("address"));
    });
}

/// Counting from zero after a failed read would save over the real usage.
#[test]
fn test_unreadable_usage_refuses_and_is_read_again() {
    block_on(async {
        let asleep = budget_of(MockStorage::new(), 10, 0);
        asleep.bill_to(Some("a"), None);
        asleep.charge(7).await.unwrap();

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
        let unreadable = RelayError::Generic("could not read the write budget".into());
        assert_eq!(budget.charge(0).await, Err(unreadable));

        fail_reads.set(false);
        assert_eq!(budget.charge(2).await, spent("address"));
        assert_eq!(budget.charge(1).await, Ok(()));
    });
}
