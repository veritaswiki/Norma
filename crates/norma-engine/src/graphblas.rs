use std::cmp::Ordering;

use crate::error::EngineResult;
use crate::hyperedge::HyperEdgeCsr;

pub const Q16_ONE: u32 = 65_536;

pub trait Semiring: Copy {
    type Scalar: Copy + PartialOrd;
    fn zero() -> Self::Scalar;
    fn one() -> Self::Scalar;
    fn add(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar;
    fn mul(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar;
    fn from_weight_q16(w: u16) -> Self::Scalar;
    fn is_zero(v: Self::Scalar) -> bool;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PlusTimesQ16Semiring;

impl Semiring for PlusTimesQ16Semiring {
    type Scalar = u32;

    fn zero() -> Self::Scalar {
        0
    }

    fn one() -> Self::Scalar {
        Q16_ONE
    }

    fn add(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar {
        a.saturating_add(b)
    }

    fn mul(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar {
        ((u128::from(a) * u128::from(b)) >> 16).min(u128::from(u32::MAX)) as u32
    }

    fn from_weight_q16(w: u16) -> Self::Scalar {
        if w == u16::MAX { Q16_ONE } else { u32::from(w) }
    }

    fn is_zero(v: Self::Scalar) -> bool {
        v == 0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MaxTimesQ16Semiring;

impl Semiring for MaxTimesQ16Semiring {
    type Scalar = u32;

    fn zero() -> Self::Scalar {
        0
    }

    fn one() -> Self::Scalar {
        Q16_ONE
    }

    fn add(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar {
        a.max(b)
    }

    fn mul(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar {
        ((u128::from(a) * u128::from(b)) >> 16).min(u128::from(u32::MAX)) as u32
    }

    fn from_weight_q16(w: u16) -> Self::Scalar {
        if w == u16::MAX { Q16_ONE } else { u32::from(w) }
    }

    fn is_zero(v: Self::Scalar) -> bool {
        v == 0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MaxPlusSemiring;

impl Semiring for MaxPlusSemiring {
    type Scalar = i64;

    fn zero() -> Self::Scalar {
        i64::MIN / 4
    }

    fn one() -> Self::Scalar {
        0
    }

    fn add(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar {
        a.max(b)
    }

    fn mul(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar {
        if a <= Self::zero() || b <= Self::zero() {
            Self::zero()
        } else {
            a.saturating_add(b)
        }
    }

    fn from_weight_q16(w: u16) -> Self::Scalar {
        i64::from(w)
    }

    fn is_zero(v: Self::Scalar) -> bool {
        v <= Self::zero()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MinPlusSemiring;

impl Semiring for MinPlusSemiring {
    type Scalar = u32;

    fn zero() -> Self::Scalar {
        u32::MAX
    }

    fn one() -> Self::Scalar {
        0
    }

    fn add(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar {
        a.min(b)
    }

    fn mul(a: Self::Scalar, b: Self::Scalar) -> Self::Scalar {
        if a == u32::MAX || b == u32::MAX {
            u32::MAX
        } else {
            a.saturating_add(b)
        }
    }

    fn from_weight_q16(w: u16) -> Self::Scalar {
        65536u32.saturating_sub(u32::from(w))
    }

    fn is_zero(v: Self::Scalar) -> bool {
        v == u32::MAX
    }
}

#[derive(Clone, Debug)]
pub struct GraphBlasScratch<T> {
    acc: Vec<T>,
    marks: Vec<u32>,
    touched: Vec<u32>,
    frontier_a: Vec<(u32, T)>,
    frontier_b: Vec<(u32, T)>,
    generation: u32,
}

impl<T: Copy> GraphBlasScratch<T> {
    pub fn with_capacity(num_nodes: usize, zero: T) -> Self {
        Self {
            acc: vec![zero; num_nodes],
            marks: vec![0; num_nodes],
            touched: Vec::with_capacity(num_nodes),
            frontier_a: Vec::with_capacity(num_nodes),
            frontier_b: Vec::with_capacity(num_nodes),
            generation: 0,
        }
    }

    pub fn capacities(&self) -> (usize, usize, usize, usize, usize) {
        (
            self.acc.capacity(),
            self.marks.capacity(),
            self.touched.capacity(),
            self.frontier_a.capacity(),
            self.frontier_b.capacity(),
        )
    }

    pub fn ensure_nodes(&mut self, num_nodes: usize, zero: T) {
        if self.acc.len() < num_nodes {
            self.acc.resize(num_nodes, zero);
        }
        if self.marks.len() < num_nodes {
            self.marks.resize(num_nodes, 0);
        }
        if self.touched.capacity() < num_nodes {
            self.touched
                .reserve(num_nodes.saturating_sub(self.touched.len()));
        }
        if self.frontier_a.capacity() < num_nodes {
            self.frontier_a
                .reserve(num_nodes.saturating_sub(self.frontier_a.len()));
        }
        if self.frontier_b.capacity() < num_nodes {
            self.frontier_b
                .reserve(num_nodes.saturating_sub(self.frontier_b.len()));
        }
    }
}

struct AccState<'a, T> {
    acc: &'a mut Vec<T>,
    marks: &'a mut Vec<u32>,
    touched: &'a mut Vec<u32>,
    generation: &'a mut u32,
}

impl<T: Copy> AccState<'_, T> {
    fn next_stamp(&mut self) -> u32 {
        if *self.generation == u32::MAX {
            self.marks.fill(0);
            *self.generation = 1;
        } else {
            *self.generation += 1;
        }
        *self.generation
    }

    fn accumulate_one<S: Semiring<Scalar = T>>(&mut self, node: u32, val: T, stamp: u32) {
        let idx = node as usize;
        if idx >= self.acc.len() {
            let new_len = idx.saturating_add(1);
            self.acc.resize(new_len, S::zero());
            self.marks.resize(new_len, 0);
        }
        if let (Some(mark_slot), Some(acc_slot)) = (self.marks.get_mut(idx), self.acc.get_mut(idx))
        {
            if *mark_slot != stamp {
                *mark_slot = stamp;
                *acc_slot = val;
                self.touched.push(node);
            } else {
                *acc_slot = S::add(*acc_slot, val);
            }
        }
    }

    fn drain_sorted<S: Semiring<Scalar = T>>(&self, out: &mut Vec<(u32, T)>) {
        out.clear();
        for &node in self.touched.iter() {
            if let Some(&val) = self.acc.get(node as usize)
                && !S::is_zero(val)
            {
                out.push((node, val));
            }
        }
        out.sort_unstable_by_key(|&(node_id, _)| node_id);
    }
}

fn spmv_step<S: Semiring>(
    csr: &HyperEdgeCsr,
    frontier: &[(u32, S::Scalar)],
    rel_filter: Option<u32>,
    state: &mut AccState<'_, S::Scalar>,
    out: &mut Vec<(u32, S::Scalar)>,
) {
    let stamp = state.next_stamp();
    state.touched.clear();

    for &(src, val) in frontier {
        if S::is_zero(val) {
            continue;
        }
        for edge in csr.neighbors(src) {
            if !edge.is_live() {
                continue;
            }
            if let Some(rel) = rel_filter
                && edge.rel != rel
            {
                continue;
            }
            let contrib = S::mul(val, S::from_weight_q16(edge.weight_q16));
            if S::is_zero(contrib) {
                continue;
            }
            state.accumulate_one::<S>(edge.dst, contrib, stamp);
        }
    }

    state.drain_sorted::<S>(out);
}

pub fn spmv_into<S: Semiring>(
    csr: &HyperEdgeCsr,
    frontier: &[(u32, S::Scalar)],
    rel_filter: Option<u32>,
    scratch: &mut GraphBlasScratch<S::Scalar>,
    out: &mut Vec<(u32, S::Scalar)>,
) -> EngineResult<()> {
    let mut state = AccState {
        acc: &mut scratch.acc,
        marks: &mut scratch.marks,
        touched: &mut scratch.touched,
        generation: &mut scratch.generation,
    };
    spmv_step::<S>(csr, frontier, rel_filter, &mut state, out);
    Ok(())
}

pub fn multi_hop_recall_into<S: Semiring>(
    csr: &HyperEdgeCsr,
    seeds: &[(u32, S::Scalar)],
    hops: usize,
    rel_filter: Option<u32>,
    scratch: &mut GraphBlasScratch<S::Scalar>,
    out: &mut Vec<(u32, S::Scalar)>,
) -> EngineResult<()> {
    let mut state = AccState {
        acc: &mut scratch.acc,
        marks: &mut scratch.marks,
        touched: &mut scratch.touched,
        generation: &mut scratch.generation,
    };

    let seed_stamp = state.next_stamp();
    state.touched.clear();
    for &(node, val) in seeds {
        if !S::is_zero(val) {
            state.accumulate_one::<S>(node, val, seed_stamp);
        }
    }
    state.drain_sorted::<S>(&mut scratch.frontier_a);

    out.clear();
    out.extend_from_slice(&scratch.frontier_a);

    for _ in 0..hops {
        if scratch.frontier_a.is_empty() {
            break;
        }
        spmv_step::<S>(
            csr,
            &scratch.frontier_a,
            rel_filter,
            &mut state,
            &mut scratch.frontier_b,
        );
        if scratch.frontier_b.is_empty() {
            break;
        }
        let merge_stamp = state.next_stamp();
        state.touched.clear();
        for &(node, val) in out.iter() {
            if !S::is_zero(val) {
                state.accumulate_one::<S>(node, val, merge_stamp);
            }
        }
        for &(node, val) in scratch.frontier_b.iter() {
            if !S::is_zero(val) {
                state.accumulate_one::<S>(node, val, merge_stamp);
            }
        }
        state.drain_sorted::<S>(out);
        std::mem::swap(&mut scratch.frontier_a, &mut scratch.frontier_b);
    }

    Ok(())
}

pub fn top_k_in_place<T: Copy + PartialOrd>(scores: &mut Vec<(u32, T)>, k: usize) {
    scores.sort_unstable_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    scores.truncate(k);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify_q16_laws<S: Semiring<Scalar = u32>>() {
        assert_eq!(S::one(), Q16_ONE);
        assert_eq!(S::zero(), 0);
        assert_eq!(S::from_weight_q16(u16::MAX), Q16_ONE);
        assert_eq!(S::from_weight_q16(0), 0);
        for x in 0..=Q16_ONE {
            assert_eq!(S::mul(S::one(), x), x);
            assert_eq!(S::mul(x, S::one()), x);
            assert_eq!(S::mul(S::zero(), x), S::zero());
            assert_eq!(S::mul(x, S::zero()), S::zero());
        }
        let samples = [
            Q16_ONE + 1,
            Q16_ONE * 17 + 123,
            1_000_000,
            u32::MAX / 2,
            u32::MAX - 1,
            u32::MAX,
        ];
        for x in samples {
            assert_eq!(S::mul(S::one(), x), x);
            assert_eq!(S::mul(x, S::one()), x);
            assert_eq!(S::mul(S::zero(), x), S::zero());
            assert_eq!(S::mul(x, S::zero()), S::zero());
        }
    }

    #[test]
    fn q16_semirings_satisfy_exact_identity_and_annihilation() {
        verify_q16_laws::<PlusTimesQ16Semiring>();
        verify_q16_laws::<MaxTimesQ16Semiring>();
        assert_eq!(PlusTimesQ16Semiring::mul(32_768, 32_768), 16_384);
        assert_eq!(MaxTimesQ16Semiring::mul(u32::MAX, u32::MAX), u32::MAX);
    }
}
