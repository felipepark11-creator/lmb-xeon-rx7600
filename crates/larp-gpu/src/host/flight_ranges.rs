//! A per-thread range cache for constant-buffer checks during command recording.
//! Only addresses and a generation are cached, never pointers to resources.

use std::cell::RefCell;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

type Range = (usize, usize);
type Owned = (usize, usize, usize);

// One KiB per recording thread. For larger snapshots retain just the
// last known gap, and fall back to the shared index everywhere else.
const MAX_LOCAL: usize = 64;

struct Cache {
    generation: u64,
    gap: Range,
    ranges: [Range; MAX_LOCAL],
    count: usize,
}

impl Cache {
    const EMPTY: Self = Self {
        generation: 0,
        gap: (0, 0),
        ranges: [(0, 0); MAX_LOCAL],
        count: 0,
    };
}

struct Snapshot {
    generation: AtomicU64,
    ranges: RwLock<(Vec<Range>, Vec<Owned>)>,
}

impl Snapshot {
    const fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            ranges: RwLock::new((Vec::new(), Vec::new())),
        }
    }

    fn publish(&self, written: &[Range], by_copy: &[Owned]) {
        let mut now = self.ranges.write().unwrap_or_else(|e| e.into_inner());
        now.0.clear();
        now.0.extend_from_slice(written);
        now.1.clear();
        now.1.extend_from_slice(by_copy);
        // Publish before unlocking. A reader hitting the old generation
        // during this update is ordered before publication, as if it had
        // taken the read lock first. Misses read both under the same lock.
        self.generation.fetch_add(1, Ordering::Release);
    }

    #[inline]
    fn overlaps(&self, cache: &mut Cache, from: usize, to: usize) -> bool {
        if from >= to {
            return false;
        }
        if self.generation.load(Ordering::Acquire) == cache.generation {
            if from >= cache.gap.0 && to <= cache.gap.1 {
                return false;
            }
            if cache.count <= MAX_LOCAL {
                return super::touches(&cache.ranges[..cache.count], from, to);
            }
        }
        self.lookup(cache, from, to)
    }

    fn lookup(&self, cache: &mut Cache, from: usize, to: usize) -> bool {
        let now = self.ranges.read().unwrap_or_else(|e| e.into_inner());
        let ranges = &now.0;
        cache.generation = self.generation.load(Ordering::Relaxed);
        cache.count = ranges.len();
        if ranges.len() <= MAX_LOCAL {
            cache.ranges[..ranges.len()].copy_from_slice(ranges);
        }
        let i = ranges.partition_point(|r| r.1 <= from);
        let end = ranges.get(i).map_or(usize::MAX, |r| r.0);
        cache.gap = (if i == 0 { 0 } else { ranges[i - 1].1 }, end);
        to > end
    }
}

static CURRENT: Snapshot = Snapshot::new();

thread_local! {
    // Tied to CURRENT for its entire lifetime.
    static CACHE: RefCell<Cache> = const { RefCell::new(Cache::EMPTY) };
}

pub(super) fn publish(written: &[Range], by_copy: &[Owned]) {
    CURRENT.publish(written, by_copy);
}

#[inline]
pub(super) fn overlaps(from: usize, to: usize) -> bool {
    CACHE.with_borrow_mut(|cache| CURRENT.overlaps(cache, from, to))
}

pub(super) fn only(owner: usize, from: usize, to: usize) -> bool {
    let now = CURRENT.ranges.read().unwrap_or_else(|e| e.into_inner());
    now.1
        .iter()
        .all(|&(o, a, b)| o == owner || a >= to || from >= b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_cache_matches_joined_ranges_across_publications() {
        let snapshot = Snapshot::new();
        let mut cache = Cache::EMPTY;
        for ranges in [
            &[][..],
            &[(0, 2), (5, 8), (16, 18)],
            &[(2, 5), (8, 16), (18, usize::MAX)],
            &[(1, usize::MAX)],
            &[],
        ] {
            snapshot.publish(ranges, &[]);
            for from in (0..24).chain([usize::MAX - 1, usize::MAX]) {
                for to in (0..24).chain([usize::MAX]) {
                    assert_eq!(
                        snapshot.overlaps(&mut cache, from, to),
                        super::super::touches(ranges, from, to)
                    );
                }
            }
        }
    }

    #[test]
    fn crossing_the_local_limit_never_reuses_old_entries() {
        let snapshot = Snapshot::new();
        let mut cache = Cache::EMPTY;
        let ranges: Vec<_> = (0..MAX_LOCAL * 2).map(|i| (4 * i, 4 * i + 2)).collect();
        for n in [MAX_LOCAL, MAX_LOCAL + 1, MAX_LOCAL * 2, 1, 0] {
            snapshot.publish(&ranges[..n], &[]);
            for start in 0..MAX_LOCAL * 8 {
                let end = start + 1;
                assert_eq!(
                    snapshot.overlaps(&mut cache, start, end),
                    super::super::touches(&ranges[..n], start, end)
                );
            }
        }
    }

    #[test]
    fn new_flight_inside_a_cached_gap_is_not_missed() {
        let snapshot = Snapshot::new();
        let mut cache = Cache::EMPTY;
        assert!(!snapshot.overlaps(&mut cache, 0, usize::MAX));
        std::thread::scope(|scope| {
            scope.spawn(|| snapshot.publish(&[(50, 60)], &[(1, 50, 60)]));
        });
        assert!(snapshot.overlaps(&mut cache, 51, 52));
        assert!(!snapshot.overlaps(&mut cache, 60, 90));
        assert!(snapshot.overlaps(&mut cache, 49, 51));
        snapshot.publish(&[], &[]);
        assert!(!snapshot.overlaps(&mut cache, 51, 52));
    }
}
