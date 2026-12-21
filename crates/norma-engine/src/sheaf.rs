use crate::graphblas::Q16_ONE;
use crate::hyperedge::DoubleCsrHypergraph;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestrictionMap {
    pub polarity_sign: i8,
    pub scope_depth: u8,
    pub weight_q16: u16,
}

impl Default for RestrictionMap {
    fn default() -> Self {
        Self {
            polarity_sign: 1,
            scope_depth: 0,
            weight_q16: u16::MAX,
        }
    }
}

impl RestrictionMap {
    pub const fn new(polarity_sign: i8, scope_depth: u8, weight_q16: u16) -> Self {
        Self {
            polarity_sign,
            scope_depth,
            weight_q16,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SheafConsistencyReport {
    pub total_energy_q16: u64,
    pub conflict_hyperedges: Vec<u32>,
    pub consistent: bool,
}

pub fn compute_coboundary_energy(
    graph: &DoubleCsrHypergraph,
    restrictions: &[RestrictionMap],
    node_states: &[i32],
) -> SheafConsistencyReport {
    let mut total_energy_q16: u64 = 0;
    let mut conflict_hyperedges = Vec::new();

    for (eid, meta) in graph.edge_meta.iter().enumerate() {
        if !meta.is_live() || meta.weight_q16 == 0 {
            continue;
        }
        let start = graph.e2v_ptr.get(eid).copied().unwrap_or(0) as usize;
        let end = graph.e2v_ptr.get(eid + 1).copied().unwrap_or(0) as usize;
        let verts = graph.e2v_verts.get(start..end).unwrap_or(&[]);
        if verts.len() < 2 {
            continue;
        }

        let mut observed_k: i128 = 0;
        let mut sum_f: i128 = 0;
        let mut sum_f2: i128 = 0;

        for (offset, &v) in verts.iter().enumerate() {
            let x_v = node_states.get(v as usize).copied().unwrap_or(0);
            if x_v == 0 {
                continue;
            }
            let r = restrictions
                .get(start.saturating_add(offset))
                .copied()
                .unwrap_or_default();
            let w_r = if r.weight_q16 == u16::MAX {
                i128::from(Q16_ONE)
            } else {
                i128::from(r.weight_q16)
            };
            let f_i = i128::from(r.polarity_sign)
                .saturating_mul(i128::from(x_v))
                .saturating_mul(w_r);
            observed_k = observed_k.saturating_add(1);
            sum_f = sum_f.saturating_add(f_i);
            sum_f2 = sum_f2.saturating_add(f_i.saturating_mul(f_i));
        }

        if observed_k < 2 {
            continue;
        }
        let raw_pair_sq = observed_k
            .saturating_mul(sum_f2)
            .saturating_sub(sum_f.saturating_mul(sum_f));
        if raw_pair_sq > 0 {
            let sq_q16 = (raw_pair_sq >> 16).max(1);
            let edge_w = if meta.weight_q16 == u16::MAX {
                i128::from(Q16_ONE)
            } else {
                i128::from(meta.weight_q16)
            };
            let energy_e = ((sq_q16.saturating_mul(edge_w)) >> 16).max(1);
            let energy_u64 = u64::try_from(energy_e).unwrap_or(u64::MAX);
            total_energy_q16 = total_energy_q16.saturating_add(energy_u64);
            conflict_hyperedges.push(meta.hyperedge_id);
        }
    }

    let consistent = total_energy_q16 == 0 && conflict_hyperedges.is_empty();
    SheafConsistencyReport {
        total_energy_q16,
        conflict_hyperedges,
        consistent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EngineResult;
    use crate::hyperedge::{EDGE_FLAG_LIVE, HyperedgeSpec};

    #[test]
    fn sheaf_coboundary_detects_polarity_and_state_conflicts() -> EngineResult<()> {
        let m0 = [(0u32, 0u16), (1, 1), (2, 2)];
        let m1 = [(2u32, 0u16), (3, 1)];
        let specs = [
            HyperedgeSpec {
                rel: 1,
                weight_q16: 65_535,
                flags: EDGE_FLAG_LIVE,
                scope_hash: 0,
                timestamp_ms: 0,
                members: &m0,
            },
            HyperedgeSpec {
                rel: 2,
                weight_q16: 65_535,
                flags: EDGE_FLAG_LIVE,
                scope_hash: 0,
                timestamp_ms: 0,
                members: &m1,
            },
        ];
        let graph = DoubleCsrHypergraph::from_hyperedges(4, &specs)?;
        let restrictions_ok = [
            RestrictionMap::new(1, 0, u16::MAX),
            RestrictionMap::new(1, 0, u16::MAX),
            RestrictionMap::new(1, 0, u16::MAX),
            RestrictionMap::new(1, 0, u16::MAX),
            RestrictionMap::new(-1, 0, u16::MAX),
        ];
        let states_ok = [10i32, 10, 10, -10];
        let rep_ok = compute_coboundary_energy(&graph, &restrictions_ok, &states_ok);
        assert!(rep_ok.consistent);
        assert_eq!(rep_ok.total_energy_q16, 0);
        assert!(rep_ok.conflict_hyperedges.is_empty());

        let states_conflict = [10i32, 10, 10, 10];
        let rep_bad = compute_coboundary_energy(&graph, &restrictions_ok, &states_conflict);
        assert!(!rep_bad.consistent);
        assert!(rep_bad.total_energy_q16 > 0);
        assert_eq!(rep_bad.conflict_hyperedges, vec![1]);
        Ok(())
    }

    #[test]
    fn sheaf_unobserved_25_percent_and_scope_depth_yield_zero_fp_and_full_recall()
    -> EngineResult<()> {
        let e0 = [(0u32, 0u16), (1, 1), (2, 2), (3, 3)];
        let e1 = [(4u32, 0u16), (5, 1), (6, 2), (7, 3)];
        let e2 = [(0u32, 0u16), (7, 1)];
        let specs = [
            HyperedgeSpec {
                rel: 1,
                weight_q16: 65_535,
                flags: EDGE_FLAG_LIVE,
                scope_hash: 0,
                timestamp_ms: 0,
                members: &e0,
            },
            HyperedgeSpec {
                rel: 2,
                weight_q16: 65_535,
                flags: EDGE_FLAG_LIVE,
                scope_hash: 0,
                timestamp_ms: 0,
                members: &e1,
            },
            HyperedgeSpec {
                rel: 3,
                weight_q16: 65_535,
                flags: EDGE_FLAG_LIVE,
                scope_hash: 0,
                timestamp_ms: 0,
                members: &e2,
            },
        ];
        let graph = DoubleCsrHypergraph::from_hyperedges(8, &specs)?;
        let restrictions = [
            RestrictionMap::new(1, 0, u16::MAX),
            RestrictionMap::new(1, 2, u16::MAX),
            RestrictionMap::new(1, 5, u16::MAX),
            RestrictionMap::new(-1, 1, u16::MAX),
            RestrictionMap::new(1, 0, u16::MAX),
            RestrictionMap::new(1, 4, u16::MAX),
            RestrictionMap::new(1, 7, u16::MAX),
            RestrictionMap::new(1, 3, u16::MAX),
            RestrictionMap::new(1, 0, u16::MAX),
            RestrictionMap::new(1, 6, u16::MAX),
        ];

        let consistent_with_unobserved = [10i32, 10, 0, -10, 10, 10, 10, 0];
        let rep_ok = compute_coboundary_energy(&graph, &restrictions, &consistent_with_unobserved);
        assert!(rep_ok.consistent);
        assert_eq!(rep_ok.total_energy_q16, 0);
        assert!(rep_ok.conflict_hyperedges.is_empty());

        let conflict_with_unobserved = [10i32, 10, 0, 10, 10, 0, -10, 10];
        let rep_bad = compute_coboundary_energy(&graph, &restrictions, &conflict_with_unobserved);
        assert!(!rep_bad.consistent);
        assert!(rep_bad.total_energy_q16 > 0);
        assert_eq!(rep_bad.conflict_hyperedges, vec![0, 1]);
        Ok(())
    }
}
