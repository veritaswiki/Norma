use std::collections::BTreeMap;
use std::fmt;
use std::io;

use fst::MapBuilder;

pub const NLX1_MAGIC: [u8; 4] = *b"NLX1";
pub const NLX1_VERSION: u16 = 1;
pub const NLX1_HEADER_SIZE: usize = 120;
pub const NO_GEO_PARENT: u32 = u32::MAX;

#[derive(Debug)]
pub enum Nlx1Error {
    Io(io::Error),
    InvalidMagic,
    UnsupportedVersion(u16),
    Truncated(&'static str),
    ChecksumMismatch,
    Fst(String),
    Overflow(&'static str),
}

impl fmt::Display for Nlx1Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "nlx1 io error: {e}"),
            Self::InvalidMagic => f.write_str("nlx1 invalid magic"),
            Self::UnsupportedVersion(v) => write!(f, "nlx1 unsupported version {v}"),
            Self::Truncated(sec) => write!(f, "nlx1 truncated section: {sec}"),
            Self::ChecksumMismatch => f.write_str("nlx1 blake3 checksum mismatch"),
            Self::Fst(e) => write!(f, "nlx1 fst error: {e}"),
            Self::Overflow(what) => write!(f, "nlx1 capacity overflow: {what}"),
        }
    }
}

impl std::error::Error for Nlx1Error {}

impl From<io::Error> for Nlx1Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SurfaceKind {
    Canonical = 0,
    Inflection = 1,
    Abbreviation = 2,
    GeoAlias = 3,
    Bilingual = 4,
}

impl SurfaceKind {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Inflection,
            2 => Self::Abbreviation,
            3 => Self::GeoAlias,
            4 => Self::Bilingual,
            _ => Self::Canonical,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelKind {
    Hypernym = 0,
    Hyponym = 1,
    Holonym = 2,
    Meronym = 3,
    Derivation = 4,
    Entailment = 5,
    DomainTopic = 6,
    Similar = 7,
}

impl RelKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Hypernym),
            1 => Some(Self::Hyponym),
            2 => Some(Self::Holonym),
            3 => Some(Self::Meronym),
            4 => Some(Self::Derivation),
            5 => Some(Self::Entailment),
            6 => Some(Self::DomainTopic),
            7 => Some(Self::Similar),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GeoLevel {
    Landmark = 0,
    City = 1,
    Admin1 = 2,
    Country = 3,
    Continent = 4,
}

