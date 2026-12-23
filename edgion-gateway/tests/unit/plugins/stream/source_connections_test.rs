use super::*;
use std::net::Ipv4Addr;
use std::sync::Barrier;
use std::thread;

fn peer(i: u32) -> IpAddr {
    Ipv4Addr::from(i).into()
}

fn assert_empty(table: &SourceConnections) {
    assert_eq!(table.sources.load(Ordering::Relaxed), 0);
    assert!(table.shards.iter().all(|shard| shard.lock().is_empty()));
}

#[test]
fn saturation_preserves_live_peers_and_reclaims_only_on_last_release() {
    let table = Arc::new(SourceConnections {
        capacity: 2,
        ..Default::default()
    });
    assert_empty(&table);
    let (a, one) = table.acquire(peer(1)).unwrap();
    let (b, _) = table.acquire(peer(2)).unwrap();
    let (a2, two) = table.acquire(peer(1)).unwrap();
    assert_eq!((one, two), (1, 2));
    drop(a);
    assert!(table.acquire(peer(3)).is_none());
    drop(a2);
    let (c, ordinal) = table.acquire(peer(3)).unwrap();
    assert_eq!(ordinal, 1);
    assert!(table.acquire(peer(1)).is_none());
    drop((b, c));
    assert_empty(&table);
}

#[test]
fn distinct_sources_share_one_strict_capacity_across_shards() {
    let table = Arc::new(SourceConnections {
        capacity: 7,
        ..Default::default()
    });
    let start = Barrier::new(32);
    thread::scope(|scope| {
        let attempts: Vec<_> = (1..=32)
            .map(|i| {
                let table = &table;
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    table.acquire(peer(i))
                })
            })
            .collect();
        let held: Vec<_> = attempts.into_iter().filter_map(|h| h.join().unwrap()).collect();
        assert_eq!(held.len(), 7);
        assert_eq!(table.sources.load(Ordering::Relaxed), 7);
    });
    assert_empty(&table);
}

#[test]
fn concurrent_last_drop_and_reacquire_never_split_a_peer() {
    let table = Arc::new(SourceConnections::default());
    let start = Barrier::new(8);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                start.wait();
                for _ in 0..2000 {
                    let (slot, ordinal) = table.acquire(peer(1)).unwrap();
                    assert!((1..=8).contains(&ordinal));
                    assert_eq!(table.sources.load(Ordering::Relaxed), 1);
                    drop(slot);
                }
            });
        }
    });
    assert_empty(&table);
}
