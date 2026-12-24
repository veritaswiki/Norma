use std::io;
use std::sync::Arc;

use norma_sys::mmap_ro::SealedMmapRo;
use norma_sys::simd::SimdKernels;
use norma_sys::slab::{AlignedSlab, AnonHugeSlab, SlabElem};

pub const THP_SLAB_THRESHOLD_BYTES: usize = 2 * 1024 * 1024;
pub const SLAB_ALIGN: usize = 64;
pub const SLAB_COL_COUNT: usize = 26;

pub const COL_FLAGS: usize = 0;
pub const COL_TIERS: usize = 1;
pub const COL_DOC_LENS: usize = 2;
pub const COL_ORIGIN_SEQS: usize = 3;
pub const COL_UPDATED_AT_MS: usize = 4;
pub const COL_SCOPE_HASHES: usize = 5;
pub const COL_SESSION_IDS: usize = 6;
pub const COL_SCOPE_IDS: usize = 7;
pub const COL_ANCHOR_DATES: usize = 8;
pub const COL_SUBJECT_SPANS: usize = 9;
pub const COL_CLAUSE_SPANS: usize = 10;
pub const COL_DOC_SUBJ_SPANS: usize = 11;
pub const COL_DOC_SUBJ_BUF: usize = 12;
pub const COL_ATOM_ID_SPANS: usize = 13;
pub const COL_SUBJ_KEYS: usize = 14;
pub const COL_SUBJ_PTR: usize = 15;
pub const COL_SUBJ_DOCS: usize = 16;
pub const COL_REDIRECT_KEYS: usize = 17;
pub const COL_REDIRECT_PTR: usize = 18;
pub const COL_REDIRECT_DOCS: usize = 19;
pub const COL_TRIG_KEYS: usize = 20;
pub const COL_TRIG_PTR: usize = 21;
pub const COL_TRIG_VALS: usize = 22;
pub const COL_TEXT_ARENA: usize = 23;
pub const COL_ATOM_ID_ARENA: usize = 24;
pub const COL_POSTINGS: usize = 25;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlabSliceMeta {
    pub offset: u32,
    pub byte_len: u32,
}

enum SlabBacking {
    Aligned(AlignedSlab),
    Huge(AnonHugeSlab),
    Mmap {
        map: Arc<SealedMmapRo>,
        offset: usize,
        len: usize,
    },
}

impl SlabBacking {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Aligned(a) => a.as_slice(),
            Self::Huge(h) => h.as_slice(),
            Self::Mmap { map, offset, len } => map
                .as_slice()
                .get(*offset..offset.saturating_add(*len))
                .unwrap_or(&[]),
        }
    }

    fn as_slice_at<T: SlabElem>(&self, byte_offset: usize, byte_len: usize) -> Option<&[T]> {
        match self {
            Self::Aligned(a) => a.as_slice_at(byte_offset, byte_len),
            Self::Huge(h) => h.as_slice_at(byte_offset, byte_len),
            Self::Mmap { map, offset, len } => {
                let end = byte_offset.checked_add(byte_len)?;
                if end > *len {
                    return None;
                }
                map.as_slice_at(offset.checked_add(byte_offset)?, byte_len)
            }
        }
    }

    fn is_huge(&self) -> bool {
        matches!(self, Self::Huge(_))
    }

    fn is_mmap(&self) -> bool {
        matches!(self, Self::Mmap { .. })
    }
}

pub struct SealedSoaSlab {
    backing: SlabBacking,
    doc_count: usize,
    cols: [SlabSliceMeta; SLAB_COL_COUNT],
}

impl std::fmt::Debug for SealedSoaSlab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedSoaSlab")
            .field("doc_count", &self.doc_count)
            .field("byte_len", &self.byte_len())
            .field("is_huge", &self.is_huge())
            .finish()
    }
}

#[inline]
const fn align64(n: usize) -> usize {
    (n + (SLAB_ALIGN - 1)) & !(SLAB_ALIGN - 1)
}

#[derive(Default)]
pub struct SlabBuildInput<'a> {
    pub doc_count: usize,
    pub flags: &'a [u16],
    pub tiers: &'a [u8],
    pub doc_lens: &'a [u16],
    pub origin_seqs: &'a [u64],
    pub updated_at_ms: &'a [i64],
    pub scope_hashes: &'a [u64],
    pub session_ids: &'a [u32],
    pub scope_ids: &'a [u16],
    pub anchor_dates: &'a [i32],
    pub subject_spans: &'a [(u32, u32)],
    pub clause_spans: &'a [(u32, u32)],
    pub doc_subj_spans: &'a [(u32, u32)],
    pub doc_subj_buf: &'a [u64],
    pub atom_id_spans: &'a [(u32, u32)],
    pub subj_keys: &'a [u64],
    pub subj_ptr: &'a [u32],
    pub subj_docs: &'a [u32],
    pub redirect_keys: &'a [u64],
    pub redirect_ptr: &'a [u32],
    pub redirect_docs: &'a [u32],
    pub trig_keys: &'a [u64],
    pub trig_ptr: &'a [u32],
    pub trig_vals: &'a [u32],
    pub text_arena: &'a [u8],
    pub atom_id_arena: &'a [u8],
    pub postings: &'a [u8],
}

