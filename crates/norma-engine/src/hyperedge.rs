use crate::error::{EngineError, EngineResult};
use crate::format::{RECORD_ALIGN, align_up, pad_to_align, read_u16_le, read_u32_le};

#[path = "hyperedge_double.rs"]
mod double;

pub use double::{DoubleCsrHypergraph, HyperedgeSpec, HypergraphMeta};

pub const EDGE_FLAG_LIVE: u16 = 1 << 0;
pub const EDGE_FLAG_TOMBSTONED: u16 = 1 << 1;
pub const EDGE_FLAG_PINNED: u16 = 1 << 2;

const HEADER_SIZE: usize = 16;
const RECORD_SIZE: usize = 16;

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HyperEdgeRecord {
    pub src: u32,
    pub rel: u32,
    pub dst: u32,
    pub weight_q16: u16,
    pub flags: u16,
}

impl HyperEdgeRecord {
    pub const fn new(src: u32, rel: u32, dst: u32, weight_q16: u16, flags: u16) -> Self {
        Self {
            src,
            rel,
            dst,
            weight_q16,
            flags,
        }
    }

    pub const fn is_live(self) -> bool {
        (self.flags & EDGE_FLAG_LIVE) != 0 && (self.flags & EDGE_FLAG_TOMBSTONED) == 0
    }

    pub const fn is_tombstoned(self) -> bool {
        (self.flags & EDGE_FLAG_TOMBSTONED) != 0
    }

    pub fn encode_into(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.src.to_le_bytes());
        out.extend_from_slice(&self.rel.to_le_bytes());
        out.extend_from_slice(&self.dst.to_le_bytes());
        out.extend_from_slice(&self.weight_q16.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }

