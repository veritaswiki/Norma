use crate::harness::DeterministicRng;

use super::types::{BilingualProbe, ExactProbe};

pub(super) struct BoundedCohortReservoir<K, V> {
    limit: usize,
    entries: Vec<(u64, K, V)>,
    max_prio: u64,
    max_idx: usize,
}

impl<K: Eq, V> BoundedCohortReservoir<K, V> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            entries: Vec::with_capacity(limit.min(64)),
            max_prio: u64::MAX,
            max_idx: 0,
        }
    }

    #[inline]
    pub(super) fn accepts_prio(&self, prio: u64) -> bool {
        self.limit > 0 && (self.entries.len() < self.limit || prio < self.max_prio)
    }

    pub(super) fn insert(&mut self, prio: u64, key: K, val: V) {
        if !self.accepts_prio(prio) {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(_, k, _)| k == &key) {
            let mut updated = false;
            if let Some(slot) = self.entries.get_mut(pos)
                && prio < slot.0
            {
                *slot = (prio, key, val);
                updated = true;
            }
            if updated && pos == self.max_idx {
                self.recompute_max();
            }
            return;
        }
        if self.entries.len() < self.limit {
            self.entries.push((prio, key, val));
            if self.entries.len() == self.limit {
                self.recompute_max();
            }
        } else if let Some(slot) = self.entries.get_mut(self.max_idx) {
            *slot = (prio, key, val);
            self.recompute_max();
        }
    }

    fn recompute_max(&mut self) {
        let mut best_p = 0u64;
        let mut best_i = 0usize;
        for (i, (p, _, _)) in self.entries.iter().enumerate() {
            if *p >= best_p {
                best_p = *p;
                best_i = i;
            }
        }
        self.max_prio = best_p;
        self.max_idx = best_i;
    }

    pub(super) fn into_sorted_values(mut self) -> Vec<V> {
        self.entries.sort_unstable_by_key(|(p, _, _)| *p);
        self.entries.into_iter().map(|(_, _, v)| v).collect()
    }
}

pub(super) struct CohortReservoirs {
    pub(super) ip: BoundedCohortReservoir<(String, String), ExactProbe>,
    pub(super) path: BoundedCohortReservoir<(String, String), ExactProbe>,
    pub(super) host: BoundedCohortReservoir<(String, String, String), ExactProbe>,
    pub(super) cfg: BoundedCohortReservoir<(String, String, String), ExactProbe>,
    pub(super) cjk: BoundedCohortReservoir<(String, String), BilingualProbe>,
    pub(super) mixed: BoundedCohortReservoir<(String, String), BilingualProbe>,
}

impl CohortReservoirs {
    pub(super) fn new() -> Self {
        Self {
            ip: BoundedCohortReservoir::new(30),
            path: BoundedCohortReservoir::new(30),
            host: BoundedCohortReservoir::new(30),
            cfg: BoundedCohortReservoir::new(30),
            cjk: BoundedCohortReservoir::new(32),
            mixed: BoundedCohortReservoir::new(20),
        }
    }
}

pub(super) struct RowPrios {
    pub(super) ip: u64,
    pub(super) path: u64,
    pub(super) host: u64,
    pub(super) cfg: u64,
    pub(super) cjk: u64,
    pub(super) mixed: u64,
    pub(super) want_ip: bool,
    pub(super) want_path: bool,
    pub(super) want_host: bool,
    pub(super) want_cfg: bool,
    pub(super) want_cjk: bool,
    pub(super) want_mixed: bool,
}

impl RowPrios {
    pub(super) fn draw(rng: &mut DeterministicRng, res: &CohortReservoirs) -> Self {
        let ip = rng.next_u64();
        let path = rng.next_u64();
        let host = rng.next_u64();
        let cfg = rng.next_u64();
        let cjk = rng.next_u64();
        let mixed = rng.next_u64();
        Self {
            ip,
            path,
            host,
            cfg,
            cjk,
            mixed,
            want_ip: res.ip.accepts_prio(ip),
            want_path: res.path.accepts_prio(path),
            want_host: res.host.accepts_prio(host),
            want_cfg: res.cfg.accepts_prio(cfg),
            want_cjk: res.cjk.accepts_prio(cjk),
            want_mixed: res.mixed.accepts_prio(mixed),
        }
    }

    pub(super) fn want_any(&self) -> bool {
        self.want_ip
            || self.want_path
            || self.want_host
            || self.want_cfg
            || self.want_cjk
            || self.want_mixed
    }
}