impl SealedSoaSlab {
    pub fn build(inp: &SlabBuildInput<'_>) -> io::Result<Arc<Self>> {
        let sizes: [usize; SLAB_COL_COUNT] = [
            inp.flags.len().saturating_mul(2),
            inp.tiers.len(),
            inp.doc_lens.len().saturating_mul(2),
            inp.origin_seqs.len().saturating_mul(8),
            inp.updated_at_ms.len().saturating_mul(8),
            inp.scope_hashes.len().saturating_mul(8),
            inp.session_ids.len().saturating_mul(4),
            inp.scope_ids.len().saturating_mul(2),
            inp.anchor_dates.len().saturating_mul(4),
            inp.subject_spans.len().saturating_mul(8),
            inp.clause_spans.len().saturating_mul(8),
            inp.doc_subj_spans.len().saturating_mul(8),
            inp.doc_subj_buf.len().saturating_mul(8),
            inp.atom_id_spans.len().saturating_mul(8),
            inp.subj_keys.len().saturating_mul(8),
            inp.subj_ptr.len().saturating_mul(4),
            inp.subj_docs.len().saturating_mul(4),
            inp.redirect_keys.len().saturating_mul(8),
            inp.redirect_ptr.len().saturating_mul(4),
            inp.redirect_docs.len().saturating_mul(4),
            inp.trig_keys.len().saturating_mul(8),
            inp.trig_ptr.len().saturating_mul(4),
            inp.trig_vals.len().saturating_mul(4),
            inp.text_arena.len(),
            inp.atom_id_arena.len(),
            inp.postings.len(),
        ];

        let mut cols = [SlabSliceMeta::default(); SLAB_COL_COUNT];
        let mut cursor = 0usize;
        for i in 0..SLAB_COL_COUNT {
            let sz = sizes[i];
            let off = u32::try_from(cursor)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "slab offset overflow"))?;
            let bl = u32::try_from(sz)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "slab len overflow"))?;
            cols[i] = SlabSliceMeta {
                offset: off,
                byte_len: bl,
            };
            cursor = cursor.saturating_add(align64(sz));
        }

        let mut backing = if cursor >= THP_SLAB_THRESHOLD_BYTES {
            SlabBacking::Huge(AnonHugeSlab::new(cursor)?)
        } else {
            SlabBacking::Aligned(AlignedSlab::new(cursor)?)
        };

        {
            let dst = match &mut backing {
                SlabBacking::Aligned(a) => a.as_mut_slice(),
                SlabBacking::Huge(h) => h.as_mut_slice(),
                SlabBacking::Mmap { .. } => &mut [],
            };
            write_u16_col(dst, cols[COL_FLAGS], inp.flags);
            write_bytes_col(dst, cols[COL_TIERS], inp.tiers);
            write_u16_col(dst, cols[COL_DOC_LENS], inp.doc_lens);
            write_u64_col(dst, cols[COL_ORIGIN_SEQS], inp.origin_seqs);
            write_i64_col(dst, cols[COL_UPDATED_AT_MS], inp.updated_at_ms);
            write_u64_col(dst, cols[COL_SCOPE_HASHES], inp.scope_hashes);
            write_u32_col(dst, cols[COL_SESSION_IDS], inp.session_ids);
            write_u16_col(dst, cols[COL_SCOPE_IDS], inp.scope_ids);
            write_i32_col(dst, cols[COL_ANCHOR_DATES], inp.anchor_dates);
            write_span_col(dst, cols[COL_SUBJECT_SPANS], inp.subject_spans);
            write_span_col(dst, cols[COL_CLAUSE_SPANS], inp.clause_spans);
            write_span_col(dst, cols[COL_DOC_SUBJ_SPANS], inp.doc_subj_spans);
            write_u64_col(dst, cols[COL_DOC_SUBJ_BUF], inp.doc_subj_buf);
            write_span_col(dst, cols[COL_ATOM_ID_SPANS], inp.atom_id_spans);
            write_u64_col(dst, cols[COL_SUBJ_KEYS], inp.subj_keys);
            write_u32_col(dst, cols[COL_SUBJ_PTR], inp.subj_ptr);
            write_u32_col(dst, cols[COL_SUBJ_DOCS], inp.subj_docs);
            write_u64_col(dst, cols[COL_REDIRECT_KEYS], inp.redirect_keys);
            write_u32_col(dst, cols[COL_REDIRECT_PTR], inp.redirect_ptr);
            write_u32_col(dst, cols[COL_REDIRECT_DOCS], inp.redirect_docs);
            write_u64_col(dst, cols[COL_TRIG_KEYS], inp.trig_keys);
            write_u32_col(dst, cols[COL_TRIG_PTR], inp.trig_ptr);
            write_u32_col(dst, cols[COL_TRIG_VALS], inp.trig_vals);
            write_bytes_col(dst, cols[COL_TEXT_ARENA], inp.text_arena);
            write_bytes_col(dst, cols[COL_ATOM_ID_ARENA], inp.atom_id_arena);
            write_bytes_col(dst, cols[COL_POSTINGS], inp.postings);
        }

        Ok(Arc::new(Self {
            backing,
            doc_count: inp.doc_count,
            cols,
        }))
    }

    pub fn from_raw_layout(
        raw_bytes: &[u8],
        doc_count: usize,
        cols: [SlabSliceMeta; SLAB_COL_COUNT],
    ) -> io::Result<Arc<Self>> {
        let mut backing = if raw_bytes.len() >= THP_SLAB_THRESHOLD_BYTES {
            SlabBacking::Huge(AnonHugeSlab::new(raw_bytes.len())?)
        } else {
            SlabBacking::Aligned(AlignedSlab::new(raw_bytes.len())?)
        };
        let dst = match &mut backing {
            SlabBacking::Aligned(a) => a.as_mut_slice(),
            SlabBacking::Huge(h) => h.as_mut_slice(),
            SlabBacking::Mmap { .. } => &mut [],
        };
        if let Some(target) = dst.get_mut(..raw_bytes.len()) {
            target.copy_from_slice(raw_bytes);
        }
        Ok(Arc::new(Self {
            backing,
            doc_count,
            cols,
        }))
    }

    pub fn from_mmap_region(
        map: Arc<SealedMmapRo>,
        offset: usize,
        len: usize,
        doc_count: usize,
        cols: [SlabSliceMeta; SLAB_COL_COUNT],
    ) -> io::Result<Arc<Self>> {
        if !offset.is_multiple_of(SLAB_ALIGN) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mmap slab offset not 64B-aligned",
            ));
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "mmap slab overflow"))?;
        if end > map.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "mmap slab region out of bounds",
            ));
        }
        for meta in &cols {
            let col_end = (meta.offset as usize).saturating_add(meta.byte_len as usize);
            if col_end > len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "mmap slab column out of bounds",
                ));
            }
        }
        Ok(Arc::new(Self {
            backing: SlabBacking::Mmap { map, offset, len },
            doc_count,
            cols,
        }))
    }

    #[inline]
    pub fn is_huge(&self) -> bool {
        self.backing.is_huge()
    }

    #[inline]
    pub fn is_mmap(&self) -> bool {
        self.backing.is_mmap()
    }

    #[inline]
    pub fn byte_len(&self) -> usize {
        self.backing.as_slice().len()
    }

    #[inline]
    pub fn raw_bytes(&self) -> &[u8] {
        self.backing.as_slice()
    }

    #[inline]
    pub fn layout(&self) -> &[SlabSliceMeta; SLAB_COL_COUNT] {
        &self.cols
    }

    #[inline]
    pub fn doc_count(&self) -> usize {
        self.doc_count
    }

    #[inline]
    pub fn col_bytes(&self, col: usize) -> &[u8] {
        let Some(meta) = self.cols.get(col) else {
            return &[];
        };
        let start = meta.offset as usize;
        let end = start.saturating_add(meta.byte_len as usize);
        self.backing.as_slice().get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub fn col_slice<T: SlabElem>(&self, col: usize) -> &[T] {
        let Some(meta) = self.cols.get(col) else {
            return &[];
        };
        self.backing
            .as_slice_at::<T>(meta.offset as usize, meta.byte_len as usize)
            .unwrap_or(&[])
    }

    #[inline]
    pub fn flags_slice(&self) -> &[u16] {
        self.col_slice(COL_FLAGS)
    }

    #[inline]
    pub fn tiers_slice(&self) -> &[u8] {
        self.col_bytes(COL_TIERS)
    }

    #[inline]
    pub fn doc_lens_slice(&self) -> &[u16] {
        self.col_slice(COL_DOC_LENS)
    }

    #[inline]
    pub fn origin_seqs_slice(&self) -> &[u64] {
        self.col_slice(COL_ORIGIN_SEQS)
    }

    #[inline]
    pub fn updated_at_ms_slice(&self) -> &[i64] {
        self.col_slice(COL_UPDATED_AT_MS)
    }

    #[inline]
    pub fn scope_hashes_slice(&self) -> &[u64] {
        self.col_slice(COL_SCOPE_HASHES)
    }

    #[inline]
    pub fn session_ids_slice(&self) -> &[u32] {
        self.col_slice(COL_SESSION_IDS)
    }

    #[inline]
    pub fn anchor_dates_slice(&self) -> &[i32] {
        self.col_slice(COL_ANCHOR_DATES)
    }

    #[inline]
    pub fn doc_subj_spans_slice(&self) -> &[[u32; 2]] {
        self.col_slice(COL_DOC_SUBJ_SPANS)
    }

    #[inline]
    pub fn doc_subj_buf_slice(&self) -> &[u64] {
        self.col_slice(COL_DOC_SUBJ_BUF)
    }

    #[inline]
    pub fn subj_keys_slice(&self) -> &[u64] {
        self.col_slice(COL_SUBJ_KEYS)
    }

    #[inline]
    pub fn subj_ptr_slice(&self) -> &[u32] {
        self.col_slice(COL_SUBJ_PTR)
    }

    #[inline]
    pub fn subj_docs_slice(&self) -> &[u32] {
        self.col_slice(COL_SUBJ_DOCS)
    }

    #[inline]
    pub fn redirect_keys_slice(&self) -> &[u64] {
        self.col_slice(COL_REDIRECT_KEYS)
    }

    #[inline]
    pub fn redirect_ptr_slice(&self) -> &[u32] {
        self.col_slice(COL_REDIRECT_PTR)
    }

    #[inline]
    pub fn redirect_docs_slice(&self) -> &[u32] {
        self.col_slice(COL_REDIRECT_DOCS)
    }

    #[inline]
    pub fn trig_keys_slice(&self) -> &[u64] {
        self.col_slice(COL_TRIG_KEYS)
    }

    #[inline]
    pub fn trig_ptr_slice(&self) -> &[u32] {
        self.col_slice(COL_TRIG_PTR)
    }

    #[inline]
    pub fn trig_vals_slice(&self) -> &[u32] {
        self.col_slice(COL_TRIG_VALS)
    }

    #[inline]
    pub fn postings_slice(&self) -> &[u8] {
        self.col_bytes(COL_POSTINGS)
    }

    #[inline]
    pub fn get_u8(&self, col: usize, idx: usize) -> Option<u8> {
        self.col_bytes(col).get(idx).copied()
    }

    #[inline]
    pub fn get_u16(&self, col: usize, idx: usize) -> Option<u16> {
        self.col_slice::<u16>(col).get(idx).copied()
    }

    #[inline]
    pub fn get_u32(&self, col: usize, idx: usize) -> Option<u32> {
        self.col_slice::<u32>(col).get(idx).copied()
    }

    #[inline]
    pub fn get_i32(&self, col: usize, idx: usize) -> Option<i32> {
        self.col_slice::<i32>(col).get(idx).copied()
    }

    #[inline]
    pub fn get_u64(&self, col: usize, idx: usize) -> Option<u64> {
        self.col_slice::<u64>(col).get(idx).copied()
    }

    #[inline]
    pub fn get_i64(&self, col: usize, idx: usize) -> Option<i64> {
        self.col_slice::<i64>(col).get(idx).copied()
    }

    #[inline]
    pub fn get_span(&self, col: usize, idx: usize) -> Option<(u32, u32)> {
        self.col_slice::<[u32; 2]>(col)
            .get(idx)
            .map(|&[a, b]| (a, b))
    }

    #[inline]
    pub fn csr_slice_u64(
        &self,
        keys_col: usize,
        ptr_col: usize,
        vals_col: usize,
        key: u64,
    ) -> &[u32] {
        let keys = self.col_slice::<u64>(keys_col);
        let Ok(mid) = keys.binary_search(&key) else {
            return &[];
        };
        let ptrs = self.col_slice::<u32>(ptr_col);
        let start = ptrs.get(mid).copied().unwrap_or(0) as usize;
        let end = ptrs.get(mid + 1).copied().unwrap_or(start as u32) as usize;
        self.col_slice::<u32>(vals_col)
            .get(start..end)
            .unwrap_or(&[])
    }

    #[inline]
    pub fn csr_lookup_u64(
        &self,
        keys_col: usize,
        ptr_col: usize,
        vals_col: usize,
        key: u64,
        out: &mut Vec<u32>,
    ) {
        out.clear();
        out.extend_from_slice(self.csr_slice_u64(keys_col, ptr_col, vals_col, key));
    }

    #[inline]
    pub fn csr_two_hop_intersect(&self, key_a: u64, key_b: u64, out: &mut Vec<u32>) {
        let a = self.csr_slice_u64(COL_SUBJ_KEYS, COL_SUBJ_PTR, COL_SUBJ_DOCS, key_a);
        let b = self.csr_slice_u64(COL_SUBJ_KEYS, COL_SUBJ_PTR, COL_SUBJ_DOCS, key_b);
        SimdKernels::intersect_sorted_u32(a, b, out);
    }

    pub fn bm25_score_docs(
        &self,
        doc_ids: &[u32],
        tfs: &[u16],
        avg_doc_len_q8: u32,
        idf_q8: u32,
        q_w: u16,
        out: &mut [u32],
    ) {
        let n = doc_ids.len().min(tfs.len()).min(out.len());
        if n == 0 {
            return;
        }
        let dls = self.doc_lens_slice();
        let mut dl_buf = [0u16; 64];
        let mut off = 0usize;
        while off < n {
            let chunk = (n - off).min(64);
            for k in 0..chunk {
                dl_buf[k] = dls.get(doc_ids[off + k] as usize).copied().unwrap_or(0);
            }
            if let (Some(tf_chunk), Some(dl_chunk), Some(out_chunk)) = (
                tfs.get(off..off + chunk),
                dl_buf.get(..chunk),
                out.get_mut(off..off + chunk),
            ) {
                SimdKernels::bm25_score_batch_q16(
                    tf_chunk,
                    dl_chunk,
                    avg_doc_len_q8,
                    idf_q8,
                    q_w,
                    out_chunk,
                );
            }
            off += chunk;
        }
    }
}

