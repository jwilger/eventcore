use redb::*;
use rusqlite::{Connection, TransactionBehavior, params};
use std::{
    process::Command,
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant},
};
const H: TableDefinition<u64, u64> = TableDefinition::new("heads");
const M: TableDefinition<u64, u64> = TableDefinition::new("meta");
const S: TableDefinition<(u64, u64), u64> = TableDefinition::new("stream");
const G: TableDefinition<u64, (u64, u64, &[u8])> = TableDefinition::new("global");
const DATA: &[u8] = &[42; 256];
#[derive(Debug, PartialEq)]
struct VersionConflict {
    stream: u64,
    expected: u64,
    actual: u64,
}
fn stage(
    w: &WriteTransaction,
    expected: &[(u64, u64)],
    events: &[u64],
) -> std::result::Result<(), VersionConflict> {
    let mut h = w.open_table(H).unwrap();
    let mut m = w.open_table(M).unwrap();
    let mut s = w.open_table(S).unwrap();
    let mut g = w.open_table(G).unwrap();
    for &(stream, expected) in expected {
        let actual = h.get(stream).unwrap().map_or(0, |x| x.value());
        if actual != expected {
            return Err(VersionConflict {
                stream,
                expected,
                actual,
            });
        }
    }
    for &id in events {
        assert!(expected.iter().any(|x| x.0 == id));
        let v = h
            .get(id)
            .unwrap()
            .map_or(0, |x| x.value())
            .checked_add(1)
            .unwrap();
        let p = m
            .get(0)
            .unwrap()
            .map_or(0, |x| x.value())
            .checked_add(1)
            .unwrap();
        assert!(g.insert(p, (id, v, DATA)).unwrap().is_none());
        assert!(s.insert((id, v), p).unwrap().is_none());
        h.insert(id, v).unwrap();
        m.insert(0, p).unwrap();
    }
    Ok(())
}
fn append(d: &Database, e: &[(u64, u64)], a: &[u64]) -> std::result::Result<(), VersionConflict> {
    let w = d.begin_write().unwrap();
    stage(&w, e, a)?;
    if a.is_empty() {
        w.abort().unwrap()
    } else {
        w.commit().unwrap()
    }
    Ok(())
}
fn meta(d: &Database, k: u64) -> u64 {
    d.begin_read()
        .unwrap()
        .open_table(M)
        .unwrap()
        .get(k)
        .unwrap()
        .unwrap()
        .value()
}
fn page(d: &Database, id: u64, after: u64, end: u64, n: usize) -> Vec<u64> {
    let r = d.begin_read().unwrap();
    let s = r.open_table(S).unwrap();
    let g = r.open_table(G).unwrap();
    if after >= end {
        return Vec::new();
    }
    s.range((id, after + 1)..=(id, end))
        .unwrap()
        .take(n)
        .map(|row| {
            let (k, p) = row.unwrap();
            let x = g.get(p.value()).unwrap().unwrap();
            assert_eq!(x.value(), (id, k.value().1, DATA));
            p.value()
        })
        .collect()
}
fn log(d: &Database, after: u64) -> Vec<u64> {
    let r = d.begin_read().unwrap();
    let g = r.open_table(G).unwrap();
    let Some(first) = after.checked_add(1) else {
        return Vec::new();
    };
    g.range(first..)
        .unwrap()
        .map(|row| row.unwrap().1.value().0)
        .collect()
}
fn verify(d: &Database, ids: &[u64]) {
    assert_eq!(log(d, 0), ids);
    assert_eq!(meta(d, 0), ids.len() as u64);
    let r = d.begin_read().unwrap();
    let h = r.open_table(H).unwrap();
    let s = r.open_table(S).unwrap();
    let mut heads = std::collections::BTreeMap::new();
    for (i, &id) in ids.iter().enumerate() {
        let v = heads.entry(id).or_insert(0u64);
        *v += 1;
        assert_eq!(page(d, id, *v - 1, *v, 1), [i as u64 + 1]);
    }
    assert_eq!(s.len().unwrap(), ids.len() as u64);
    assert_eq!(h.len().unwrap(), heads.len() as u64);
    for (id, v) in heads {
        assert_eq!(h.get(id).unwrap().unwrap().value(), v)
    }
}
fn locked() {
    assert!(matches!(
        Database::open("test.db"),
        Err(DatabaseError::DatabaseAlreadyOpen)
    ));
    assert!(matches!(
        Database::builder().open_read_only("test.db"),
        Err(DatabaseError::DatabaseAlreadyOpen)
    ))
}
fn child(arg: &str) {
    assert!(
        Command::new(std::env::current_exe().unwrap())
            .arg(arg)
            .status()
            .unwrap()
            .success()
    )
}
fn checks() {
    let d = Arc::new(Database::create("test.db").unwrap());
    append(&d, &[(1, 0), (2, 0)], &[1, 2, 1]).unwrap();
    assert!(log(&d, u64::MAX).is_empty());
    assert!(page(&d, 1, u64::MAX, u64::MAX, 1).is_empty());
    locked();
    child("locked");
    for a in [&[1, 2][..], &[1], &[]] {
        assert_eq!(
            append(&d, &[(1, 2), (2, 0)], a),
            Err(VersionConflict {
                stream: 2,
                expected: 0,
                actual: 1
            })
        );
    }
    append(&d, &[(1, 2), (2, 1)], &[]).unwrap();
    let w = d.begin_write().unwrap();
    stage(&w, &[(1, 2), (2, 1)], &[2, 1]).unwrap();
    verify(&d, &[1, 2, 1]);
    w.abort().unwrap();
    verify(&d, &[1, 2, 1]);
    drop(d);
    child("crash");
    let d = Arc::new(Database::open("test.db").unwrap());
    verify(&d, &[1, 2, 1, 3]);
    let old = d.begin_read().unwrap();
    let end = old.open_table(H).unwrap().get(1).unwrap().unwrap().value();
    assert_eq!(page(&d, 1, 0, end, 1), [1]);
    append(&d, &[(1, 2)], &[1]).unwrap();
    assert_eq!(old.open_table(G).unwrap().len().unwrap(), 4);
    drop(old);
    assert_eq!(page(&d, 1, 1, end, 10), [3]);
    assert_eq!(page(&d, 1, 1, 3, 10), [3, 5]);
    let cp = meta(&d, 0);
    let w = d.begin_write().unwrap();
    w.open_table(M).unwrap().insert(1, cp).unwrap();
    w.commit().unwrap();
    let w = d.begin_write().unwrap();
    stage(&w, &[(4, 0)], &[4]).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let db = d.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let task = tokio::task::spawn_blocking(move || {
                assert!(matches!(
                    db.try_begin_write(),
                    Err(TransactionError::WouldBlock)
                ));
                tx.send(()).unwrap();
                append(&db, &[(5, 0)], &[5]).unwrap()
            });
            rx.await.unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!task.is_finished());
            let db = d.clone();
            tokio::task::spawn_blocking(move || {
                assert!(log(&db, cp).is_empty());
                w.commit().unwrap()
            })
            .await
            .unwrap();
            task.await.unwrap();
        });
    drop(d);
    let d = Arc::new(Database::open("test.db").unwrap());
    assert_eq!(meta(&d, 1), 5);
    assert_eq!(log(&d, 5), [4, 5]);
    let mut ids = vec![1, 2, 1, 3, 1, 4, 5];
    for v in 0..20 {
        let b = Arc::new(Barrier::new(8));
        let jobs: Vec<_> = (0..8)
            .map(|i| {
                let b = b.clone();
                let d = d.clone();
                thread::spawn(move || {
                    let id = 100 + v * 8 + i;
                    b.wait();
                    let r = if v % 2 == 0 {
                        append(&d, &[(6, v)], &[6])
                    } else {
                        append(&d, &[(id, 0), (6, v)], &[id, 6])
                    };
                    if let Err(conflict) = r {
                        assert_eq!(
                            conflict,
                            VersionConflict {
                                stream: 6,
                                expected: v,
                                actual: v + 1
                            }
                        );
                        None
                    } else {
                        Some(id)
                    }
                })
            })
            .collect();
        let wins: Vec<_> = jobs.into_iter().filter_map(|j| j.join().unwrap()).collect();
        assert_eq!(wins.len(), 1);
        if v % 2 == 1 {
            ids.push(wins[0])
        }
        ids.push(6);
    }
    drop(d);
    verify(&Database::open("test.db").unwrap(), &ids);
    println!(
        "redb checks passed: 20 winners, 140 conflicts, {} events",
        ids.len()
    );
}
fn sql(path: &str) -> Connection {
    let c = Connection::open(path).unwrap();
    c.execute_batch("pragma journal_mode=WAL; pragma synchronous=FULL; create table if not exists events(p integer primary key,id integer,v integer,data blob,unique(id,v)); create table if not exists heads(id integer primary key,v integer); create table if not exists meta(k integer primary key,p integer);insert or ignore into meta values(0,0);").unwrap();
    assert_eq!(
        c.query_row("pragma journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    assert_eq!(
        c.query_row("pragma synchronous", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    c
}
fn sql_append(c: &mut Connection, id: i64, v: i64, b: i64, exit: bool) {
    let t = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let actual: i64 = t
        .prepare_cached("select coalesce((select v from heads where id=?),0)")
        .unwrap()
        .query_row([id], |r| r.get(0))
        .unwrap();
    assert_eq!(actual, v);
    let p: i64 = t
        .prepare_cached("select p from meta where k=0")
        .unwrap()
        .query_row([], |r| r.get(0))
        .unwrap();
    {
        let mut st = t
            .prepare_cached("insert into events values(?,?,?,?)")
            .unwrap();
        for j in 1..=b {
            st.execute(params![p + j, id, v + j, DATA]).unwrap();
        }
    }
    t.prepare_cached("insert or replace into heads values(?,?)")
        .unwrap()
        .execute([id, v + b])
        .unwrap();
    t.prepare_cached("update meta set p=? where k=0")
        .unwrap()
        .execute([p + b])
        .unwrap();
    if exit {
        std::process::exit(0)
    }
    t.commit().unwrap()
}
fn scan_red(d: &Database, one: bool) -> Vec<Vec<u8>> {
    let r = d.begin_read().unwrap();
    let g = r.open_table(G).unwrap();
    if one {
        let s = r.open_table(S).unwrap();
        s.range((0, 1)..=(0, u64::MAX))
            .unwrap()
            .map(|row| {
                g.get(row.unwrap().1.value())
                    .unwrap()
                    .unwrap()
                    .value()
                    .2
                    .to_vec()
            })
            .collect()
    } else {
        g.iter()
            .unwrap()
            .map(|row| row.unwrap().1.value().2.to_vec())
            .collect()
    }
}
fn scan_sql(c: &Connection, one: bool) -> Vec<Vec<u8>> {
    c.prepare_cached(if one {
        "select data from events where id=0 order by v"
    } else {
        "select data from events order by p"
    })
    .unwrap()
    .query_map([], |r| r.get(0))
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}
fn bench(red: bool, b: u64, round: u64) {
    let path = format!("{red}-{b}-{round}.db");
    let db = red.then(|| Database::create(&path).unwrap());
    let mut c = (!red).then(|| sql(&path));
    let batch = vec![0; b as usize];
    let start = Instant::now();
    for i in 0..4096 / b {
        let id = i % 8;
        let v = i / 8 * b;
        if let Some(d) = &db {
            let mut a = batch.clone();
            a.fill(id);
            append(d, &[(id, v)], &a).unwrap()
        } else {
            sql_append(c.as_mut().unwrap(), id as _, v as _, b as _, false)
        }
    }
    let elapsed = start.elapsed();
    drop(db);
    drop(c);
    let db = red.then(|| Database::open(&path).unwrap());
    let c = (!red).then(|| Connection::open(&path).unwrap());
    print!(
        "{round} {} {b} {:.3}",
        if red { "redb" } else { "sqlite" },
        elapsed.as_secs_f64() * 1000.
    );
    for one in [false, true] {
        let scan = || {
            if let Some(d) = &db {
                scan_red(d, one)
            } else {
                scan_sql(c.as_ref().unwrap(), one)
            }
        };
        let rows = scan();
        assert_eq!(rows.len(), if one { 512 } else { 4096 });
        assert!(rows.iter().all(|x| x == DATA));
        let t = Instant::now();
        for _ in 0..50 {
            std::hint::black_box(scan());
        }
        print!(" {:.2}", t.elapsed().as_secs_f64() * 20000.);
    }
    println!();
}
fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("locked") => return locked(),
        Some("crash") => {
            let d = Database::open("test.db").unwrap();
            append(&d, &[(3, 0)], &[3]).unwrap();
            let w = d.begin_write().unwrap();
            stage(&w, &[(1, 2), (2, 1)], &[1, 2]).unwrap();
            std::process::exit(0)
        }
        Some("sqlcrash") => {
            let mut c = sql("crash.sqlite");
            sql_append(&mut c, 1, 0, 1, false);
            sql_append(&mut c, 1, 1, 2, true);
            unreachable!()
        }
        _ => (),
    }
    let dir = format!("run-{}", std::process::id());
    std::fs::create_dir(&dir).unwrap();
    std::env::set_current_dir(dir).unwrap();
    checks();
    child("sqlcrash");
    let c = Connection::open("crash.sqlite").unwrap();
    assert_eq!(scan_sql(&c, false), [DATA]);
    assert_eq!(
        c.query_row("select v,p from heads,meta", [], |r| Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?
        )))
        .unwrap(),
        (1, 1)
    );
    println!(
        "SQLite {} recovery passed; round engine batch append_ms global_us stream_us",
        rusqlite::version()
    );
    for round in 1..=5 {
        for b in [1, 16] {
            bench(round % 2 == 1, b, round);
            bench(round % 2 == 0, b, round)
        }
    }
}
