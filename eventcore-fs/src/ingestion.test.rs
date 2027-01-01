use super::*;

#[test]
fn empty_log_needs_no_file_but_existing_positions_must_be_flushed_on_reopen() {
    let dir = tempfile::tempdir().expect("root");
    let roots = Roots::new(dir.path());
    roots.create_dirs(FsyncPolicy::None).expect("layout");
    let mut log = IngestionLog::load(&roots).expect("empty");
    log.persist(&roots, &[], FsyncPolicy::Full)
        .expect("no assignments");
    assert!(!roots.ingestion_log_path().exists());
    let id = Uuid::now_v7();
    let seq = log.allocate(id);
    log.persist(&roots, &[(id, seq)], FsyncPolicy::None)
        .expect("buffered");
    let loaded = IngestionLog::load(&roots).expect("read");
    assert_eq!(loaded.seq_of(&id), Some(seq));
    fs::remove_file(roots.ingestion_log_path()).expect("remove");
    fs::create_dir(roots.ingestion_log_path()).expect("block log");
    loaded
        .persist(&roots, &[], FsyncPolicy::None)
        .expect("no flush");
    assert!(loaded.persist(&roots, &[], FsyncPolicy::Full).is_err());
}

#[test]
fn full_policy_reports_an_ingestion_directory_flush_error() {
    let dir = tempfile::tempdir().expect("root");
    let roots = Roots::new(dir.path());
    roots.create_dirs(FsyncPolicy::Full).expect("layout");
    let mut log = IngestionLog::load(&roots).expect("empty");
    crate::tests::fail_next_flush(&roots.index);
    let id = Uuid::now_v7();
    let seq = log.allocate(id);
    let result = log.persist(&roots, &[(id, seq)], FsyncPolicy::Full);
    assert!(
        matches!(result, Err(FsEventStoreError::InitFailed { path, .. }) if path == roots.index)
    );
    assert_eq!(
        IngestionLog::load(&roots).expect("read").seq_of(&id),
        Some(seq)
    );
}

#[test]
fn complete_assignments_must_be_unique_contiguous_and_start_at_one() {
    let dir = tempfile::tempdir().expect("root");
    let roots = Roots::new(dir.path());
    roots.create_dirs(FsyncPolicy::None).expect("layout");
    let one = Uuid::now_v7();
    let two = Uuid::now_v7();
    for (id, seq) in [(two, 0), (two, 1), (one, 2), (two, 3), (two, u64::MAX)] {
        let contents = format!(
            "{{\"event_id\":\"{one}\",\"seq\":1}}\n{{\"event_id\":\"{id}\",\"seq\":{seq}}}\n"
        );
        fs::write(roots.ingestion_log_path(), &contents).expect("write");
        assert!(
            matches!(IngestionLog::load(&roots), Err(FsEventStoreError::Corrupted { path, detail }) if path == roots.ingestion_log_path() && detail.contains("2")),
            "{contents}"
        );
        assert_eq!(
            fs::read_to_string(roots.ingestion_log_path()).expect("read"),
            contents
        );
    }
}

#[test]
fn position_encoding_is_monotonic_in_sequence() {
    // Position UUIDs must sort by sequence so the cursor advances forward.
    let mut prefix = DeliveryPrefix::default();
    let mut previous = Uuid::nil();
    for seq in 1..1000u64 {
        let current = prefix.push(seq, Uuid::now_v7());
        assert!(
            current > previous,
            "seq {seq} must produce a strictly larger position"
        );
        previous = current;
    }
}

#[test]
fn position_binds_the_whole_prefix_and_reserves_the_legacy_encoding() {
    let mut a = DeliveryPrefix::default();
    let mut b = DeliveryPrefix::default();
    let last = Uuid::from_u128(3);
    let first = a.push(1, Uuid::from_u128(1));
    // Persisted ADR-0055 positions for event IDs [1] and [1, 3].
    assert_eq!(first.to_string(), "00000000-0000-0001-fc3c-cd10bb7ec37b");
    let second = a.push(2, last);
    assert_eq!(second.to_string(), "00000000-0000-0002-8675-bbacabcffea5");
    let _ = b.push(1, Uuid::from_u128(2));
    assert_ne!(second, b.push(2, last));
}
