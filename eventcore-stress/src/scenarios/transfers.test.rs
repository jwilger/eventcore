use std::sync::Arc;

use eventcore_memory::InMemoryEventStore;
use eventcore_types::{EventStore, EventStoreError, StreamVersion, StreamWrites};

use super::{check_transfers, run_inner};
use crate::config::BackendChoice;
use crate::domain::{TransferEvent, new_stream_id, test_amount};
use crate::scenarios::test_support::{OverlappingRetries, two_workers};

#[tokio::test]
async fn counts_each_retry_once_across_overlapping_success_and_failure() {
    let store = Arc::new(OverlappingRetries::new(2));
    let report = run_inner(&two_workers(), store, 2).await;

    assert_eq!(report.metrics.successes, 1);
    assert_eq!(report.metrics.errors, 1);
    assert_eq!(report.metrics.retries, 2);
    assert_eq!(report.correctness_passed, Some(true));
}

#[tokio::test]
async fn rejects_a_missing_pair_even_though_the_balance_is_zero() {
    let store = InMemoryEventStore::new();
    let accounts = [new_stream_id(), new_stream_id()];
    assert!(!check_transfers(&store, &accounts, 1, &BackendChoice::Memory).await);
}

#[tokio::test]
async fn checks_debit_count_credit_count_and_balance_independently() -> Result<(), EventStoreError>
{
    for (debits, credits) in [
        (vec![1, 1], vec![2]),
        (vec![2], vec![1, 1]),
        (vec![1], vec![2]),
    ] {
        let store = InMemoryEventStore::new();
        let accounts = [new_stream_id(), new_stream_id()];
        let mut writes = StreamWrites::new()
            .register_stream(accounts[0].clone(), StreamVersion::new(0))?
            .register_stream(accounts[1].clone(), StreamVersion::new(0))?;
        for &cents in &debits {
            writes = writes.append(TransferEvent::Debited {
                account_id: accounts[0].clone(),
                amount: test_amount(cents),
            })?;
        }
        for &cents in &credits {
            writes = writes.append(TransferEvent::Credited {
                account_id: accounts[1].clone(),
                amount: test_amount(cents),
            })?;
        }
        store.append_events(writes).await?;

        assert!(
            !check_transfers(&store, &accounts, 1, &BackendChoice::Memory).await,
            "accepted debits {debits:?} and credits {credits:?} for one transfer"
        );
    }
    Ok(())
}
