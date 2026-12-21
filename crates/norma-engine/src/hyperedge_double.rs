use crate::error::{EngineError, EngineResult};
use crate::format::{read_u16_le, read_u32_le};
use crate::hyperedge::{EDGE_FLAG_LIVE, EDGE_FLAG_TOMBSTONED, HyperEdgeRecord};

const DOUBLE_CSR_MAGIC: [u8; 4] = *b"DHGR";
const DOUBLE_CSR_VERSION: u16 = 1;
const META_RECORD_SIZE: usize = 24;
const ENCODE_HDR_LEN: usize = 20;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HypergraphMeta {
    pub hyperedge_id: u32,
    pub rel: u32,
    pub weight_q16: u16,
    pub flags: u16,
    pub scope_hash: u32,
    pub timestamp_ms: i64,
}

impl HypergraphMeta {
    pub const fn new(
        hyperedge_id: u32,
        rel: u32,
        weight_q16: u16,
        flags: u16,
        scope_hash: u32,
        timestamp_ms: i64,
    ) -> Self {
        Self {
            hyperedge_id,
            rel,
            weight_q16,
            flags,
            scope_hash,
            timestamp_ms,
        }
    }

    pub const fn is_live(self) -> bool {
        (self.flags & EDGE_FLAG_LIVE) != 0 && (self.flags & EDGE_FLAG_TOMBSTONED) == 0
    }

    pub const fn is_tombstoned(self) -> bool {
        (self.flags & EDGE_FLAG_TOMBSTONED) != 0
    }

