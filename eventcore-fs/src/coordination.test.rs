use super::*;

#[tokio::test]
async fn checkpoint_retries_clean_up_only_their_own_temporary_files() {
    let root = tempfile::tempdir().expect("root");
    let store = FileCheckpointStore::open(root.path()).expect("open");
    fs::create_dir(store.path("report")).expect("block replacement");
    for _ in 0..2 {
        assert!(
            store
                .save("report", StreamPosition::new(Uuid::now_v7()))
                .await
                .is_err()
        );
    }
    assert_eq!(fs::read_dir(store.dir).expect("list").count(), 1);
}

#[tokio::test]
async fn checkpoint_save_reports_directory_flush_failure_after_atomic_replacement() {
    let root = tempfile::tempdir().expect("root");
    let store = FileCheckpointStore::open(root.path()).expect("open");
    let buffered = FileCheckpointStore::open_with_config(
        FsConfig::new(root.path()).with_fsync(FsyncPolicy::None),
    )
    .expect("buffered");
    let position = StreamPosition::new(Uuid::now_v7());
    crate::tests::fail_next_flush(&store.dir);
    buffered
        .save("other", position)
        .await
        .expect("no directory flush");
    assert!(matches!(
        store.save("report", position).await,
        Err(FsCheckpointError::Io(_))
    ));
    assert_eq!(store.load("report").await.expect("load"), Some(position));
}

#[tokio::test]
async fn checkpoint_replacement_uses_its_own_temporary_file() {
    let root = tempfile::tempdir().expect("root");
    let store = FileCheckpointStore::open(root.path()).expect("open");
    let competing = store.path("report").with_extension("json.tmp");
    fs::write(&competing, "another writer").expect("temporary");
    let position = StreamPosition::new(Uuid::now_v7());
    store.save("report", position).await.expect("save");
    assert_eq!(
        fs::read_to_string(competing).expect("untouched"),
        "another writer"
    );
    assert_eq!(store.load("report").await.expect("load"), Some(position));
}

#[test]
fn sanitize_is_injective_and_filesystem_safe() {
    let one = sanitize("accounts::balance");
    let two = sanitize("accounts::balances");
    assert_ne!(one, two);
    assert!(one.chars().all(|c| c.is_ascii_hexdigit()));
}
