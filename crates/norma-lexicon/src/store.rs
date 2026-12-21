use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use fst::Map;
use norma_sys::{MmapAdvice, SealedMmapRo};

use crate::format::{
    GEO_NODE_BYTES, GeoNode, LEX_FLAG_PHRASE, LEX_RECORD_BYTES, LEX_TO_SYN_ENTRY_BYTES, LexRecord,
    LexSynEntry, LexiconError, NLX1_HEADER_BYTES, Nlx1Header, SYN_CSR_EDGE_BYTES, SynEdge,
    read_u32_le,
};

enum Nlx1Backing {
    Mmap(SealedMmapRo),
    Owned(Vec<u8>),
}

impl Nlx1Backing {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Mmap(m) => m.as_slice(),
            Self::Owned(v) => v.as_slice(),
        }
    }
}

pub struct Nlx1Lexicon {
    backing: Nlx1Backing,
    header: Nlx1Header,
    num_lexemes: u32,
    lex_str_arena_off: usize,
    num_lex_syn_entries: u32,
    num_synsets: u32,
    num_syn_edges: u32,
    syn_lemmas_offsets_off: usize,
    syn_lemmas_members_off: usize,
    num_syn_members: u32,
    num_geo_nodes: u32,
    phrase_ac: OnceLock<(AhoCorasick, Vec<u32>)>,
}

static GLOBAL_LEXICON: OnceLock<Option<Arc<Nlx1Lexicon>>> = OnceLock::new();

