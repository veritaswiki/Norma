use std::str;

use crate::error::{EngineError, EngineResult};
use crate::format::{RECORD_ALIGN, pad_to_align, read_u32_le};

const HEADER_LEN: usize = 16;
const EMPTY_SLOT: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymTable {
    arena: String,
    offsets: Vec<u32>,
    slots: Vec<u32>,
}

impl Default for SymTable {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> usize {
    let mut h = 0x517c_c1b7_2722_0a95u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    (h ^ (h >> 32)) as usize
}

impl SymTable {
    pub fn new() -> Self {
        Self {
            arena: String::new(),
            offsets: vec![0],
            slots: Vec::new(),
        }
    }

    #[inline]
    fn slice_at(&self, id: u32) -> &[u8] {
        let i = id as usize;
        let s = self.offsets.get(i).copied().unwrap_or(0) as usize;
        let e = self.offsets.get(i + 1).copied().unwrap_or(0) as usize;
        self.arena.as_bytes().get(s..e).unwrap_or(&[])
    }

    fn ensure_slot_capacity(&mut self) {
        let count = self.len();
        let cap = self.slots.len();
        if cap == 0 || (count + 1) * 10 >= cap * 7 {
            let new_cap = if cap == 0 {
                (count.saturating_mul(2)).max(16).next_power_of_two()
            } else {
                cap * 2
            };
            let mut new_slots = vec![EMPTY_SLOT; new_cap];
            let mask = new_cap - 1;
            for id in 0..count {
                let b = self.slice_at(id as u32);
                let mut pos = hash_bytes(b) & mask;
                while new_slots[pos] != EMPTY_SLOT {
                    pos = (pos + 1) & mask;
                }
                new_slots[pos] = id as u32;
            }
            self.slots = new_slots;
        }
    }

    pub fn intern(&mut self, s: &str) -> EngineResult<SymId> {
        let target = s.as_bytes();
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let mut pos = hash_bytes(target) & mask;
            loop {
                let slot = self.slots[pos];
                if slot == EMPTY_SLOT {
                    break;
                }
                if self.slice_at(slot) == target {
                    return Ok(SymId(slot));
                }
                pos = (pos + 1) & mask;
            }
        }
        let next_index = self.len();
        if next_index >= u32::MAX as usize {
            return Err(EngineError::CapacityOverflow("sym_table entries"));
        }
        let raw_id =
            u32::try_from(next_index).map_err(|_| EngineError::CapacityOverflow("sym_id"))?;
        if self.offsets.is_empty() {
            self.offsets.push(0);
        }
        let new_end = self
            .arena
            .len()
            .checked_add(target.len())
            .ok_or(EngineError::CapacityOverflow("sym arena"))?;
        let new_end_u32 =
            u32::try_from(new_end).map_err(|_| EngineError::CapacityOverflow("sym arena u32"))?;
        self.arena.push_str(s);
        self.offsets.push(new_end_u32);
        self.ensure_slot_capacity();
        let mask = self.slots.len() - 1;
        let mut pos = hash_bytes(target) & mask;
        while self.slots[pos] != EMPTY_SLOT {
            pos = (pos + 1) & mask;
        }
        self.slots[pos] = raw_id;
        Ok(SymId(raw_id))
    }

    pub fn get_id(&self, s: &str) -> Option<SymId> {
        if self.slots.is_empty() {
            return None;
        }
        let target = s.as_bytes();
        let mask = self.slots.len() - 1;
        let mut pos = hash_bytes(target) & mask;
        loop {
            let slot = self.slots[pos];
            if slot == EMPTY_SLOT {
                return None;
            }
            if self.slice_at(slot) == target {
                return Some(SymId(slot));
            }
            pos = (pos + 1) & mask;
        }
    }

    pub fn get_str(&self, id: SymId) -> Option<&str> {
        let i = usize::try_from(id.0).ok()?;
        let start = *self.offsets.get(i)? as usize;
        let end = *self.offsets.get(i + 1)? as usize;
        self.arena.get(start..end)
    }

    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = (SymId, &str)> {
        (0..self.len()).filter_map(move |idx| {
            let raw = u32::try_from(idx).ok()?;
            let id = SymId(raw);
            self.get_str(id).map(|s| (id, s))
        })
    }

    pub fn raw_bytes_len(&self) -> usize {
        self.arena.len()
    }

    pub fn shrink_to_fit(&mut self) {
        self.arena.shrink_to_fit();
        self.offsets.shrink_to_fit();
        self.slots.shrink_to_fit();
    }

