use std::cmp::Ordering;

use crate::error::EngineResult;
use crate::graph_recall::HUB_DEGREE_LIMIT;
use crate::graphblas::Q16_ONE;
use crate::hyperedge::DoubleCsrHypergraph;

const DEFAULT_ALPHA_Q16: u32 = 9_830;
const DEFAULT_EPSILON_Q16: u32 = 64;
const DEFAULT_MAX_PUSHES: usize = 4_096;
const HUB_DAMPING_SQRT_THRESHOLD: u32 = 64;
const HUB_DAMPING_MIN_Q16: u32 = 64;

#[inline]
#[must_use]
fn isqrt_u32(n: u32) -> u32 {
    if n < 2 {
        return n;
    }
    let mut x = 1u32 << (32u32.saturating_sub(n.leading_zeros()).div_ceil(2));
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

#[inline]
#[must_use]
pub fn hypervertex_hub_damping_q16(deg: u32) -> u32 {
    let shifted = deg.saturating_add(2);
    let log2_floor = 31u32.saturating_sub(shifted.leading_zeros()).max(1);
    let base = Q16_ONE / log2_floor;
    if deg > HUB_DAMPING_SQRT_THRESHOLD {
        let root = isqrt_u32(deg).max(1);
        ((u64::from(base) * 8) / u64::from(root))
            .clamp(u64::from(HUB_DAMPING_MIN_Q16), u64::from(Q16_ONE)) as u32
    } else {
        base.clamp(HUB_DAMPING_MIN_Q16, Q16_ONE)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HypergraphPprConfig {
    pub alpha_q16: u32,
    pub epsilon_q16: u32,
    pub max_pushes: usize,
    pub hub_degree_limit: u32,
    pub rel_filter: Option<u32>,
    pub exclude_self_loop: bool,
    pub hub_damping_enabled: bool,
}

impl Default for HypergraphPprConfig {
    fn default() -> Self {
        Self {
            alpha_q16: DEFAULT_ALPHA_Q16,
            epsilon_q16: DEFAULT_EPSILON_Q16,
            max_pushes: DEFAULT_MAX_PUSHES,
            hub_degree_limit: HUB_DEGREE_LIMIT,
            rel_filter: None,
            exclude_self_loop: true,
            hub_damping_enabled: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HypergraphPprScratch {
    p: Vec<u32>,
    r: Vec<u32>,
    marks: Vec<u32>,
    in_queue: Vec<u32>,
    touched: Vec<u32>,
    queue: Vec<u32>,
    q_head: usize,
    q_tail: usize,
    generation: u32,
    last_pushes: usize,
}

impl HypergraphPprScratch {
    pub fn with_capacity(num_nodes: usize) -> Self {
        let q_cap = num_nodes.saturating_add(1).max(16);
        Self {
            p: vec![0; num_nodes],
            r: vec![0; num_nodes],
            marks: vec![0; num_nodes],
            in_queue: vec![0; num_nodes],
            touched: Vec::with_capacity(num_nodes.max(16)),
            queue: vec![0; q_cap],
            q_head: 0,
            q_tail: 0,
            generation: 0,
            last_pushes: 0,
        }
    }

    pub fn capacities(&self) -> (usize, usize, usize, usize, usize, usize) {
        (
            self.p.capacity(),
            self.r.capacity(),
            self.marks.capacity(),
            self.in_queue.capacity(),
            self.touched.capacity(),
            self.queue.capacity(),
        )
    }

    pub fn last_touched_count(&self) -> usize {
        self.touched.len()
    }

    pub fn last_push_count(&self) -> usize {
        self.last_pushes
    }

    pub fn ensure_nodes(&mut self, num_nodes: usize) {
        if self.p.len() < num_nodes {
            self.p.resize(num_nodes, 0);
        }
        if self.r.len() < num_nodes {
            self.r.resize(num_nodes, 0);
        }
        if self.marks.len() < num_nodes {
            self.marks.resize(num_nodes, 0);
        }
        if self.in_queue.len() < num_nodes {
            self.in_queue.resize(num_nodes, 0);
        }
        if self.touched.capacity() < num_nodes {
            self.touched
                .reserve(num_nodes.saturating_sub(self.touched.len()));
        }
        let q_need = num_nodes.saturating_add(1);
        if self.queue.len() < q_need {
            self.queue.resize(q_need, 0);
        }
    }

    fn next_stamp(&mut self) -> u32 {
        if self.generation == u32::MAX {
            self.marks.fill(0);
            self.in_queue.fill(0);
            self.generation = 1;
        } else {
            self.generation += 1;
        }
        self.touched.clear();
        self.q_head = 0;
        self.q_tail = 0;
        self.generation
    }

    fn touch_node(&mut self, node: u32, stamp: u32) {
        let idx = node as usize;
        if let Some(mark) = self.marks.get_mut(idx)
            && *mark != stamp
        {
            *mark = stamp;
            if let Some(slot) = self.p.get_mut(idx) {
                *slot = 0;
            }
            if let Some(slot) = self.r.get_mut(idx) {
                *slot = 0;
            }
            self.touched.push(node);
        }
    }

    fn add_residual(&mut self, node: u32, delta: u32, stamp: u32) -> u32 {
        self.touch_node(node, stamp);
        let idx = node as usize;
        if let Some(slot) = self.r.get_mut(idx) {
            *slot = slot.saturating_add(delta);
            *slot
        } else {
            0
        }
    }

    fn enqueue(&mut self, node: u32, stamp: u32) {
        let idx = node as usize;
        let q_len = self.queue.len();
        if q_len <= 1 {
            return;
        }
        if let Some(inq) = self.in_queue.get_mut(idx)
            && *inq != stamp
        {
            let next_tail = (self.q_tail + 1) % q_len;
            if next_tail != self.q_head
                && let Some(slot) = self.queue.get_mut(self.q_tail)
            {
                *slot = node;
                self.q_tail = next_tail;
                *inq = stamp;
            }
        }
    }

    fn dequeue(&mut self) -> Option<u32> {
        if self.q_head == self.q_tail {
            return None;
        }
        let q_len = self.queue.len();
        let node = self.queue.get(self.q_head).copied()?;
        self.q_head = (self.q_head + 1) % q_len;
        if let Some(inq) = self.in_queue.get_mut(node as usize) {
            *inq = 0;
        }
        Some(node)
    }
}

pub fn strongly_local_hypergraph_ppr(
    graph: &DoubleCsrHypergraph,
    seeds: &[(u32, u32)],
    cfg: &HypergraphPprConfig,
    scratch: &mut HypergraphPprScratch,
    out: &mut Vec<(u32, u32)>,
) -> EngineResult<()> {
    out.clear();
    let num_nodes = graph.num_vertices();
    if num_nodes == 0 || seeds.is_empty() {
        return Ok(());
    }

    scratch.ensure_nodes(num_nodes);
    let stamp = scratch.next_stamp();
    let alpha_q16 = cfg.alpha_q16.clamp(1, Q16_ONE);

    for &(seed, mass) in seeds {
        if (seed as usize) >= num_nodes || mass == 0 {
            continue;
        }
        let deg_u = graph.vertex_deg.get(seed as usize).copied().unwrap_or(0);
        if deg_u == 0 || deg_u > cfg.hub_degree_limit {
            scratch.touch_node(seed, stamp);
            let p_seed = ((u64::from(mass) * u64::from(alpha_q16)) >> 16).max(1) as u32;
            if let Some(slot) = scratch.p.get_mut(seed as usize) {
                *slot = slot.saturating_add(p_seed);
            }
            continue;
        }
        let r_u = scratch.add_residual(seed, mass, stamp);
        let threshold = u64::from(cfg.epsilon_q16).saturating_mul(u64::from(deg_u));
        if u64::from(r_u) >= threshold {
            scratch.enqueue(seed, stamp);
        }
    }

    let mut pushes = 0usize;
    while pushes < cfg.max_pushes {
        let Some(u) = scratch.dequeue() else {
            break;
        };
        let u_idx = u as usize;
        let deg_u = graph.vertex_deg.get(u_idx).copied().unwrap_or(0);
        if deg_u == 0 || deg_u > cfg.hub_degree_limit {
            continue;
        }
        let r_u = scratch.r.get(u_idx).copied().unwrap_or(0);
        if r_u == 0 {
            continue;
        }
        let threshold = u64::from(cfg.epsilon_q16).saturating_mul(u64::from(deg_u));
        if u64::from(r_u) < threshold {
            continue;
        }

        let p_delta = ((u64::from(r_u) * u64::from(alpha_q16)) >> 16).max(1) as u32;
        if let Some(p_slot) = scratch.p.get_mut(u_idx) {
            *p_slot = p_slot.saturating_add(p_delta);
        }
        let rem_raw = r_u.saturating_sub(p_delta);
        let rem = if cfg.hub_damping_enabled {
            let damp = hypervertex_hub_damping_q16(deg_u);
            ((u64::from(rem_raw) * u64::from(damp)) >> 16) as u32
        } else {
            rem_raw
        };
        if let Some(r_slot) = scratch.r.get_mut(u_idx) {
            *r_slot = 0;
        }
        pushes = pushes.saturating_add(1);

        if rem == 0 {
            continue;
        }

        let incident_edges = graph.vertex_edges(u);
        let min_edeg = if cfg.exclude_self_loop { 2 } else { 1 };
        let mut total_w: u64 = 0;
        for &eid in incident_edges {
            let Some(meta) = graph.edge_meta.get(eid as usize) else {
                continue;
            };
            if !meta.is_live() {
                continue;
            }
            if let Some(rel) = cfg.rel_filter
                && meta.rel != rel
            {
                continue;
            }
            let edeg = graph.edge_deg.get(eid as usize).copied().unwrap_or(0);
            if edeg < min_edeg {
                continue;
            }
            let w_e = if meta.weight_q16 == u16::MAX {
                u64::from(Q16_ONE)
            } else {
                u64::from(meta.weight_q16).max(1)
            };
            total_w = total_w.saturating_add(w_e);
        }

        if total_w == 0 {
            if let Some(p_slot) = scratch.p.get_mut(u_idx) {
                *p_slot = p_slot.saturating_add(rem);
            }
            continue;
        }

        for &eid in incident_edges {
            let Some(meta) = graph.edge_meta.get(eid as usize) else {
                continue;
            };
            if !meta.is_live() {
                continue;
            }
            if let Some(rel) = cfg.rel_filter
                && meta.rel != rel
            {
                continue;
            }
            let edeg = graph.edge_deg.get(eid as usize).copied().unwrap_or(0);
            if edeg < min_edeg {
                continue;
            }
            let denom = if cfg.exclude_self_loop {
                edeg.saturating_sub(1)
            } else {
                edeg
            };
            let w_e = if meta.weight_q16 == u16::MAX {
                u64::from(Q16_ONE)
            } else {
                u64::from(meta.weight_q16).max(1)
            };
            let edge_mass = (u64::from(rem) * w_e) / total_w;
            let per_v = (edge_mass / u64::from(denom)).min(u64::from(u32::MAX)) as u32;
            if per_v == 0 {
                continue;
            }
            for &v in graph.edge_vertices(eid) {
                if cfg.exclude_self_loop && v == u {
                    continue;
                }
                let deg_v = graph.vertex_deg.get(v as usize).copied().unwrap_or(0);
                if deg_v == 0 || deg_v > cfg.hub_degree_limit {
                    continue;
                }
                let push_v = if cfg.hub_damping_enabled {
                    let damp_v = hypervertex_hub_damping_q16(deg_v);
                    ((u64::from(per_v) * u64::from(damp_v)) >> 16) as u32
                } else {
                    per_v
                };
                if push_v == 0 {
                    continue;
                }
                let r_v = scratch.add_residual(v, push_v, stamp);
                let v_thresh = u64::from(cfg.epsilon_q16).saturating_mul(u64::from(deg_v));
                if u64::from(r_v) >= v_thresh {
                    scratch.enqueue(v, stamp);
                }
            }
        }
    }
    scratch.last_pushes = pushes;

    for &node in &scratch.touched {
        if let Some(&val) = scratch.p.get(node as usize)
            && val > 0
        {
            out.push((node, val));
        }
    }
    out.sort_unstable_by(|a, b| match b.1.cmp(&a.1) {
        Ordering::Equal => a.0.cmp(&b.0),
        other => other,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hyperedge::{EDGE_FLAG_LIVE, HyperedgeSpec};

    #[test]
    fn strongly_local_ppr_kary_locality_hub_isolation_and_zero_realloc() -> EngineResult<()> {
        let num_vertices = 2_000usize;
        let hub = 50u32;
        let mut specs_data: Vec<Vec<(u32, u16)>> = Vec::new();
        specs_data.push(vec![(0, 0), (1, 1), (2, 2)]);
        specs_data.push(vec![(1, 0), (3, 1), (4, 2)]);
        specs_data.push(vec![(0, 0), (hub, 1)]);
        for t in 100u32..(100 + HUB_DEGREE_LIMIT + 12) {
            specs_data.push(vec![(hub, 0), (t, 1)]);
        }
        for i in 500u32..900u32 {
            specs_data.push(vec![(i, 0), (i + 1, 1)]);
        }
        let specs: Vec<HyperedgeSpec<'_>> = specs_data
            .iter()
            .map(|members| HyperedgeSpec {
                rel: 1,
                weight_q16: 65_535,
                flags: EDGE_FLAG_LIVE,
                scope_hash: 0,
                timestamp_ms: 0,
                members: members.as_slice(),
            })
            .collect();
        let graph = DoubleCsrHypergraph::from_hyperedges(num_vertices, &specs)?;
        let cfg = HypergraphPprConfig::default();
        let mut scratch = HypergraphPprScratch::with_capacity(num_vertices);
        let mut out = Vec::with_capacity(num_vertices);

        strongly_local_hypergraph_ppr(&graph, &[(0, Q16_ONE)], &cfg, &mut scratch, &mut out)?;
        let touched = scratch.last_touched_count();
        assert!(touched <= 16, "expected local touched <= 16, got {touched}");
        assert!(out.iter().any(|&(v, _)| v == 0));
        assert!(out.iter().any(|&(v, _)| v == 1));
        assert!(out.iter().any(|&(v, _)| v == 2));
        assert!(out.iter().any(|&(v, _)| v == 3));
        assert!(!out.iter().any(|&(v, _)| v == hub));
        assert!(!out.iter().any(|&(v, _)| v == 100));
        assert!(!out.iter().any(|&(v, _)| v >= 500));

        let caps_before = scratch.capacities();
        let out_cap_before = out.capacity();
        for _ in 0..500 {
            strongly_local_hypergraph_ppr(&graph, &[(0, Q16_ONE)], &cfg, &mut scratch, &mut out)?;
            assert_eq!(scratch.capacities(), caps_before);
            assert_eq!(out.capacity(), out_cap_before);
        }
        Ok(())
    }

    #[test]
    fn strongly_local_ppr_exclude_self_loop_cuts_redundant_pushes() -> EngineResult<()> {
        let hub = 20u32;
        let mut specs_data: Vec<Vec<(u32, u16)>> = vec![
            vec![(0, 0), (1, 1)],
            vec![(1, 0), (2, 1)],
            vec![(2, 0), (3, 1)],
            vec![(0, 0), (hub, 1)],
        ];
        for t in 30u32..(30 + HUB_DEGREE_LIMIT + 4) {
            specs_data.push(vec![(hub, 0), (t, 1)]);
        }
        let specs: Vec<HyperedgeSpec<'_>> = specs_data
            .iter()
            .map(|members| HyperedgeSpec {
                rel: 1,
                weight_q16: 65_535,
                flags: EDGE_FLAG_LIVE,
                scope_hash: 0,
                timestamp_ms: 0,
                members: members.as_slice(),
            })
            .collect();
        let num_vertices = (30 + HUB_DEGREE_LIMIT + 8) as usize;
        let graph = DoubleCsrHypergraph::from_hyperedges(num_vertices, &specs)?;
        let mut scratch = HypergraphPprScratch::with_capacity(num_vertices);
        let mut out_no_self = Vec::with_capacity(num_vertices);
        let mut out_with_self = Vec::with_capacity(num_vertices);

        let cfg_with_self = HypergraphPprConfig {
            epsilon_q16: 256,
            exclude_self_loop: false,
            ..HypergraphPprConfig::default()
        };
        strongly_local_hypergraph_ppr(
            &graph,
            &[(0, Q16_ONE)],
            &cfg_with_self,
            &mut scratch,
            &mut out_with_self,
        )?;
        let pushes_with_self = scratch.last_push_count();

        let cfg_no_self = HypergraphPprConfig {
            epsilon_q16: 256,
            ..HypergraphPprConfig::default()
        };
        assert!(cfg_no_self.exclude_self_loop);
        strongly_local_hypergraph_ppr(
            &graph,
            &[(0, Q16_ONE)],
            &cfg_no_self,
            &mut scratch,
            &mut out_no_self,
        )?;
        let pushes_no_self = scratch.last_push_count();

        assert!(
            pushes_no_self < pushes_with_self,
            "expected exclude_self_loop to cut redundant pushes: no_self={pushes_no_self}, with_self={pushes_with_self}"
        );
        let mass_of =
            |out: &[(u32, u32)], v: u32| out.iter().find(|&&(n, _)| n == v).map_or(0, |&(_, m)| m);
        assert!(mass_of(&out_no_self, 2) > mass_of(&out_with_self, 2));
        assert!(mass_of(&out_no_self, 3) > mass_of(&out_with_self, 3));
        assert_eq!(mass_of(&out_no_self, hub), 0);
        Ok(())
    }

    #[test]
    fn hypervertex_hub_damping_monotonically_attenuates_high_degree_hubs() -> EngineResult<()> {
        let d1 = hypervertex_hub_damping_q16(1);
        let d8 = hypervertex_hub_damping_q16(8);
        let d64 = hypervertex_hub_damping_q16(64);
        let d95 = hypervertex_hub_damping_q16(95);
        let d256 = hypervertex_hub_damping_q16(256);
        assert!(d1 >= d8);
        assert!(d8 >= d64);
        assert!(d64 > d95);
        assert!(d95 > d256);
        assert!(d256 >= HUB_DAMPING_MIN_Q16);

        let hub = 10u32;
        let rare = 11u32;
        let target = 12u32;
        let mut specs_data: Vec<Vec<(u32, u16)>> = vec![
            vec![(0, 0), (hub, 1)],
            vec![(0, 0), (rare, 1)],
            vec![(rare, 0), (target, 1)],
        ];
        for t in 20u32..115u32 {
            specs_data.push(vec![(hub, 0), (t, 1)]);
        }
        let specs: Vec<HyperedgeSpec<'_>> = specs_data
            .iter()
            .map(|members| HyperedgeSpec {
                rel: 1,
                weight_q16: 65_535,
                flags: EDGE_FLAG_LIVE,
                scope_hash: 0,
                timestamp_ms: 0,
                members: members.as_slice(),
            })
            .collect();
        let graph = DoubleCsrHypergraph::from_hyperedges(128, &specs)?;
        let cfg = HypergraphPprConfig {
            hub_degree_limit: 256,
            hub_damping_enabled: true,
            epsilon_q16: 4,
            ..HypergraphPprConfig::default()
        };
        let mut scratch = HypergraphPprScratch::with_capacity(128);
        let mut out = Vec::with_capacity(128);
        strongly_local_hypergraph_ppr(&graph, &[(0, Q16_ONE)], &cfg, &mut scratch, &mut out)?;
        let mass_of = |v: u32| out.iter().find(|&&(n, _)| n == v).map_or(0, |&(_, m)| m);
        assert!(
            mass_of(target) > mass_of(20),
            "rare facet target ({}) should outrank damped hub neighbor ({})",
            mass_of(target),
            mass_of(20)
        );
        Ok(())
    }
}