impl Nlx1Lexicon {
    pub fn open(path: &Path) -> Result<Self, LexiconError> {
        let mmap = SealedMmapRo::open(path, MmapAdvice::WillNeed)?;
        Self::from_backing(Nlx1Backing::Mmap(mmap))
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, LexiconError> {
        Self::from_backing(Nlx1Backing::Owned(bytes))
    }

    pub fn discover_default_path() -> Option<PathBuf> {
        if let Ok(env_path) = std::env::var("NORMA_LEXICON_PATH") {
            let trimmed = env_path.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        let mut candidates = Vec::with_capacity(5);
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            candidates.push(dir.join("norma_lexicon_v3.nlx"));
            candidates.push(dir.join("../assets/norma_lexicon_v3.nlx"));
            candidates.push(dir.join("../../assets/norma_lexicon_v3.nlx"));
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("assets/norma_lexicon_v3.nlx"));
            candidates.push(cwd.join("norma_lexicon_v3.nlx"));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    pub fn global() -> Option<&'static Arc<Nlx1Lexicon>> {
        GLOBAL_LEXICON
            .get_or_init(|| {
                let path = Self::discover_default_path()?;
                Self::open(&path).ok().map(Arc::new)
            })
            .as_ref()
    }

    fn from_backing(backing: Nlx1Backing) -> Result<Self, LexiconError> {
        let raw = backing.as_slice();
        let header = Nlx1Header::decode(raw)?;
        let payload = raw
            .get(NLX1_HEADER_BYTES..)
            .ok_or(LexiconError::Truncated("payload"))?;
        let computed = blake3::hash(payload);
        if computed.as_bytes() != &header.blake3_payload {
            return Err(LexiconError::ChecksumMismatch);
        }

        let fst_slice = section_slice(raw, header.lemma_fst_off, header.lemma_fst_len, "fst")?;
        Map::new(fst_slice).map_err(|e| LexiconError::Fst(e.to_string()))?;

        let lc = section_slice(
            raw,
            header.lex_canonical_off,
            header.lex_canonical_len,
            "lex_canonical",
        )?;
        if lc.len() < 8 {
            return Err(LexiconError::Truncated("lex_canonical header"));
        }
        let num_lexemes = read_u32_le(lc, 0);
        let lex_str_arena_off = read_u32_le(lc, 4) as usize;
        let expected_rec_end = 8usize
            .checked_add((num_lexemes as usize).saturating_mul(LEX_RECORD_BYTES))
            .ok_or(LexiconError::OutOfBounds("lex_canonical records"))?;
        if lex_str_arena_off < expected_rec_end || lex_str_arena_off > lc.len() {
            return Err(LexiconError::OutOfBounds("lex_canonical arena"));
        }

        let l2s = section_slice(
            raw,
            header.lex_to_syn_off,
            header.lex_to_syn_len,
            "lex_to_syn",
        )?;
        if l2s.len() < 8 {
            return Err(LexiconError::Truncated("lex_to_syn header"));
        }
        let l2s_lex = read_u32_le(l2s, 0);
        let num_lex_syn_entries = read_u32_le(l2s, 4);
        let l2s_need = 8usize
            .saturating_add((l2s_lex as usize + 1).saturating_mul(4))
            .saturating_add((num_lex_syn_entries as usize).saturating_mul(LEX_TO_SYN_ENTRY_BYTES));
        if l2s_lex != num_lexemes || l2s.len() < l2s_need {
            return Err(LexiconError::OutOfBounds("lex_to_syn"));
        }

        let sc = section_slice(raw, header.syn_csr_off, header.syn_csr_len, "syn_csr")?;
        if sc.len() < 8 {
            return Err(LexiconError::Truncated("syn_csr header"));
        }
        let num_synsets = read_u32_le(sc, 0);
        let num_syn_edges = read_u32_le(sc, 4);
        let sc_need = 8usize
            .saturating_add((num_synsets as usize + 1).saturating_mul(4))
            .saturating_add((num_syn_edges as usize).saturating_mul(SYN_CSR_EDGE_BYTES));
        if sc.len() < sc_need {
            return Err(LexiconError::OutOfBounds("syn_csr"));
        }

        let sl = section_slice(
            raw,
            header.syn_lemmas_off,
            header.syn_lemmas_len,
            "syn_lemmas",
        )?;
        if sl.len() < 8 {
            return Err(LexiconError::Truncated("syn_lemmas header"));
        }
        let sl_syn = read_u32_le(sl, 0);
        let num_syn_members = read_u32_le(sl, 4);
        let dom_aligned = ((sl_syn as usize) + 3) & !3;
        let syn_lemmas_offsets_off = 8usize.saturating_add(dom_aligned);
        let syn_lemmas_members_off =
            syn_lemmas_offsets_off.saturating_add((sl_syn as usize + 1).saturating_mul(4));
        let sl_need =
            syn_lemmas_members_off.saturating_add((num_syn_members as usize).saturating_mul(4));
        if sl_syn != num_synsets || sl.len() < sl_need {
            return Err(LexiconError::OutOfBounds("syn_lemmas"));
        }

        let gn = section_slice(
            raw,
            header.geo_nodes_off,
            header.geo_nodes_len,
            "geo_nodes",
        )?;
        if gn.len() < 8 {
            return Err(LexiconError::Truncated("geo_nodes header"));
        }
        let num_geo_nodes = read_u32_le(gn, 0);
        let gn_need = 8usize.saturating_add((num_geo_nodes as usize).saturating_mul(GEO_NODE_BYTES));
        if gn.len() < gn_need {
            return Err(LexiconError::OutOfBounds("geo_nodes"));
        }

        Ok(Self {
            backing,
            header,
            num_lexemes,
            lex_str_arena_off,
            num_lex_syn_entries,
            num_synsets,
            num_syn_edges,
            syn_lemmas_offsets_off,
            syn_lemmas_members_off,
            num_syn_members,
            num_geo_nodes,
            phrase_ac: OnceLock::new(),
        })
    }

    pub fn header(&self) -> &Nlx1Header {
        &self.header
    }

    pub fn num_lexemes(&self) -> u32 {
        self.num_lexemes
    }

    pub fn num_synsets(&self) -> u32 {
        self.num_synsets
    }

    pub fn num_geo_nodes(&self) -> u32 {
        self.num_geo_nodes
    }

    #[inline]
    pub(crate) fn fst_map(&self) -> Option<Map<&[u8]>> {
        let s = self.slice_at(self.header.lemma_fst_off, self.header.lemma_fst_len)?;
        Map::new(s).ok()
    }

    #[inline]
    fn slice_at(&self, off: u64, len: u64) -> Option<&[u8]> {
        let start = usize::try_from(off).ok()?;
        let end = start.checked_add(usize::try_from(len).ok()?)?;
        self.backing.as_slice().get(start..end)
    }

    #[inline]
    pub fn lex_record(&self, lex_id: u32) -> Option<LexRecord> {
        if lex_id >= self.num_lexemes {
            return None;
        }
        let lc = self.slice_at(self.header.lex_canonical_off, self.header.lex_canonical_len)?;
        let off = 8 + (lex_id as usize) * LEX_RECORD_BYTES;
        LexRecord::decode(lc.get(off..off + LEX_RECORD_BYTES)?)
    }

    #[inline]
    pub fn lex_str(&self, lex_id: u32) -> Option<&str> {
        let rec = self.lex_record(lex_id)?;
        let lc = self.slice_at(self.header.lex_canonical_off, self.header.lex_canonical_len)?;
        let start = self.lex_str_arena_off.checked_add(rec.str_off as usize)?;
        let end = start.checked_add(rec.str_len as usize)?;
        std::str::from_utf8(lc.get(start..end)?).ok()
    }

    #[inline]
    pub fn lex_synsets_count(&self, lex_id: u32) -> usize {
        if lex_id >= self.num_lexemes {
            return 0;
        }
        let Some(l2s) = self.slice_at(self.header.lex_to_syn_off, self.header.lex_to_syn_len)
        else {
            return 0;
        };
        let o0 = read_u32_le(l2s, 8 + (lex_id as usize) * 4);
        let o1 = read_u32_le(l2s, 8 + (lex_id as usize + 1) * 4);
        o1.saturating_sub(o0) as usize
    }

    pub fn for_each_lex_synset<F: FnMut(LexSynEntry)>(&self, lex_id: u32, mut f: F) {
        if lex_id >= self.num_lexemes {
            return;
        }
        let Some(l2s) = self.slice_at(self.header.lex_to_syn_off, self.header.lex_to_syn_len)
        else {
            return;
        };
        let o0 = read_u32_le(l2s, 8 + (lex_id as usize) * 4).min(self.num_lex_syn_entries);
        let o1 = read_u32_le(l2s, 8 + (lex_id as usize + 1) * 4).min(self.num_lex_syn_entries);
        let base = 8 + (self.num_lexemes as usize + 1) * 4;
        for idx in o0..o1 {
            let off = base + (idx as usize) * LEX_TO_SYN_ENTRY_BYTES;
            if let Some(chunk) = l2s.get(off..off + LEX_TO_SYN_ENTRY_BYTES)
                && let Some(entry) = LexSynEntry::decode(chunk)
            {
                f(entry);
            }
        }
    }

    pub fn for_each_syn_edge<F: FnMut(SynEdge)>(&self, syn_id: u32, mut f: F) {
        if syn_id >= self.num_synsets {
            return;
        }
        let Some(sc) = self.slice_at(self.header.syn_csr_off, self.header.syn_csr_len) else {
            return;
        };
        let o0 = read_u32_le(sc, 8 + (syn_id as usize) * 4).min(self.num_syn_edges);
        let o1 = read_u32_le(sc, 8 + (syn_id as usize + 1) * 4).min(self.num_syn_edges);
        let base = 8 + (self.num_synsets as usize + 1) * 4;
        for idx in o0..o1 {
            let off = base + (idx as usize) * SYN_CSR_EDGE_BYTES;
            if let Some(chunk) = sc.get(off..off + SYN_CSR_EDGE_BYTES)
                && let Some(edge) = SynEdge::decode(chunk)
            {
                f(edge);
            }
        }
    }

    #[inline]
    pub fn syn_domain(&self, syn_id: u32) -> u8 {
        if syn_id >= self.num_synsets {
            return 0;
        }
        self.slice_at(self.header.syn_lemmas_off, self.header.syn_lemmas_len)
            .and_then(|sl| sl.get(8 + syn_id as usize).copied())
            .unwrap_or(0)
    }

    pub fn for_each_syn_member<F: FnMut(u32)>(&self, syn_id: u32, mut f: F) {
        if syn_id >= self.num_synsets {
            return;
        }
        let Some(sl) = self.slice_at(self.header.syn_lemmas_off, self.header.syn_lemmas_len)
        else {
            return;
        };
        let o0 = read_u32_le(sl, self.syn_lemmas_offsets_off + (syn_id as usize) * 4)
            .min(self.num_syn_members);
        let o1 = read_u32_le(sl, self.syn_lemmas_offsets_off + (syn_id as usize + 1) * 4)
            .min(self.num_syn_members);
        for idx in o0..o1 {
            let off = self.syn_lemmas_members_off + (idx as usize) * 4;
            f(read_u32_le(sl, off));
        }
    }

    #[inline]
    pub fn geo_node(&self, geo_id: u32) -> Option<GeoNode> {
        if geo_id >= self.num_geo_nodes {
            return None;
        }
        let gn = self.slice_at(self.header.geo_nodes_off, self.header.geo_nodes_len)?;
        let off = 8 + (geo_id as usize) * GEO_NODE_BYTES;
        GeoNode::decode(gn.get(off..off + GEO_NODE_BYTES)?)
    }

    pub(crate) fn phrase_matcher(&self) -> &(AhoCorasick, Vec<u32>) {
        self.phrase_ac.get_or_init(|| {
            let mut patterns: Vec<&str> = Vec::new();
            let mut lex_ids: Vec<u32> = Vec::new();
            for lid in 0..self.num_lexemes {
                if let Some(rec) = self.lex_record(lid)
                    && (rec.flags & LEX_FLAG_PHRASE) != 0
                    && let Some(s) = self.lex_str(lid)
                    && s.len() >= 5
                {
                    patterns.push(s);
                    lex_ids.push(lid);
                }
            }
            let ac = AhoCorasickBuilder::new()
                .match_kind(MatchKind::LeftmostLongest)
                .ascii_case_insensitive(true)
                .build(&patterns)
                .unwrap_or_else(|_| {
                    AhoCorasickBuilder::new()
                        .build::<_, &[&str]>(&[])
                        .unwrap_or_else(|_| unreachable!())
                });
            (ac, lex_ids)
        })
    }
}

fn section_slice<'a>(
    raw: &'a [u8],
    off: u64,
    len: u64,
    name: &'static str,
) -> Result<&'a [u8], LexiconError> {
    let start = usize::try_from(off).map_err(|_| LexiconError::OutOfBounds(name))?;
    let l = usize::try_from(len).map_err(|_| LexiconError::OutOfBounds(name))?;
    let end = start
        .checked_add(l)
        .ok_or(LexiconError::OutOfBounds(name))?;
    raw.get(start..end)
        .ok_or(LexiconError::OutOfBounds(name))
}