    pub fn decode_at(bytes: &[u8], offset: usize) -> EngineResult<Self> {
        let end = offset
            .checked_add(RECORD_SIZE)
            .ok_or(EngineError::CapacityOverflow("record offset"))?;
        if end > bytes.len() {
            return Err(EngineError::TruncatedInput {
                expected: end,
                actual: bytes.len(),
            });
        }
        let o4 = offset
            .checked_add(4)
            .ok_or(EngineError::CapacityOverflow("record o4"))?;
        let o8 = offset
            .checked_add(8)
            .ok_or(EngineError::CapacityOverflow("record o8"))?;
        let o12 = offset
            .checked_add(12)
            .ok_or(EngineError::CapacityOverflow("record o12"))?;
        let o14 = offset
            .checked_add(14)
            .ok_or(EngineError::CapacityOverflow("record o14"))?;
        let src = read_u32_le(bytes, offset)?;
        let rel = read_u32_le(bytes, o4)?;
        let dst = read_u32_le(bytes, o8)?;
        let weight_q16 = read_u16_le(bytes, o12)?;
        let flags = read_u16_le(bytes, o14)?;
        Ok(Self {
            src,
            rel,
            dst,
            weight_q16,
            flags,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HyperEdgeCsr {
    row_ptr: Vec<u32>,
    edges: Vec<HyperEdgeRecord>,
}

impl HyperEdgeCsr {
    pub fn empty() -> Self {
        Self {
            row_ptr: vec![0],
            edges: Vec::new(),
        }
    }

    pub fn from_edges(num_nodes: usize, raw_edges: &[HyperEdgeRecord]) -> EngineResult<Self> {
        let _ = u32::try_from(num_nodes).map_err(|_| EngineError::CapacityOverflow("num_nodes"))?;
        let row_ptr_len = num_nodes
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("row_ptr_len"))?;

        for edge in raw_edges {
            if (edge.src as usize) >= num_nodes {
                return Err(EngineError::OutOfBounds {
                    index: edge.src as usize,
                    len: num_nodes,
                });
            }
            if (edge.dst as usize) >= num_nodes {
                return Err(EngineError::OutOfBounds {
                    index: edge.dst as usize,
                    len: num_nodes,
                });
            }
        }

        let mut sorted = raw_edges.to_vec();
        sorted.sort_unstable_by_key(|e| (e.src, e.rel, e.dst));

        let mut edges: Vec<HyperEdgeRecord> = Vec::with_capacity(sorted.len());
        for mut edge in sorted {
            if edge.is_tombstoned() {
                edge.flags = EDGE_FLAG_TOMBSTONED;
                edge.weight_q16 = 0;
            }
            let merged = match edges.last_mut() {
                Some(last)
                    if last.src == edge.src && last.rel == edge.rel && last.dst == edge.dst =>
                {
                    if last.is_tombstoned() || edge.is_tombstoned() {
                        last.flags = EDGE_FLAG_TOMBSTONED;
                        last.weight_q16 = 0;
                    } else {
                        last.flags |= edge.flags;
                        last.weight_q16 = last.weight_q16.max(edge.weight_q16);
                    }
                    true
                }
                _ => false,
            };
            if !merged {
                edges.push(edge);
            }
        }

        let _ =
            u32::try_from(edges.len()).map_err(|_| EngineError::CapacityOverflow("edge_count"))?;

        let mut row_ptr = Vec::with_capacity(row_ptr_len);
        let mut cursor: usize = 0;
        for node in 0..num_nodes {
            let ptr =
                u32::try_from(cursor).map_err(|_| EngineError::CapacityOverflow("row_ptr"))?;
            row_ptr.push(ptr);
            while let Some(edge) = edges.get(cursor) {
                if (edge.src as usize) == node {
                    cursor = cursor
                        .checked_add(1)
                        .ok_or(EngineError::CapacityOverflow("cursor"))?;
                } else {
                    break;
                }
            }
        }
        let final_ptr =
            u32::try_from(cursor).map_err(|_| EngineError::CapacityOverflow("row_ptr"))?;
        row_ptr.push(final_ptr);

        Ok(Self { row_ptr, edges })
    }

    pub fn compact(&self) -> EngineResult<Self> {
        Self::from_edges(self.num_nodes(), &self.edges)
    }

    pub fn num_nodes(&self) -> usize {
        self.row_ptr.len().saturating_sub(1)
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub fn all_edges(&self) -> &[HyperEdgeRecord] {
        &self.edges
    }

    pub fn neighbors(&self, src: u32) -> &[HyperEdgeRecord] {
        let idx = src as usize;
        let Some(next_idx) = idx.checked_add(1) else {
            return &[];
        };
        let Some(&start_u32) = self.row_ptr.get(idx) else {
            return &[];
        };
        let Some(&end_u32) = self.row_ptr.get(next_idx) else {
            return &[];
        };
        let start = start_u32 as usize;
        let end = end_u32 as usize;
        if start > end {
            return &[];
        }
        self.edges.get(start..end).unwrap_or(&[])
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let num_nodes = self.num_nodes();
        let num_nodes_u32 =
            u32::try_from(num_nodes).map_err(|_| EngineError::CapacityOverflow("num_nodes"))?;
        let edge_count_u32 = u32::try_from(self.edges.len())
            .map_err(|_| EngineError::CapacityOverflow("edge_count"))?;

        let row_ptr_len = num_nodes
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("row_ptr_len"))?;
        let row_ptr_bytes = row_ptr_len
            .checked_mul(4)
            .ok_or(EngineError::CapacityOverflow("row_ptr_bytes"))?;
        let edges_bytes = self
            .edges
            .len()
            .checked_mul(RECORD_SIZE)
            .ok_or(EngineError::CapacityOverflow("edges_bytes"))?;
        let capacity = HEADER_SIZE
            .saturating_add(row_ptr_bytes)
            .saturating_add(RECORD_ALIGN)
            .saturating_add(edges_bytes);

        let mut out = Vec::with_capacity(capacity);
        out.extend_from_slice(&num_nodes_u32.to_le_bytes());
        out.extend_from_slice(&edge_count_u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());

        if self.row_ptr.is_empty() {
            out.extend_from_slice(&0u32.to_le_bytes());
        } else {
            for &ptr in &self.row_ptr {
                out.extend_from_slice(&ptr.to_le_bytes());
            }
        }

        pad_to_align(&mut out, RECORD_ALIGN)?;

        for edge in &self.edges {
            edge.encode_into(&mut out);
        }

        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.len() < HEADER_SIZE {
            return Err(EngineError::TruncatedInput {
                expected: HEADER_SIZE,
                actual: bytes.len(),
            });
        }

        let num_nodes = read_u32_le(bytes, 0)? as usize;
        let edge_count = read_u32_le(bytes, 4)? as usize;

        let row_ptr_len = num_nodes
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("row_ptr_len"))?;
        let row_ptr_bytes = row_ptr_len
            .checked_mul(4)
            .ok_or(EngineError::CapacityOverflow("row_ptr_bytes"))?;
        let row_ptr_end = HEADER_SIZE
            .checked_add(row_ptr_bytes)
            .ok_or(EngineError::CapacityOverflow("row_ptr_end"))?;
        if row_ptr_end > bytes.len() {
            return Err(EngineError::TruncatedInput {
                expected: row_ptr_end,
                actual: bytes.len(),
            });
        }

        let mut row_ptr = Vec::with_capacity(row_ptr_len);
        let mut prev: u32 = 0;
        for i in 0..row_ptr_len {
            let offset = i
                .checked_mul(4)
                .and_then(|o| HEADER_SIZE.checked_add(o))
                .ok_or(EngineError::CapacityOverflow("row_ptr offset"))?;
            let ptr = read_u32_le(bytes, offset)?;
            if i == 0 && ptr != 0 {
                return Err(EngineError::Codec("non-zero initial row_ptr".to_owned()));
            }
            if ptr < prev || (ptr as usize) > edge_count {
                return Err(EngineError::Codec("non-monotonic row_ptr".to_owned()));
            }
            prev = ptr;
            row_ptr.push(ptr);
        }
        if (prev as usize) != edge_count {
            return Err(EngineError::Codec(
                "final row_ptr does not match edge_count".to_owned(),
            ));
        }

        let edges_offset = align_up(row_ptr_end, RECORD_ALIGN)?;
        let edges_bytes = edge_count
            .checked_mul(RECORD_SIZE)
            .ok_or(EngineError::CapacityOverflow("edges_bytes"))?;
        let total_end = edges_offset
            .checked_add(edges_bytes)
            .ok_or(EngineError::CapacityOverflow("total_end"))?;
        if total_end > bytes.len() {
            return Err(EngineError::TruncatedInput {
                expected: total_end,
                actual: bytes.len(),
            });
        }

        let mut edges = Vec::with_capacity(edge_count);
        for i in 0..edge_count {
            let offset = i
                .checked_mul(RECORD_SIZE)
                .and_then(|o| edges_offset.checked_add(o))
                .ok_or(EngineError::CapacityOverflow("edge offset"))?;
            let record = HyperEdgeRecord::decode_at(bytes, offset)?;
            if (record.src as usize) >= num_nodes {
                return Err(EngineError::OutOfBounds {
                    index: record.src as usize,
                    len: num_nodes,
                });
            }
            if (record.dst as usize) >= num_nodes {
                return Err(EngineError::OutOfBounds {
                    index: record.dst as usize,
                    len: num_nodes,
                });
            }
            edges.push(record);
        }

        Ok(Self { row_ptr, edges })
    }
}