impl GeoLevel {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::City,
            2 => Self::Admin1,
            3 => Self::Country,
            4 => Self::Continent,
            _ => Self::Landmark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nlx1Header {
    pub magic: [u8; 4],
    pub version: u16,
    pub flags: u16,
    pub lemma_fst_off: u64,
    pub lemma_fst_len: u64,
    pub lex_to_syn_off: u64,
    pub lex_to_syn_len: u64,
    pub syn_csr_off: u64,
    pub syn_csr_len: u64,
    pub syn_lemmas_off: u64,
    pub syn_lemmas_len: u64,
    pub geo_nodes_off: u64,
    pub geo_nodes_len: u64,
    pub blake3_payload: [u8; 32],
}

impl Nlx1Header {
    pub fn encode(&self) -> [u8; NLX1_HEADER_SIZE] {
        let mut out = [0u8; NLX1_HEADER_SIZE];
        let mut put = |range: std::ops::Range<usize>, src: &[u8]| {
            if let Some(dst) = out.get_mut(range) {
                dst.copy_from_slice(src);
            }
        };
        put(0..4, &self.magic);
        put(4..6, &self.version.to_le_bytes());
        put(6..8, &self.flags.to_le_bytes());
        put(8..16, &self.lemma_fst_off.to_le_bytes());
        put(16..24, &self.lemma_fst_len.to_le_bytes());
        put(24..32, &self.lex_to_syn_off.to_le_bytes());
        put(32..40, &self.lex_to_syn_len.to_le_bytes());
        put(40..48, &self.syn_csr_off.to_le_bytes());
        put(48..56, &self.syn_csr_len.to_le_bytes());
        put(56..64, &self.syn_lemmas_off.to_le_bytes());
        put(64..72, &self.syn_lemmas_len.to_le_bytes());
        put(72..80, &self.geo_nodes_off.to_le_bytes());
        put(80..88, &self.geo_nodes_len.to_le_bytes());
        put(88..120, &self.blake3_payload);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Nlx1Error> {
        if bytes.len() < NLX1_HEADER_SIZE {
            return Err(Nlx1Error::Truncated("header"));
        }
        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if magic != NLX1_MAGIC {
            return Err(Nlx1Error::InvalidMagic);
        }
        let version = read_u16_le(bytes, 4)?;
        if version != NLX1_VERSION {
            return Err(Nlx1Error::UnsupportedVersion(version));
        }
        let blake3_payload: [u8; 32] = bytes
            .get(88..120)
            .ok_or(Nlx1Error::Truncated("header"))?
            .try_into()
            .map_err(|_| Nlx1Error::Truncated("header"))?;
        Ok(Self {
            magic,
            version,
            flags: read_u16_le(bytes, 6)?,
            lemma_fst_off: read_u64_le(bytes, 8)?,
            lemma_fst_len: read_u64_le(bytes, 16)?,
            lex_to_syn_off: read_u64_le(bytes, 24)?,
            lex_to_syn_len: read_u64_le(bytes, 32)?,
            syn_csr_off: read_u64_le(bytes, 40)?,
            syn_csr_len: read_u64_le(bytes, 48)?,
            syn_lemmas_off: read_u64_le(bytes, 56)?,
            syn_lemmas_len: read_u64_le(bytes, 64)?,
            geo_nodes_off: read_u64_le(bytes, 72)?,
            geo_nodes_len: read_u64_le(bytes, 80)?,
            blake3_payload,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LexemeSynRef {
    pub syn_id: u32,
    pub pos_and_rank: u16,
    pub prior_q8: u16,
}

impl LexemeSynRef {
    #[inline]
    pub fn pos(self) -> u8 {
        (self.pos_and_rank >> 12) as u8
    }

    #[inline]
    pub fn rank(self) -> u16 {
        self.pos_and_rank & 0x0FFF
    }

    #[inline]
    pub fn pack_pos_rank(pos: u8, rank: u16) -> u16 {
        ((u16::from(pos) & 0x0F) << 12) | (rank & 0x0FFF)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SynsetEdge {
    pub target_syn: u32,
    pub rel_kind: u8,
    pub weight_q8: u8,
    pub depth_hint: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeoNode {
    pub lex_id: u32,
    pub parent_geo_id: u32,
    pub level: u8,
    pub country_iso2: [u8; 2],
    pub continent: u8,
}

#[inline]
pub fn pack_fst_value(lex_id: u32, kind: SurfaceKind) -> u64 {
    u64::from(lex_id) | (u64::from(kind as u8) << 32)
}

#[inline]
pub fn unpack_fst_value(val: u64) -> (u32, SurfaceKind) {
    (
        (val & 0xFFFF_FFFF) as u32,
        SurfaceKind::from_u8((val >> 32) as u8),
    )
}

#[inline]
pub(crate) fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, Nlx1Error> {
    let b = buf.get(off..off + 2).ok_or(Nlx1Error::Truncated("u16"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, Nlx1Error> {
    let b = buf.get(off..off + 4).ok_or(Nlx1Error::Truncated("u32"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
pub(crate) fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, Nlx1Error> {
    let b = buf.get(off..off + 8).ok_or(Nlx1Error::Truncated("u64"))?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[derive(Default)]
pub struct Nlx1Builder {
    lexeme_ids: BTreeMap<String, u32>,
    lexeme_names: Vec<String>,
    surface_map: BTreeMap<String, (u32, SurfaceKind)>,
    lex_to_syn: Vec<Vec<LexemeSynRef>>,
    syn_edges: Vec<Vec<SynsetEdge>>,
    syn_heads: Vec<Vec<u32>>,
    geo_nodes: Vec<GeoNode>,
}

impl Nlx1Builder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern_lexeme(&mut self, canonical: &str) -> u32 {
        let norm = normalize_key(canonical);
        if let Some(&id) = self.lexeme_ids.get(&norm) {
            return id;
        }
        let id = self.lexeme_names.len() as u32;
        self.lexeme_names.push(norm.clone());
        self.lex_to_syn.push(Vec::new());
        self.lexeme_ids.insert(norm.clone(), id);
        self.surface_map
            .entry(norm)
            .or_insert((id, SurfaceKind::Canonical));
        id
    }

    pub fn add_surface(&mut self, surface: &str, lex_id: u32, kind: SurfaceKind) {
        let norm = normalize_key(surface);
        if norm.is_empty() {
            return;
        }
        match self.surface_map.get(&norm).copied() {
            Some((_, existing))
                if existing == SurfaceKind::Canonical && kind != SurfaceKind::Canonical => {}
            _ => {
                self.surface_map.insert(norm, (lex_id, kind));
            }
        }
    }

    pub fn alloc_synset(&mut self, head_lex_ids: Vec<u32>) -> u32 {
        let id = self.syn_heads.len() as u32;
        self.syn_heads.push(head_lex_ids);
        self.syn_edges.push(Vec::new());
        id
    }

    pub fn add_lex_syn(&mut self, lex_id: u32, entry: LexemeSynRef) {
        if let Some(list) = self.lex_to_syn.get_mut(lex_id as usize) {
            list.push(entry);
        }
    }

    pub fn add_syn_edge(&mut self, src_syn: u32, edge: SynsetEdge) {
        if let Some(list) = self.syn_edges.get_mut(src_syn as usize) {
            list.push(edge);
        }
    }

    pub fn add_geo_node(&mut self, node: GeoNode) -> u32 {
        let id = self.geo_nodes.len() as u32;
        self.geo_nodes.push(node);
        id
    }

    pub fn geo_nodes_mut(&mut self) -> &mut [GeoNode] {
        &mut self.geo_nodes
    }

    pub fn lexeme_count(&self) -> usize {
        self.lexeme_names.len()
    }

    pub fn synset_count(&self) -> usize {
        self.syn_heads.len()
    }

    pub fn geo_count(&self) -> usize {
        self.geo_nodes.len()
    }

    pub fn surface_count(&self) -> usize {
        self.surface_map.len()
    }

    pub fn build_bytes(mut self) -> Result<Vec<u8>, Nlx1Error> {
        let mut fst_buf = Vec::new();
        {
            let mut mb =
                MapBuilder::new(&mut fst_buf).map_err(|e| Nlx1Error::Fst(e.to_string()))?;
            for (k, &(lex_id, kind)) in &self.surface_map {
                mb.insert(k.as_bytes(), pack_fst_value(lex_id, kind))
                    .map_err(|e| Nlx1Error::Fst(e.to_string()))?;
            }
            mb.finish().map_err(|e| Nlx1Error::Fst(e.to_string()))?;
        }

        let mut string_arena = Vec::new();
        let mut lex_spans: Vec<(u32, u16)> = Vec::with_capacity(self.lexeme_names.len());
        for name in &self.lexeme_names {
            let off = u32::try_from(string_arena.len())
                .map_err(|_| Nlx1Error::Overflow("string_arena"))?;
            let len = u16::try_from(name.len()).map_err(|_| Nlx1Error::Overflow("lexeme_len"))?;
            string_arena.extend_from_slice(name.as_bytes());
            lex_spans.push((off, len));
        }

        let mut lex_syn_sec = Vec::new();
        let num_lex = u32::try_from(self.lexeme_names.len())
            .map_err(|_| Nlx1Error::Overflow("num_lexemes"))?;
        let mut flat_lex_syn: Vec<LexemeSynRef> = Vec::new();
        let mut lex_offsets: Vec<u32> = Vec::with_capacity(self.lexeme_names.len() + 1);
        lex_offsets.push(0);
        for list in &mut self.lex_to_syn {
            list.sort_unstable_by_key(|r| (r.rank(), r.syn_id, r.pos_and_rank));
            list.dedup_by_key(|r| r.syn_id);
            flat_lex_syn.extend_from_slice(list);
            let off = u32::try_from(flat_lex_syn.len())
                .map_err(|_| Nlx1Error::Overflow("lex_syn_entries"))?;
            lex_offsets.push(off);
        }
        let num_lex_syn =
            u32::try_from(flat_lex_syn.len()).map_err(|_| Nlx1Error::Overflow("num_lex_syn"))?;
        lex_syn_sec.extend_from_slice(&num_lex.to_le_bytes());
        lex_syn_sec.extend_from_slice(&num_lex_syn.to_le_bytes());
        for off in &lex_offsets {
            lex_syn_sec.extend_from_slice(&off.to_le_bytes());
        }
        for r in &flat_lex_syn {
            lex_syn_sec.extend_from_slice(&r.syn_id.to_le_bytes());
            lex_syn_sec.extend_from_slice(&r.pos_and_rank.to_le_bytes());
            lex_syn_sec.extend_from_slice(&r.prior_q8.to_le_bytes());
        }
        for &(off, len) in &lex_spans {
            lex_syn_sec.extend_from_slice(&off.to_le_bytes());
            lex_syn_sec.extend_from_slice(&len.to_le_bytes());
            lex_syn_sec.extend_from_slice(&0u16.to_le_bytes());
        }

        let mut syn_csr_sec = Vec::new();
        let num_syn =
            u32::try_from(self.syn_edges.len()).map_err(|_| Nlx1Error::Overflow("num_synsets"))?;
        let mut flat_edges: Vec<SynsetEdge> = Vec::new();
        let mut syn_offsets: Vec<u32> = Vec::with_capacity(self.syn_edges.len() + 1);
        syn_offsets.push(0);
        for edges in &mut self.syn_edges {
            edges.sort_unstable_by_key(|e| {
                (e.rel_kind, e.target_syn, std::cmp::Reverse(e.weight_q8))
            });
            edges.dedup_by_key(|e| (e.rel_kind, e.target_syn));
            flat_edges.extend_from_slice(edges);
            let off =
                u32::try_from(flat_edges.len()).map_err(|_| Nlx1Error::Overflow("syn_edges"))?;
            syn_offsets.push(off);
        }
        let num_edges =
            u32::try_from(flat_edges.len()).map_err(|_| Nlx1Error::Overflow("num_edges"))?;
        syn_csr_sec.extend_from_slice(&num_syn.to_le_bytes());
        syn_csr_sec.extend_from_slice(&num_edges.to_le_bytes());
        for off in &syn_offsets {
            syn_csr_sec.extend_from_slice(&off.to_le_bytes());
        }
        for e in &flat_edges {
            syn_csr_sec.extend_from_slice(&e.target_syn.to_le_bytes());
            syn_csr_sec.push(e.rel_kind);
            syn_csr_sec.push(e.weight_q8);
            syn_csr_sec.extend_from_slice(&e.depth_hint.to_le_bytes());
        }

        let mut syn_lemmas_sec = Vec::new();
        let mut flat_heads: Vec<u32> = Vec::new();
        let mut head_offsets: Vec<u32> = Vec::with_capacity(self.syn_heads.len() + 1);
        head_offsets.push(0);
        for heads in &mut self.syn_heads {
            heads.sort_unstable();
            heads.dedup();
            flat_heads.extend_from_slice(heads);
            let off =
                u32::try_from(flat_heads.len()).map_err(|_| Nlx1Error::Overflow("syn_heads"))?;
            head_offsets.push(off);
        }
        let num_heads =
            u32::try_from(flat_heads.len()).map_err(|_| Nlx1Error::Overflow("num_heads"))?;
        let arena_len =
            u32::try_from(string_arena.len()).map_err(|_| Nlx1Error::Overflow("arena_len"))?;
        syn_lemmas_sec.extend_from_slice(&num_syn.to_le_bytes());
        syn_lemmas_sec.extend_from_slice(&num_heads.to_le_bytes());
        syn_lemmas_sec.extend_from_slice(&arena_len.to_le_bytes());
        for off in &head_offsets {
            syn_lemmas_sec.extend_from_slice(&off.to_le_bytes());
        }
        for h in &flat_heads {
            syn_lemmas_sec.extend_from_slice(&h.to_le_bytes());
        }
        syn_lemmas_sec.extend_from_slice(&string_arena);

        let mut geo_sec = Vec::new();
        let num_geo =
            u32::try_from(self.geo_nodes.len()).map_err(|_| Nlx1Error::Overflow("num_geo"))?;
        let mut lex_to_geo: Vec<(u32, u32)> = self
            .geo_nodes
            .iter()
            .enumerate()
            .map(|(gid, n)| (n.lex_id, gid as u32))
            .collect();
        lex_to_geo.sort_unstable_by_key(|&(lid, gid)| {
            let lvl = self.geo_nodes.get(gid as usize).map_or(0, |n| n.level);
            (lid, std::cmp::Reverse(lvl), gid)
        });
        lex_to_geo.dedup_by_key(|x| x.0);
        let num_l2g =
            u32::try_from(lex_to_geo.len()).map_err(|_| Nlx1Error::Overflow("num_lex_to_geo"))?;
        geo_sec.extend_from_slice(&num_geo.to_le_bytes());
        geo_sec.extend_from_slice(&num_l2g.to_le_bytes());
        for g in &self.geo_nodes {
            geo_sec.extend_from_slice(&g.lex_id.to_le_bytes());
            geo_sec.extend_from_slice(&g.parent_geo_id.to_le_bytes());
            geo_sec.push(g.level);
            geo_sec.push(g.country_iso2[0]);
            geo_sec.push(g.country_iso2[1]);
            geo_sec.push(g.continent);
        }
        for &(lid, gid) in &lex_to_geo {
            geo_sec.extend_from_slice(&lid.to_le_bytes());
            geo_sec.extend_from_slice(&gid.to_le_bytes());
        }

        let mut payload = Vec::with_capacity(
            fst_buf.len()
                + lex_syn_sec.len()
                + syn_csr_sec.len()
                + syn_lemmas_sec.len()
                + geo_sec.len()
                + 64,
        );
        let lemma_fst_off = (NLX1_HEADER_SIZE + payload.len()) as u64;
        let lemma_fst_len = fst_buf.len() as u64;
        payload.extend_from_slice(&fst_buf);
        pad8(&mut payload);

        let lex_to_syn_off = (NLX1_HEADER_SIZE + payload.len()) as u64;
        let lex_to_syn_len = lex_syn_sec.len() as u64;
        payload.extend_from_slice(&lex_syn_sec);
        pad8(&mut payload);

        let syn_csr_off = (NLX1_HEADER_SIZE + payload.len()) as u64;
        let syn_csr_len = syn_csr_sec.len() as u64;
        payload.extend_from_slice(&syn_csr_sec);
        pad8(&mut payload);

        let syn_lemmas_off = (NLX1_HEADER_SIZE + payload.len()) as u64;
        let syn_lemmas_len = syn_lemmas_sec.len() as u64;
        payload.extend_from_slice(&syn_lemmas_sec);
        pad8(&mut payload);

        let geo_nodes_off = (NLX1_HEADER_SIZE + payload.len()) as u64;
        let geo_nodes_len = geo_sec.len() as u64;
        payload.extend_from_slice(&geo_sec);

        let hash = blake3::hash(&payload);
        let header = Nlx1Header {
            magic: NLX1_MAGIC,
            version: NLX1_VERSION,
            flags: 0,
            lemma_fst_off,
            lemma_fst_len,
            lex_to_syn_off,
            lex_to_syn_len,
            syn_csr_off,
            syn_csr_len,
            syn_lemmas_off,
            syn_lemmas_len,
            geo_nodes_off,
            geo_nodes_len,
            blake3_payload: *hash.as_bytes(),
        };

        let mut out = Vec::with_capacity(NLX1_HEADER_SIZE + payload.len());
        out.extend_from_slice(&header.encode());
        out.extend_from_slice(&payload);
        Ok(out)
    }
}

fn pad8(buf: &mut Vec<u8>) {
    let rem = buf.len() & 7;
    if rem != 0 {
        buf.resize(buf.len() + (8 - rem), 0);
    }
}

pub fn normalize_key(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        } else if ch == '_' || ch == '-' || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if !ch.is_ascii() && ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}