    fn encode_into(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.hyperedge_id.to_le_bytes());
        out.extend_from_slice(&self.rel.to_le_bytes());
        out.extend_from_slice(&self.weight_q16.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.scope_hash.to_le_bytes());
        out.extend_from_slice(&self.timestamp_ms.to_le_bytes());
    }

    fn decode_at(bytes: &[u8], offset: usize) -> EngineResult<Self> {
        let end = offset
            .checked_add(META_RECORD_SIZE)
            .ok_or(EngineError::CapacityOverflow("meta offset"))?;
        if end > bytes.len() {
            return Err(EngineError::TruncatedInput {
                expected: end,
                actual: bytes.len(),
            });
        }
        let hyperedge_id = read_u32_le(bytes, offset)?;
        let rel = read_u32_le(bytes, offset + 4)?;
        let weight_q16 = read_u16_le(bytes, offset + 8)?;
        let flags = read_u16_le(bytes, offset + 10)?;
        let scope_hash = read_u32_le(bytes, offset + 12)?;
        let ts_slice = bytes
            .get(offset + 16..offset + 24)
            .ok_or(EngineError::TruncatedInput {
                expected: offset + 24,
                actual: bytes.len(),
            })?;
        let ts_arr = <[u8; 8]>::try_from(ts_slice).map_err(|_| EngineError::TruncatedInput {
            expected: offset + 24,
            actual: bytes.len(),
        })?;
        Ok(Self {
            hyperedge_id,
            rel,
            weight_q16,
            flags,
            scope_hash,
            timestamp_ms: i64::from_le_bytes(ts_arr),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HyperedgeSpec<'a> {
    pub rel: u32,
    pub weight_q16: u16,
    pub flags: u16,
    pub scope_hash: u32,
    pub timestamp_ms: i64,
    pub members: &'a [(u32, u16)],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DoubleCsrHypergraph {
    pub v2e_ptr: Vec<u32>,
    pub v2e_edges: Vec<u32>,
    pub e2v_ptr: Vec<u32>,
    pub e2v_verts: Vec<u32>,
    pub e2v_roles: Vec<u16>,
    pub edge_meta: Vec<HypergraphMeta>,
    pub vertex_deg: Vec<u32>,
    pub edge_deg: Vec<u32>,
}

impl DoubleCsrHypergraph {
    pub fn empty(num_vertices: usize) -> EngineResult<Self> {
        let _ = u32::try_from(num_vertices)
            .map_err(|_| EngineError::CapacityOverflow("num_vertices"))?;
        let ptr_len = num_vertices
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("v2e_ptr_len"))?;
        Ok(Self {
            v2e_ptr: vec![0; ptr_len],
            v2e_edges: Vec::new(),
            e2v_ptr: vec![0],
            e2v_verts: Vec::new(),
            e2v_roles: Vec::new(),
            edge_meta: Vec::new(),
            vertex_deg: vec![0; num_vertices],
            edge_deg: Vec::new(),
        })
    }

    pub fn num_vertices(&self) -> usize {
        self.v2e_ptr.len().saturating_sub(1)
    }

    pub fn num_edges(&self) -> usize {
        self.edge_meta.len()
    }

    pub fn vertex_edges(&self, vertex: u32) -> &[u32] {
        let idx = vertex as usize;
        let Some(next_idx) = idx.checked_add(1) else {
            return &[];
        };
        let Some(&start) = self.v2e_ptr.get(idx) else {
            return &[];
        };
        let Some(&end) = self.v2e_ptr.get(next_idx) else {
            return &[];
        };
        if start > end {
            return &[];
        }
        self.v2e_edges
            .get(start as usize..end as usize)
            .unwrap_or(&[])
    }

    pub fn edge_vertices(&self, hyperedge_id: u32) -> &[u32] {
        let idx = hyperedge_id as usize;
        let Some(next_idx) = idx.checked_add(1) else {
            return &[];
        };
        let Some(&start) = self.e2v_ptr.get(idx) else {
            return &[];
        };
        let Some(&end) = self.e2v_ptr.get(next_idx) else {
            return &[];
        };
        if start > end {
            return &[];
        }
        self.e2v_verts
            .get(start as usize..end as usize)
            .unwrap_or(&[])
    }

    pub fn edge_roles(&self, hyperedge_id: u32) -> &[u16] {
        let idx = hyperedge_id as usize;
        let Some(next_idx) = idx.checked_add(1) else {
            return &[];
        };
        let Some(&start) = self.e2v_ptr.get(idx) else {
            return &[];
        };
        let Some(&end) = self.e2v_ptr.get(next_idx) else {
            return &[];
        };
        if start > end {
            return &[];
        }
        self.e2v_roles
            .get(start as usize..end as usize)
            .unwrap_or(&[])
    }

    pub fn from_binary_edges(num_vertices: usize, edges: &[HyperEdgeRecord]) -> EngineResult<Self> {
        let mut pairs = Vec::with_capacity(edges.len() * 2);
        let mut specs = Vec::with_capacity(edges.len());
        for e in edges {
            let start = pairs.len();
            pairs.push((e.src, 0u16));
            if e.dst != e.src {
                pairs.push((e.dst, 1u16));
            }
            specs.push((start, pairs.len(), e.rel, e.weight_q16, e.flags));
        }
        let mut owned_specs = Vec::with_capacity(specs.len());
        for (start, end, rel, weight_q16, flags) in specs {
            let members = pairs
                .get(start..end)
                .ok_or(EngineError::CapacityOverflow("binary edge slice"))?;
            owned_specs.push(HyperedgeSpec {
                rel,
                weight_q16,
                flags,
                scope_hash: 0,
                timestamp_ms: 0,
                members,
            });
        }
        Self::from_hyperedges(num_vertices, &owned_specs)
    }

    pub fn from_hyperedges(
        num_vertices: usize,
        raw_edges: &[HyperedgeSpec<'_>],
    ) -> EngineResult<Self> {
        let _ = u32::try_from(num_vertices)
            .map_err(|_| EngineError::CapacityOverflow("num_vertices"))?;
        let _ = u32::try_from(raw_edges.len())
            .map_err(|_| EngineError::CapacityOverflow("num_edges"))?;

        let total_incidences: usize = raw_edges.iter().map(|e| e.members.len()).sum();
        let _ = u32::try_from(total_incidences)
            .map_err(|_| EngineError::CapacityOverflow("total_incidences"))?;

        let mut e2v_ptr = Vec::with_capacity(raw_edges.len().saturating_add(1));
        e2v_ptr.push(0);
        let mut e2v_verts = Vec::with_capacity(total_incidences);
        let mut e2v_roles = Vec::with_capacity(total_incidences);
        let mut edge_meta = Vec::with_capacity(raw_edges.len());
        let mut edge_deg = Vec::with_capacity(raw_edges.len());

        for (edge_idx, spec) in raw_edges.iter().enumerate() {
            let eid = u32::try_from(edge_idx)
                .map_err(|_| EngineError::CapacityOverflow("hyperedge_id"))?;
            let tombstoned = (spec.flags & EDGE_FLAG_TOMBSTONED) != 0;
            let flags = if tombstoned {
                EDGE_FLAG_TOMBSTONED
            } else {
                spec.flags
            };
            let weight_q16 = if tombstoned { 0 } else { spec.weight_q16 };
            let meta = HypergraphMeta::new(
                eid,
                spec.rel,
                weight_q16,
                flags,
                spec.scope_hash,
                spec.timestamp_ms,
            );

            for &(v, role) in spec.members {
                if (v as usize) >= num_vertices {
                    return Err(EngineError::OutOfBounds {
                        index: v as usize,
                        len: num_vertices,
                    });
                }
                e2v_verts.push(v);
                e2v_roles.push(role);
            }
            let ptr = u32::try_from(e2v_verts.len())
                .map_err(|_| EngineError::CapacityOverflow("e2v_ptr"))?;
            e2v_ptr.push(ptr);
            let deg = if meta.is_live() {
                u32::try_from(spec.members.len())
                    .map_err(|_| EngineError::CapacityOverflow("edge_deg"))?
            } else {
                0
            };
            edge_deg.push(deg);
            edge_meta.push(meta);
        }

        Self::build_v2e(
            num_vertices,
            e2v_ptr,
            e2v_verts,
            e2v_roles,
            edge_meta,
            edge_deg,
        )
    }

    fn build_v2e(
        num_vertices: usize,
        e2v_ptr: Vec<u32>,
        e2v_verts: Vec<u32>,
        e2v_roles: Vec<u16>,
        edge_meta: Vec<HypergraphMeta>,
        edge_deg: Vec<u32>,
    ) -> EngineResult<Self> {
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(e2v_verts.len());
        let mut vertex_deg = vec![0u32; num_vertices];
        for eid_usize in 0..edge_meta.len() {
            let eid = u32::try_from(eid_usize)
                .map_err(|_| EngineError::CapacityOverflow("hyperedge_id"))?;
            let start = e2v_ptr.get(eid_usize).copied().unwrap_or(0) as usize;
            let end = e2v_ptr.get(eid_usize + 1).copied().unwrap_or(0) as usize;
            for &v in e2v_verts.get(start..end).unwrap_or(&[]) {
                pairs.push((v, eid));
            }
        }
        pairs.sort_unstable();
        pairs.dedup();

        for &(v, eid) in &pairs {
            if edge_meta.get(eid as usize).is_some_and(|m| m.is_live())
                && let Some(slot) = vertex_deg.get_mut(v as usize)
            {
                *slot = slot.saturating_add(1);
            }
        }

        let _ =
            u32::try_from(pairs.len()).map_err(|_| EngineError::CapacityOverflow("v2e_edges"))?;
        let v2e_ptr_len = num_vertices
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("v2e_ptr_len"))?;
        let mut v2e_ptr = Vec::with_capacity(v2e_ptr_len);
        let mut v2e_edges = Vec::with_capacity(pairs.len());
        let mut cursor = 0usize;
        for v in 0..num_vertices {
            let ptr =
                u32::try_from(cursor).map_err(|_| EngineError::CapacityOverflow("v2e_ptr"))?;
            v2e_ptr.push(ptr);
            while let Some(&(pv, pe)) = pairs.get(cursor) {
                if (pv as usize) == v {
                    v2e_edges.push(pe);
                    cursor = cursor.saturating_add(1);
                } else {
                    break;
                }
            }
        }
        let final_ptr =
            u32::try_from(cursor).map_err(|_| EngineError::CapacityOverflow("v2e_ptr"))?;
        v2e_ptr.push(final_ptr);

        Ok(Self {
            v2e_ptr,
            v2e_edges,
            e2v_ptr,
            e2v_verts,
            e2v_roles,
            edge_meta,
            vertex_deg,
            edge_deg,
        })
    }

    pub fn canonicalize(&self) -> EngineResult<Self> {
        let num_vertices = self.num_vertices();
        let mut norm_edges: Vec<(HypergraphMeta, Vec<(u32, u16)>)> =
            Vec::with_capacity(self.edge_meta.len());

        for (eid, &meta) in self.edge_meta.iter().enumerate() {
            let start = self.e2v_ptr.get(eid).copied().unwrap_or(0) as usize;
            let end = self.e2v_ptr.get(eid + 1).copied().unwrap_or(0) as usize;
            let verts = self.e2v_verts.get(start..end).unwrap_or(&[]);
            let roles = self.e2v_roles.get(start..end).unwrap_or(&[]);
            let mut members: Vec<(u32, u16)> =
                verts.iter().copied().zip(roles.iter().copied()).collect();
            members.sort_unstable();
            members.dedup();
            norm_edges.push((meta, members));
        }

        norm_edges.sort_unstable_by(|a, b| {
            a.0.rel
                .cmp(&b.0.rel)
                .then_with(|| a.0.scope_hash.cmp(&b.0.scope_hash))
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.0.timestamp_ms.cmp(&b.0.timestamp_ms))
                .then_with(|| a.0.flags.cmp(&b.0.flags))
                .then_with(|| a.0.weight_q16.cmp(&b.0.weight_q16))
        });

        let mut merged: Vec<(HypergraphMeta, Vec<(u32, u16)>)> =
            Vec::with_capacity(norm_edges.len());
        for (mut meta, members) in norm_edges {
            if meta.is_tombstoned() {
                meta.flags = EDGE_FLAG_TOMBSTONED;
                meta.weight_q16 = 0;
            }
            let did_merge = match merged.last_mut() {
                Some((last_meta, last_members))
                    if last_meta.rel == meta.rel
                        && last_meta.scope_hash == meta.scope_hash
                        && *last_members == members =>
                {
                    if last_meta.is_tombstoned() || meta.is_tombstoned() {
                        last_meta.flags = EDGE_FLAG_TOMBSTONED;
                        last_meta.weight_q16 = 0;
                    } else {
                        last_meta.flags |= meta.flags;
                        last_meta.weight_q16 = last_meta.weight_q16.max(meta.weight_q16);
                        last_meta.timestamp_ms = last_meta.timestamp_ms.max(meta.timestamp_ms);
                    }
                    true
                }
                _ => false,
            };
            if !did_merge {
                merged.push((meta, members));
            }
        }

        let specs: Vec<HyperedgeSpec<'_>> = merged
            .iter()
            .map(|(m, members)| HyperedgeSpec {
                rel: m.rel,
                weight_q16: m.weight_q16,
                flags: m.flags,
                scope_hash: m.scope_hash,
                timestamp_ms: m.timestamp_ms,
                members: members.as_slice(),
            })
            .collect();
        Self::from_hyperedges(num_vertices, &specs)
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let num_vertices = u32::try_from(self.num_vertices())
            .map_err(|_| EngineError::CapacityOverflow("num_vertices"))?;
        let num_edges = u32::try_from(self.num_edges())
            .map_err(|_| EngineError::CapacityOverflow("num_edges"))?;
        let total_inc = u32::try_from(self.e2v_verts.len())
            .map_err(|_| EngineError::CapacityOverflow("total_incidences"))?;

        let cap = ENCODE_HDR_LEN
            .saturating_add(self.e2v_ptr.len().saturating_mul(4))
            .saturating_add(self.e2v_verts.len().saturating_mul(6))
            .saturating_add(self.edge_meta.len().saturating_mul(META_RECORD_SIZE));
        let mut out = Vec::with_capacity(cap);
        out.extend_from_slice(&DOUBLE_CSR_MAGIC);
        out.extend_from_slice(&DOUBLE_CSR_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&num_vertices.to_le_bytes());
        out.extend_from_slice(&num_edges.to_le_bytes());
        out.extend_from_slice(&total_inc.to_le_bytes());

        for &ptr in &self.e2v_ptr {
            out.extend_from_slice(&ptr.to_le_bytes());
        }
        for &v in &self.e2v_verts {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &r in &self.e2v_roles {
            out.extend_from_slice(&r.to_le_bytes());
        }
        for meta in &self.edge_meta {
            meta.encode_into(&mut out);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.len() < ENCODE_HDR_LEN {
            return Err(EngineError::TruncatedInput {
                expected: ENCODE_HDR_LEN,
                actual: bytes.len(),
            });
        }
        let magic_slice = bytes.get(0..4).ok_or(EngineError::TruncatedInput {
            expected: 4,
            actual: bytes.len(),
        })?;
        let magic = <[u8; 4]>::try_from(magic_slice).map_err(|_| EngineError::TruncatedInput {
            expected: 4,
            actual: bytes.len(),
        })?;
        if magic != DOUBLE_CSR_MAGIC {
            return Err(EngineError::InvalidMagic(magic));
        }
        let ver = read_u16_le(bytes, 4)?;
        if ver != DOUBLE_CSR_VERSION {
            return Err(EngineError::UnsupportedVersion(ver));
        }
        let num_vertices = read_u32_le(bytes, 8)? as usize;
        let num_edges = read_u32_le(bytes, 12)? as usize;
        let total_inc = read_u32_le(bytes, 16)? as usize;

        let _ = num_vertices
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("v2e_ptr_len"))?;
        let e2v_ptr_len = num_edges
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("e2v_ptr_len"))?;
        let ptr_bytes = e2v_ptr_len
            .checked_mul(4)
            .ok_or(EngineError::CapacityOverflow("ptr_bytes"))?;
        let verts_bytes = total_inc
            .checked_mul(4)
            .ok_or(EngineError::CapacityOverflow("verts_bytes"))?;
        let roles_bytes = total_inc
            .checked_mul(2)
            .ok_or(EngineError::CapacityOverflow("roles_bytes"))?;
        let meta_bytes = num_edges
            .checked_mul(META_RECORD_SIZE)
            .ok_or(EngineError::CapacityOverflow("meta_bytes"))?;

        let expected_len = ENCODE_HDR_LEN
            .checked_add(ptr_bytes)
            .and_then(|n| n.checked_add(verts_bytes))
            .and_then(|n| n.checked_add(roles_bytes))
            .and_then(|n| n.checked_add(meta_bytes))
            .ok_or(EngineError::CapacityOverflow("double_csr len"))?;
        if bytes.len() < expected_len {
            return Err(EngineError::TruncatedInput {
                expected: expected_len,
                actual: bytes.len(),
            });
        }

        let mut off = ENCODE_HDR_LEN;
        let mut e2v_ptr = Vec::with_capacity(e2v_ptr_len);
        let mut prev_ptr = 0u32;
        for i in 0..e2v_ptr_len {
            let p = read_u32_le(bytes, off)?;
            if i == 0 && p != 0 {
                return Err(EngineError::Codec("non-zero initial e2v_ptr".to_owned()));
            }
            if p < prev_ptr || (p as usize) > total_inc {
                return Err(EngineError::Codec("non-monotonic e2v_ptr".to_owned()));
            }
            prev_ptr = p;
            e2v_ptr.push(p);
            off += 4;
        }
        if (prev_ptr as usize) != total_inc {
            return Err(EngineError::Codec("final e2v_ptr mismatch".to_owned()));
        }

        let mut e2v_verts = Vec::with_capacity(total_inc);
        for _ in 0..total_inc {
            let v = read_u32_le(bytes, off)?;
            if (v as usize) >= num_vertices {
                return Err(EngineError::OutOfBounds {
                    index: v as usize,
                    len: num_vertices,
                });
            }
            e2v_verts.push(v);
            off += 4;
        }

        let mut e2v_roles = Vec::with_capacity(total_inc);
        for _ in 0..total_inc {
            e2v_roles.push(read_u16_le(bytes, off)?);
            off += 2;
        }

        let mut edge_meta = Vec::with_capacity(num_edges);
        let mut edge_deg = Vec::with_capacity(num_edges);
        for eid in 0..num_edges {
            let meta = HypergraphMeta::decode_at(bytes, off)?;
            let start = e2v_ptr.get(eid).copied().unwrap_or(0);
            let end = e2v_ptr.get(eid + 1).copied().unwrap_or(0);
            let deg = if meta.is_live() {
                end.saturating_sub(start)
            } else {
                0
            };
            edge_deg.push(deg);
            edge_meta.push(meta);
            off += META_RECORD_SIZE;
        }

        Self::build_v2e(
            num_vertices,
            e2v_ptr,
            e2v_verts,
            e2v_roles,
            edge_meta,
            edge_deg,
        )
    }
}
