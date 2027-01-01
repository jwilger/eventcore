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
fn position_encoding_is_monotonic_in_sequence() {
    // Position UUIDs must sort by sequence so the cursor advances forward.
    let mut previous = position_from_seq(0);
    for seq in 1..1000u64 {
        let current = position_from_seq(seq);
        assert!(
            current > previous,
            "seq {seq} must produce a strictly larger position"
        );
        previous = current;
    }
}

#[test]
fn sequence_one_is_above_the_nil_position() {
    // The exclusive `after` cursor starts below any real event; seq 1 must
    // be strictly greater than the nil UUID so the first event is reachable.
    assert!(position_from_seq(1) > Uuid::nil());
}