    pub fn canonicalize(&self) -> EngineResult<(Self, Vec<SymId>)> {
        let count = self.len();
        let mut ordered: Vec<(usize, &str)> = Vec::with_capacity(count);
        for idx in 0..count {
            let s = self
                .get_str(SymId(idx as u32))
                .ok_or(EngineError::InvalidUtf8)?;
            ordered.push((idx, s));
        }
        ordered.sort_unstable_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(&b.0)));

        let cap = (count.saturating_mul(2)).max(16).next_power_of_two();
        let mut canonical = Self {
            arena: String::with_capacity(self.arena.len()),
            offsets: Vec::with_capacity(count + 1),
            slots: vec![EMPTY_SLOT; cap],
        };
        canonical.offsets.push(0);
        let mut remap = vec![SymId(0); count];
        let mask = cap - 1;

        for (new_idx, (old_idx, s)) in ordered.into_iter().enumerate() {
            let raw_new =
                u32::try_from(new_idx).map_err(|_| EngineError::CapacityOverflow("sym_id"))?;
            let new_id = SymId(raw_new);
            let b = s.as_bytes();
            canonical.arena.push_str(s);
            canonical.offsets.push(canonical.arena.len() as u32);
            let mut pos = hash_bytes(b) & mask;
            while canonical.slots[pos] != EMPTY_SLOT {
                pos = (pos + 1) & mask;
            }
            canonical.slots[pos] = raw_new;
            let slot = remap.get_mut(old_idx).ok_or(EngineError::OutOfBounds {
                index: old_idx,
                len: count,
            })?;
            *slot = new_id;
        }

        Ok((canonical, remap))
    }

    pub fn encode(&self) -> EngineResult<Vec<u8>> {
        let count_usize = self.len();
        if count_usize >= u32::MAX as usize {
            return Err(EngineError::CapacityOverflow("sym_table count"));
        }
        let count =
            u32::try_from(count_usize).map_err(|_| EngineError::CapacityOverflow("sym count"))?;
        let arena_len = u32::try_from(self.arena.len())
            .map_err(|_| EngineError::CapacityOverflow("sym arena u32"))?;
        let offsets_bytes = (count_usize + 1)
            .checked_mul(4)
            .ok_or(EngineError::CapacityOverflow("sym offset bytes"))?;
        let unpadded_len = HEADER_LEN
            .checked_add(offsets_bytes)
            .and_then(|v| v.checked_add(self.arena.len()))
            .ok_or(EngineError::CapacityOverflow("sym encoded len"))?;

        let mut out = Vec::with_capacity(unpadded_len.saturating_add(RECORD_ALIGN));
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&arena_len.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        if self.offsets.is_empty() {
            out.extend_from_slice(&0u32.to_le_bytes());
        } else {
            for &off in &self.offsets {
                out.extend_from_slice(&off.to_le_bytes());
            }
        }
        out.extend_from_slice(self.arena.as_bytes());
        pad_to_align(&mut out, RECORD_ALIGN)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.len() < HEADER_LEN {
            return Err(EngineError::TruncatedInput {
                expected: HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let count = read_u32_le(bytes, 0)?;
        let arena_len = read_u32_le(bytes, 4)?;
        let reserved_lo = read_u32_le(bytes, 8)?;
        let reserved_hi = read_u32_le(bytes, 12)?;
        if reserved_lo != 0 || reserved_hi != 0 {
            return Err(EngineError::Codec(
                "non-zero reserved bytes in symbol table header".to_owned(),
            ));
        }
        if count == u32::MAX {
            return Err(EngineError::CapacityOverflow("sym count"));
        }

        let count_usize =
            usize::try_from(count).map_err(|_| EngineError::CapacityOverflow("sym count"))?;
        let arena_len_usize =
            usize::try_from(arena_len).map_err(|_| EngineError::CapacityOverflow("sym arena"))?;
        let offsets_count = count_usize
            .checked_add(1)
            .ok_or(EngineError::CapacityOverflow("sym offsets"))?;
        let offsets_bytes = offsets_count
            .checked_mul(4)
            .ok_or(EngineError::CapacityOverflow("sym offset bytes"))?;
        let arena_start = HEADER_LEN
            .checked_add(offsets_bytes)
            .ok_or(EngineError::CapacityOverflow("sym arena start"))?;
        let arena_end = arena_start
            .checked_add(arena_len_usize)
            .ok_or(EngineError::CapacityOverflow("sym arena end"))?;

        let arena_slice = bytes
            .get(arena_start..arena_end)
            .ok_or(EngineError::TruncatedInput {
                expected: arena_end,
                actual: bytes.len(),
            })?;

        let mut offsets = Vec::with_capacity(offsets_count);
        let first_off = read_u32_le(bytes, HEADER_LEN)?;
        if first_off != 0 {
            return Err(EngineError::Codec(
                "initial symbol offset must be zero".to_owned(),
            ));
        }
        offsets.push(0);

        let cap = (count_usize.saturating_mul(2)).max(16).next_power_of_two();
        let mut slots = vec![EMPTY_SLOT; cap];
        let mask = cap - 1;
        let mut prev_offset = 0u32;

        let arena = str::from_utf8(arena_slice)
            .map_err(|_| EngineError::InvalidUtf8)?
            .to_owned();

        for i in 0..count_usize {
            let offset_pos = HEADER_LEN + (i + 1) * 4;
            let next_offset = read_u32_le(bytes, offset_pos)?;
            if next_offset < prev_offset || next_offset > arena_len {
                return Err(EngineError::Codec(
                    "non-monotonic or out-of-bounds symbol offset".to_owned(),
                ));
            }
            if !arena.is_char_boundary(next_offset as usize) {
                return Err(EngineError::InvalidUtf8);
            }
            let slice = arena_slice
                .get(prev_offset as usize..next_offset as usize)
                .ok_or(EngineError::OutOfBounds {
                    index: next_offset as usize,
                    len: arena_slice.len(),
                })?;
            let raw_id = u32::try_from(i).map_err(|_| EngineError::CapacityOverflow("sym id"))?;
            let mut pos = hash_bytes(slice) & mask;
            loop {
                let cur = slots[pos];
                if cur == EMPTY_SLOT {
                    slots[pos] = raw_id;
                    break;
                }
                let cs = offsets[cur as usize] as usize;
                let ce = offsets[cur as usize + 1] as usize;
                if arena_slice.get(cs..ce) == Some(slice) {
                    return Err(EngineError::Codec(
                        "duplicate symbol in encoded table".to_owned(),
                    ));
                }
                pos = (pos + 1) & mask;
            }
            offsets.push(next_offset);
            prev_offset = next_offset;
        }

        if prev_offset != arena_len {
            return Err(EngineError::Codec(
                "final symbol offset does not match arena length".to_owned(),
            ));
        }

        Ok(Self {
            arena,
            offsets,
            slots,
        })
    }
}
