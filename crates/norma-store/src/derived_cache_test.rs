use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::StoreRuntimeCache;

#[test]
fn runtime_cache_retains_bounded_idempotent_receipts_only() {
    let cache = StoreRuntimeCache::new();
    let d1 = [7u8; 32];
    assert!(cache.get_idempotent_json("k1", &d1).is_none());
    cache.put_idempotent_json("k1", d1, "{\"ok\":true}".to_owned());
    assert_eq!(
        cache.get_idempotent_json("k1", &d1).as_deref(),
        Some("{\"ok\":true}")
    );
    assert!(cache.get_idempotent_json("k1", &[8u8; 32]).is_none());
    assert!(cache.peek_space("missing-space", 0).is_none());
}

#[test]
fn runtime_cache_spaces_map_is_strictly_bounded() {
    let cache = StoreRuntimeCache::new();
    for i in 0..400u64 {
        let sp = format!("space-{i}");
        let _ = cache.get_or_sync_with_meta(&sp, i, 1);
    }
    assert!(cache.spaces.load().len() <= super::MAX_CACHED_SPACES);
}

#[test]
fn sync_xproc_reload_gen_is_monotonic_and_rejects_stale_space_inserts() {
    let cache = StoreRuntimeCache::new();
    let s1 = cache.sync_space_epoch("sp1", 10, 1, 1, 1);
    assert_eq!(s1.prefix_epoch, 10);
    assert_eq!(cache.observed_reload_gen.load(Ordering::Acquire), 1);

    // Advance to gen 2: clears gen 1 entry.
    cache.sync_xproc_reload_gen(2);
    assert_eq!(cache.observed_reload_gen.load(Ordering::Acquire), 2);
    assert!(cache.peek_space("sp1", 2).is_none());

    // Insert gen 2 entry.
    let s2 = cache.sync_space_epoch("sp1", 20, 2, 2, 2);
    assert_eq!(s2.prefix_epoch, 20);
    assert_eq!(cache.peek_space("sp1", 2).map(|c| c.prefix_epoch), Some(20));

    // Stale gen 1 sync_xproc_reload_gen MUST NOT roll back observed_reload_gen or wipe gen 2.
    cache.sync_xproc_reload_gen(1);
    assert_eq!(cache.observed_reload_gen.load(Ordering::Acquire), 2);
    assert_eq!(cache.peek_space("sp1", 2).map(|c| c.prefix_epoch), Some(20));
    assert!(cache.peek_space("sp1", 1).is_none());

    // Stale gen 1 sync_space_epoch MUST NOT overwrite gen 2 entry in shared map.
    let ephemeral = cache.sync_space_epoch("sp1", 10, 1, 1, 1);
    assert_eq!(ephemeral.prefix_epoch, 10);
    assert_eq!(cache.observed_reload_gen.load(Ordering::Acquire), 2);
    assert_eq!(cache.peek_space("sp1", 2).map(|c| c.prefix_epoch), Some(20));
}

#[test]
fn concurrent_reload_gen_advance_never_retains_stale_generation_entry() {
    let cache = Arc::new(StoreRuntimeCache::new());
    for round in 1..=64u64 {
        let stale_gen = round * 2;
        let fresh_gen = stale_gen + 1;
        let stale_ep = stale_gen * 100;
        let fresh_ep = fresh_gen * 100;

        let _ = cache.sync_space_epoch("race", stale_ep, 1, 1, stale_gen);
        let c1 = Arc::clone(&cache);
        let c2 = Arc::clone(&cache);
        std::thread::scope(|s| {
            let t_stale = s.spawn(move || {
                for _ in 0..32 {
                    let _ = c1.sync_space_epoch("race", stale_ep, 1, 1, stale_gen);
                }
            });
            let t_fresh = s.spawn(move || {
                c2.sync_xproc_reload_gen(fresh_gen);
                let _ = c2.sync_space_epoch("race", fresh_ep, 2, 2, fresh_gen);
            });
            t_stale.join().expect("stale thread");
            t_fresh.join().expect("fresh thread");
        });

        assert_eq!(cache.observed_reload_gen.load(Ordering::Acquire), fresh_gen);
        let peeked = cache
            .peek_space("race", fresh_gen)
            .expect("fresh entry must survive stale writer race");
        assert_eq!(peeked.prefix_epoch, fresh_ep);
    }
}
