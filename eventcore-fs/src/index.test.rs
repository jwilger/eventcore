use super::*;
use std::collections::BTreeMap;

fn header(id: Uuid, parents: Vec<Uuid>) -> TransactionHeader {
    TransactionHeader {
        format_version: crate::format::FORMAT_VERSION,
        content_hash: None,
        resolves: None,
        transaction_id: id,
        replica_id: Uuid::now_v7(),
        parent_transaction_ids: parents,
        created_at: "2026-06-12T00:00:00Z".to_string(),
        stream_bases: BTreeMap::new(),
    }
}

#[test]
fn an_intervening_replica_does_not_break_the_local_chain() {
    // The second local transaction sees the first only through a remote write.
    let [a, b, c, missing] = [1, 2, 3, 4].map(Uuid::from_u128);
    let first = header(a, vec![]);
    let mut last = header(c, vec![missing, b]);
    last.replica_id = first.replica_id;
    let headers = HashMap::from([(a, first), (b, header(b, vec![a])), (c, last)]);
    let index = MergeIndex::build(&headers, vec![a, b, c]).expect("build");
    assert!(index.replica_conflicts.is_empty());
    assert_eq!(index.dangling.len(), 1);
}

#[test]
fn linearize_handles_a_long_chain_on_a_small_stack() {
    // Given 200,000 transactions, with the smallest id at the tip
    let chain = (1..=200_000).rev().map(Uuid::from_u128).collect::<Vec<_>>();
    let mut headers = HashMap::new();
    for (i, &id) in chain.iter().enumerate() {
        let _ = headers.insert(id, header(id, chain[i.saturating_sub(1)..i].to_vec()));
    }

    // When building the canonical order with less stack than a Tokio worker
    let ordered = std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || linearize(&headers))
        .expect("start linearizer")
        .join()
        .expect("linearize without stack overflow");

    // Then each transaction follows its parent exactly once
    assert_eq!(ordered, Some(chain));
}

#[test]
fn linearize_orders_chain_by_parent_depth() {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let c = Uuid::now_v7();
    let mut headers: HashMap<Uuid, TransactionHeader> = HashMap::new();
    // Insert out of order to prove ordering comes from parent links, not insertion.
    let _ = headers.insert(c, header(c, vec![b]));
    let _ = headers.insert(a, header(a, vec![]));
    let _ = headers.insert(b, header(b, vec![a]));

    assert_eq!(linearize(&headers), Some(vec![a, b, c]));
    assert_eq!(compute_tips(&headers), vec![c]);
}

#[test]
fn transaction_depth_takes_max_of_known_parents_and_ignores_dangling() {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let c = Uuid::now_v7();
    let d = Uuid::now_v7();
    let e = Uuid::now_v7();
    let missing = Uuid::now_v7();
    let mut headers: HashMap<Uuid, TransactionHeader> = HashMap::new();
    let _ = headers.insert(a, header(a, vec![]));
    let _ = headers.insert(b, header(b, vec![a]));
    let _ = headers.insert(c, header(c, vec![b]));
    // d has a shallow parent (a, depth 0) and a deep parent (c, depth 2),
    // plus a dangling parent that must be ignored: depth = max(1, 3) = 3.
    let _ = headers.insert(d, header(d, vec![a, c, missing]));
    // e's only parent is dangling, so it is treated as a root: depth 0.
    let _ = headers.insert(e, header(e, vec![missing]));

    // The second root sorts after all descendants by time, but belongs
    // before them by depth. The merge must wait for both known parents.
    headers.get_mut(&e).expect("second root").created_at = "2027-01-01T00:00:00Z".into();
    assert_eq!(linearize(&headers), Some(vec![a, e, b, c, d]));
}

#[test]
fn linearize_breaks_equal_depth_ties_by_time_then_replica_then_id() {
    let mut headers = HashMap::new();
    let ids = [1, 2, 3, 4].map(Uuid::from_u128);
    for (id, replica, instant) in [
        (ids[0], 1, "01"),
        (ids[1], 2, "00"),
        (ids[2], 2, "00"),
        (ids[3], 1, "00"),
    ] {
        let mut root = header(id, vec![]);
        root.replica_id = Uuid::from_u128(replica);
        root.created_at = format!("2026-06-12T00:00:{instant}Z");
        let _ = headers.insert(id, root);
    }
    assert_eq!(
        linearize(&headers),
        Some(vec![ids[3], ids[1], ids[2], ids[0]])
    );
}