fn write_bytes_col(dst: &mut [u8], meta: SlabSliceMeta, src: &[u8]) {
    let s = meta.offset as usize;
    let e = s + meta.byte_len as usize;
    if let Some(slot) = dst.get_mut(s..e) {
        let copy_len = slot.len().min(src.len());
        if let (Some(dst_part), Some(src_part)) = (slot.get_mut(..copy_len), src.get(..copy_len)) {
            dst_part.copy_from_slice(src_part);
        }
    }
}

fn write_u16_col(dst: &mut [u8], meta: SlabSliceMeta, src: &[u16]) {
    let s = meta.offset as usize;
    for (i, &v) in src.iter().enumerate() {
        let pos = s + i * 2;
        if let Some(slot) = dst.get_mut(pos..pos + 2) {
            slot.copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn write_u32_col(dst: &mut [u8], meta: SlabSliceMeta, src: &[u32]) {
    let s = meta.offset as usize;
    for (i, &v) in src.iter().enumerate() {
        let pos = s + i * 4;
        if let Some(slot) = dst.get_mut(pos..pos + 4) {
            slot.copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn write_i32_col(dst: &mut [u8], meta: SlabSliceMeta, src: &[i32]) {
    let s = meta.offset as usize;
    for (i, &v) in src.iter().enumerate() {
        let pos = s + i * 4;
        if let Some(slot) = dst.get_mut(pos..pos + 4) {
            slot.copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn write_u64_col(dst: &mut [u8], meta: SlabSliceMeta, src: &[u64]) {
    let s = meta.offset as usize;
    for (i, &v) in src.iter().enumerate() {
        let pos = s + i * 8;
        if let Some(slot) = dst.get_mut(pos..pos + 8) {
            slot.copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn write_i64_col(dst: &mut [u8], meta: SlabSliceMeta, src: &[i64]) {
    let s = meta.offset as usize;
    for (i, &v) in src.iter().enumerate() {
        let pos = s + i * 8;
        if let Some(slot) = dst.get_mut(pos..pos + 8) {
            slot.copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn write_span_col(dst: &mut [u8], meta: SlabSliceMeta, src: &[(u32, u32)]) {
    let s = meta.offset as usize;
    for (i, &(a, b)) in src.iter().enumerate() {
        let pos = s + i * 8;
        if let Some(slot) = dst.get_mut(pos..pos + 8) {
            if let Some(lo) = slot.get_mut(0..4) {
                lo.copy_from_slice(&a.to_le_bytes());
            }
            if let Some(hi) = slot.get_mut(4..8) {
                hi.copy_from_slice(&b.to_le_bytes());
            }
        }
    }
}
