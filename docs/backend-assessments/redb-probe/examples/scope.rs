use redb::{Database, DatabaseError, TransactionError};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
struct Owner {
    db: Database,
    names: Mutex<HashSet<&'static str>>,
}
struct Guard(Arc<Owner>, &'static str);
impl Drop for Guard {
    fn drop(&mut self) {
        assert!(self.0.names.lock().unwrap().remove(self.1));
    }
}
impl Owner {
    fn acquire(self: &Arc<Self>, name: &'static str) -> Option<Guard> {
        self.names
            .lock()
            .unwrap()
            .insert(name)
            .then(|| Guard(self.clone(), name))
    }
}
fn main() {
    let p = format!("scope-{}.db", std::process::id());
    let owner = Arc::new(Owner {
        db: Database::create(&p).unwrap(),
        names: Mutex::default(),
    });
    let peer = owner.clone();
    let guard = owner.acquire("orders").unwrap();
    assert!(peer.acquire("orders").is_none());
    assert!(peer.acquire("other").is_some());
    drop(guard);
    let g = peer.acquire("orders").unwrap();
    drop(peer);
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            for offload in [false, true] {
                let w = owner.db.begin_write().unwrap();
                assert!(matches!(
                    owner.db.try_begin_write(),
                    Err(TransactionError::WouldBlock)
                ));
                let db = owner.clone();
                let (tx, rx) = std::sync::mpsc::channel();
                let release = thread::spawn(move || {
                    rx.recv().unwrap();
                    thread::sleep(Duration::from_millis(100));
                    w.abort().unwrap()
                });
                let wait = move || {
                    tx.send(()).unwrap();
                    db.db.begin_write().unwrap().abort().unwrap()
                };
                let t = Instant::now();
                let tick = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    t.elapsed()
                });
                tokio::task::yield_now().await;
                if offload {
                    tokio::task::spawn_blocking(wait).await.unwrap()
                } else {
                    wait()
                }
                println!("offload={offload} timer={:?}", tick.await.unwrap());
                release.join().unwrap();
            }
        });
    drop(owner);
    assert!(matches!(
        Database::open(&p),
        Err(DatabaseError::DatabaseAlreadyOpen)
    ));
    drop(g);
    Database::open(&p).unwrap().close().unwrap();
    println!("name exclusion, release, guard lifetime and writer contention passed");
}
