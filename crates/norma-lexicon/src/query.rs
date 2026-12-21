use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use fst::Map;
use norma_sys::mmap_ro::{MmapAdvice, SealedMmapRo};

use crate::format::{
    GeoLevel, GeoNode, LexemeSynRef, NLX1_HEADER_SIZE, NO_GEO_PARENT, Nlx1Error, Nlx1Header,
    RelKind, SurfaceKind, SynsetEdge, read_u16_le, read_u32_le, unpack_fst_value,
};

const MAX_HYPONYM_EXPAND: usize = 24;

enum Backing {
    Mmap(SealedMmapRo),
    Owned(Vec<u8>),
}

impl Backing {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Mmap(m) => m.as_slice(),
            Self::Owned(v) => v.as_slice(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhTarget {
    Country,
    City,
    Region,
    Continent,
}

impl WhTarget {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Country => "zwhcountry",
            Self::City => "zwhcity",
            Self::Region => "zwhregion",
            Self::Continent => "zwhcontinent",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpansionTerm {
    pub term: String,
    pub weight_q8: u16,
    pub is_isa: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexTag {
    pub term: String,
    pub is_slot_canonical: bool,
    pub is_synonym: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LexemeLookup<'a> {
    pub lex_id: u32,
    pub canonical: &'a str,
    pub surface_kind: SurfaceKind,
}

struct SectionOffsets {
    num_lex: usize,
    lex_offsets_off: usize,
    lex_entries_off: usize,
    lex_spans_off: usize,
    num_syn: usize,
    syn_offsets_off: usize,
    syn_edges_off: usize,
    head_offsets_off: usize,
    head_lex_off: usize,
    string_arena_off: usize,
    string_arena_len: usize,
    num_geo: usize,
    num_l2g: usize,
    geo_nodes_arr_off: usize,
    l2g_arr_off: usize,
}

pub struct Nlx1Lexicon {
    backing: Backing,
    header: Nlx1Header,
    sec: SectionOffsets,
}

impl Nlx1Lexicon {
    pub fn open_mmap(path: &Path) -> Result<Self, Nlx1Error> {
        let map = SealedMmapRo::open(path, MmapAdvice::Random)?;
        Self::from_backing(Backing::Mmap(map), false)
    }

    pub fn open_mmap_verified(path: &Path) -> Result<Self, Nlx1Error> {
        let map = SealedMmapRo::open(path, MmapAdvice::Sequential)?;
        Self::from_backing(Backing::Mmap(map), true)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Nlx1Error> {
        Self::from_backing(Backing::Owned(bytes), true)
    }

    fn from_backing(backing: Backing, verify_checksum: bool) -> Result<Self, Nlx1Error> {
        let raw = backing.as_slice();
        let header = Nlx1Header::decode(raw)?;
        if verify_checksum {
            let payload = raw
                .get(NLX1_HEADER_SIZE..)
                .ok_or(Nlx1Error::Truncated("payload"))?;
            let computed = blake3::hash(payload);
            if computed.as_bytes() != &header.blake3_payload {
                return Err(Nlx1Error::ChecksumMismatch);
            }
        }

        let fst_slice = section_slice(raw, header.lemma_fst_off, header.lemma_fst_len, "fst")?;
        let _ = Map::new(fst_slice).map_err(|e| Nlx1Error::Fst(e.to_string()))?;

        let ls_off = header.lex_to_syn_off as usize;
        let ls = section_slice(
            raw,
            header.lex_to_syn_off,
            header.lex_to_syn_len,
            "lex_to_syn",
        )?;
        let num_lex = read_u32_le(ls, 0)? as usize;
        let num_lex_syn = read_u32_le(ls, 4)? as usize;
        let lex_offsets_off = ls_off + 8;
        let lex_entries_off = lex_offsets_off + (num_lex + 1) * 4;
        let lex_spans_off = lex_entries_off + num_lex_syn * 8;
        let ls_need = 8 + (num_lex + 1) * 4 + num_lex_syn * 8 + num_lex * 8;
        if ls.len() < ls_need {
            return Err(Nlx1Error::Truncated("lex_to_syn_body"));
        }

        let sc_off = header.syn_csr_off as usize;
        let sc = section_slice(raw, header.syn_csr_off, header.syn_csr_len, "syn_csr")?;
        let num_syn = read_u32_le(sc, 0)? as usize;
        let num_edges = read_u32_le(sc, 4)? as usize;
        let syn_offsets_off = sc_off + 8;
        let syn_edges_off = syn_offsets_off + (num_syn + 1) * 4;
        if sc.len() < 8 + (num_syn + 1) * 4 + num_edges * 8 {
            return Err(Nlx1Error::Truncated("syn_csr_body"));
        }

        let sl_off = header.syn_lemmas_off as usize;
        let sl = section_slice(
            raw,
            header.syn_lemmas_off,
            header.syn_lemmas_len,
            "syn_lemmas",
        )?;
        let sl_num_syn = read_u32_le(sl, 0)? as usize;
        let num_heads = read_u32_le(sl, 4)? as usize;
        let string_arena_len = read_u32_le(sl, 8)? as usize;
        if sl_num_syn != num_syn {
            return Err(Nlx1Error::Truncated("syn_lemmas_count"));
        }
        let head_offsets_off = sl_off + 12;
        let head_lex_off = head_offsets_off + (num_syn + 1) * 4;
        let string_arena_off = head_lex_off + num_heads * 4;
        if sl.len() < 12 + (num_syn + 1) * 4 + num_heads * 4 + string_arena_len {
            return Err(Nlx1Error::Truncated("syn_lemmas_body"));
        }

        let gn_off = header.geo_nodes_off as usize;
        let gn = section_slice(raw, header.geo_nodes_off, header.geo_nodes_len, "geo_nodes")?;
        let num_geo = read_u32_le(gn, 0)? as usize;
        let num_l2g = read_u32_le(gn, 4)? as usize;
        let geo_nodes_arr_off = gn_off + 8;
        let l2g_arr_off = geo_nodes_arr_off + num_geo * 12;
        if gn.len() < 8 + num_geo * 12 + num_l2g * 8 {
            return Err(Nlx1Error::Truncated("geo_nodes_body"));
        }

        Ok(Self {
            backing,
            header,
            sec: SectionOffsets {
                num_lex,
                lex_offsets_off,
                lex_entries_off,
                lex_spans_off,
                num_syn,
                syn_offsets_off,
                syn_edges_off,
                head_offsets_off,
                head_lex_off,
                string_arena_off,
                string_arena_len,
                num_geo,
                num_l2g,
                geo_nodes_arr_off,
                l2g_arr_off,
            },
        })
    }

    pub fn header(&self) -> Nlx1Header {
        self.header
    }

    pub fn lexeme_count(&self) -> usize {
        self.sec.num_lex
    }

    pub fn synset_count(&self) -> usize {
        self.sec.num_syn
    }

    pub fn geo_count(&self) -> usize {
        self.sec.num_geo
    }

    #[inline]
    fn raw(&self) -> &[u8] {
        self.backing.as_slice()
    }

    #[inline]
    fn fst_map(&self) -> Option<Map<&[u8]>> {
        let start = self.header.lemma_fst_off as usize;
        let end = start.checked_add(self.header.lemma_fst_len as usize)?;
        Map::new(self.raw().get(start..end)?).ok()
    }

    #[inline]
    pub fn canonical_str(&self, lex_id: u32) -> Option<&str> {
        let idx = lex_id as usize;
        if idx >= self.sec.num_lex {
            return None;
        }
        let raw = self.raw();
        let span_off = self.sec.lex_spans_off + idx * 8;
        let str_off = read_u32_le(raw, span_off).ok()? as usize;
        let str_len = read_u16_le(raw, span_off + 4).ok()? as usize;
        let end = str_off.checked_add(str_len)?;
        if end > self.sec.string_arena_len {
            return None;
        }
        let bytes =
            raw.get(self.sec.string_arena_off + str_off..self.sec.string_arena_off + end)?;
        std::str::from_utf8(bytes).ok()
    }

    #[inline]
    pub fn lookup_surface(&self, lower_surface: &str) -> Option<LexemeLookup<'_>> {
        let val = self.fst_map()?.get(lower_surface.as_bytes())?;
        let (lex_id, surface_kind) = unpack_fst_value(val);
        let canonical = self.canonical_str(lex_id)?;
        Some(LexemeLookup {
            lex_id,
            canonical,
            surface_kind,
        })
    }

    #[inline]
    pub fn lemmatize<'a>(&'a self, token: &'a str) -> Option<&'a str> {
        if token.bytes().all(|b| !b.is_ascii_uppercase()) {
            return self.lookup_surface(token).map(|l| l.canonical);
        }
        let lower = token.to_ascii_lowercase();
        self.lookup_surface(&lower).map(|l| l.canonical)
    }

    pub fn lexeme_synsets(&self, lex_id: u32, out: &mut Vec<LexemeSynRef>) {
        out.clear();
        let idx = lex_id as usize;
        if idx >= self.sec.num_lex {
            return;
        }
        let raw = self.raw();
        let Ok(s) = read_u32_le(raw, self.sec.lex_offsets_off + idx * 4) else {
            return;
        };
        let Ok(e) = read_u32_le(raw, self.sec.lex_offsets_off + (idx + 1) * 4) else {
            return;
        };
        for i in s as usize..e as usize {
            let off = self.sec.lex_entries_off + i * 8;
            if let (Ok(syn_id), Ok(pos_and_rank), Ok(prior_q8)) = (
                read_u32_le(raw, off),
                read_u16_le(raw, off + 4),
                read_u16_le(raw, off + 6),
            ) {
                out.push(LexemeSynRef {
                    syn_id,
                    pos_and_rank,
                    prior_q8,
                });
            }
        }
    }

    pub fn synset_edges(&self, syn_id: u32, out: &mut Vec<SynsetEdge>) {
        out.clear();
        let idx = syn_id as usize;
        if idx >= self.sec.num_syn {
            return;
        }
        let raw = self.raw();
        let Ok(s) = read_u32_le(raw, self.sec.syn_offsets_off + idx * 4) else {
            return;
        };
        let Ok(e) = read_u32_le(raw, self.sec.syn_offsets_off + (idx + 1) * 4) else {
            return;
        };
        for i in s as usize..e as usize {
            let off = self.sec.syn_edges_off + i * 8;
            let Some(chunk) = raw.get(off..off + 8) else {
                break;
            };
            let target_syn = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let rel_kind = chunk[4];
            let weight_q8 = chunk[5];
            let depth_hint = u16::from_le_bytes([chunk[6], chunk[7]]);
            out.push(SynsetEdge {
                target_syn,
                rel_kind,
                weight_q8,
                depth_hint,
            });
        }
    }

    pub fn synset_head_lexemes(&self, syn_id: u32, out: &mut Vec<u32>) {
        out.clear();
        let idx = syn_id as usize;
        if idx >= self.sec.num_syn {
            return;
        }
        let raw = self.raw();
        let Ok(s) = read_u32_le(raw, self.sec.head_offsets_off + idx * 4) else {
            return;
        };
        let Ok(e) = read_u32_le(raw, self.sec.head_offsets_off + (idx + 1) * 4) else {
            return;
        };
        for i in s as usize..e as usize {
            if let Ok(lid) = read_u32_le(raw, self.sec.head_lex_off + i * 4) {
                out.push(lid);
            }
        }
    }

    #[inline]
    pub fn geo_node(&self, geo_id: u32) -> Option<GeoNode> {
        let idx = geo_id as usize;
        if idx >= self.sec.num_geo {
            return None;
        }
        let off = self.sec.geo_nodes_arr_off + idx * 12;
        let b = self.raw().get(off..off + 12)?;
        Some(GeoNode {
            lex_id: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            parent_geo_id: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            level: b[8],
            country_iso2: [b[9], b[10]],
            continent: b[11],
        })
    }

    pub fn lookup_geo_by_lex_id(&self, lex_id: u32) -> Option<u32> {
        let raw = self.raw();
        let mut lo = 0usize;
        let mut hi = self.sec.num_l2g;
        while lo < hi {
            let mid = lo + ((hi - lo) >> 1);
            let off = self.sec.l2g_arr_off + mid * 8;
            let k = read_u32_le(raw, off).ok()?;
            if k < lex_id {
                lo = mid + 1;
            } else if k > lex_id {
                hi = mid;
            } else {
                return read_u32_le(raw, off + 4).ok();
            }
        }
        None
    }

    pub fn geo_ancestors(&self, lower_place: &str) -> Vec<(String, GeoLevel, [u8; 2])> {
        let Some(lk) = self.lookup_surface(lower_place) else {
            return Vec::new();
        };
        let Some(mut gid) = self.lookup_geo_by_lex_id(lk.lex_id) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(4);
        let mut hops = 0u8;
        while gid != NO_GEO_PARENT && hops < 8 {
            let Some(node) = self.geo_node(gid) else {
                break;
            };
            if let Some(name) = self.canonical_str(node.lex_id) {
                out.push((
                    name.to_owned(),
                    GeoLevel::from_u8(node.level),
                    node.country_iso2,
                ));
            }
            if node.parent_geo_id == gid {
                break;
            }
            gid = node.parent_geo_id;
            hops += 1;
        }
        out
    }

    #[inline]
    pub fn index_time_canonical_only(&self, lower_token: &str) -> Option<(&str, bool)> {
        let val = self.fst_map()?.get(lower_token.as_bytes())?;
        let (lex_id, surface_kind) = unpack_fst_value(val);
        let is_syn =
            surface_kind == SurfaceKind::Abbreviation || surface_kind == SurfaceKind::Bilingual;
        if !is_syn {
            return None;
        }
        let canonical = self.canonical_str(lex_id)?;
        if canonical == lower_token {
            return None;
        }
        Some((canonical, true))
    }

    pub fn index_time_tags(&self, lower_token: &str, allow_geo: bool, out: &mut Vec<IndexTag>) {
        let Some(val) = self.fst_map().and_then(|m| m.get(lower_token.as_bytes())) else {
            return;
        };
        let (lex_id, surface_kind) = unpack_fst_value(val);
        if surface_kind != SurfaceKind::Canonical
            && let Some(canonical) = self.canonical_str(lex_id)
            && canonical != lower_token
        {
            out.push(IndexTag {
                term: canonical.to_owned(),
                is_slot_canonical: false,
                is_synonym: surface_kind == SurfaceKind::Abbreviation
                    || surface_kind == SurfaceKind::Bilingual,
            });
        }
        if allow_geo && let Some(gid) = self.lookup_geo_by_lex_id(lex_id) {
            let mut cur = gid;
            let mut hops = 0u8;
            let mut tagged_country = false;
            let mut tagged_city = false;
            let mut tagged_region = false;
            while cur != NO_GEO_PARENT && hops < 6 {
                let Some(node) = self.geo_node(cur) else {
                    break;
                };
                let lvl = GeoLevel::from_u8(node.level);
                if cur != gid
                    && let Some(name) = self.canonical_str(node.lex_id)
                {
                    out.push(IndexTag {
                        term: name.to_owned(),
                        is_slot_canonical: false,
                        is_synonym: false,
                    });
                }
                match lvl {
                    GeoLevel::City if !tagged_city => {
                        tagged_city = true;
                        out.push(IndexTag {
                            term: WhTarget::City.tag().to_owned(),
                            is_slot_canonical: true,
                            is_synonym: false,
                        });
                    }
                    GeoLevel::Admin1 if !tagged_region => {
                        tagged_region = true;
                        out.push(IndexTag {
                            term: WhTarget::Region.tag().to_owned(),
                            is_slot_canonical: true,
                            is_synonym: false,
                        });
                    }
                    GeoLevel::Country if !tagged_country => {
                        tagged_country = true;
                        out.push(IndexTag {
                            term: WhTarget::Country.tag().to_owned(),
                            is_slot_canonical: true,
                            is_synonym: false,
                        });
                        if node.country_iso2[0].is_ascii_alphabetic()
                            && node.country_iso2[1].is_ascii_alphabetic()
                        {
                            let c0 = node.country_iso2[0].to_ascii_lowercase() as char;
                            let c1 = node.country_iso2[1].to_ascii_lowercase() as char;
                            out.push(IndexTag {
                                term: format!("zcountry{c0}{c1}"),
                                is_slot_canonical: false,
                                is_synonym: false,
                            });
                        }
                    }
                    GeoLevel::Continent => {
                        out.push(IndexTag {
                            term: WhTarget::Continent.tag().to_owned(),
                            is_slot_canonical: true,
                            is_synonym: false,
                        });
                    }
                    _ => {}
                }
                if node.parent_geo_id == cur {
                    break;
                }
                cur = node.parent_geo_id;
                hops += 1;
            }
        }
    }

    pub fn expand_query_sense_gated(
        &self,
        query_lower: &str,
        content_tokens: &[&str],
    ) -> Vec<ExpansionTerm> {
        let mut out: Vec<ExpansionTerm> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for &tok in content_tokens {
            seen.insert(tok.to_owned());
        }

        for wh in detect_wh_targets(query_lower) {
            let tag = wh.tag().to_owned();
            if seen.insert(tag.clone()) {
                out.push(ExpansionTerm {
                    term: tag,
                    weight_q8: 224,
                    is_isa: false,
                });
            }
        }

        let mut token_syns: Vec<(u32, SurfaceKind, String, Vec<LexemeSynRef>)> =
            Vec::with_capacity(content_tokens.len());
        let mut edge_buf = Vec::with_capacity(16);
        let mut head_buf = Vec::with_capacity(8);

        for &tok in content_tokens {
            if tok.len() < 2 {
                continue;
            }
            if let Some(lk) = self.lookup_surface(tok) {
                let mut syns = Vec::with_capacity(6);
                self.lexeme_synsets(lk.lex_id, &mut syns);
                token_syns.push((lk.lex_id, lk.surface_kind, lk.canonical.to_owned(), syns));
            }
        }

        for (idx, (lex_id, skind, canonical, syns)) in token_syns.iter().enumerate() {
            if seen.insert(canonical.clone()) {
                let w = match skind {
                    SurfaceKind::Abbreviation
                    | SurfaceKind::Inflection
                    | SurfaceKind::Bilingual => 243,
                    _ => 224,
                };
                out.push(ExpansionTerm {
                    term: canonical.clone(),
                    weight_q8: w,
                    is_isa: false,
                });
            }

            if syns.is_empty() {
                continue;
            }

            let polysemous = syns.len() > 2;
            let mut active_syns: Vec<u32> = Vec::with_capacity(3);
            for (rank_i, s) in syns.iter().take(4).enumerate() {
                if rank_i == 0 {
                    active_syns.push(s.syn_id);
                    continue;
                }
                if !polysemous {
                    active_syns.push(s.syn_id);
                    continue;
                }
                if has_peer_coherence(self, s.syn_id, idx, &token_syns, &mut edge_buf) {
                    active_syns.push(s.syn_id);
                }
            }

            let allow_broad_isa = !polysemous
                || active_syns.len() > 1
                || is_category_headword(canonical)
                || has_peer_coherence(self, active_syns[0], idx, &token_syns, &mut edge_buf);

            for &syn_id in &active_syns {
                self.synset_head_lexemes(syn_id, &mut head_buf);
                for &hl in &head_buf {
                    if hl == *lex_id {
                        continue;
                    }
                    if let Some(s) = self.canonical_str(hl)
                        && !s.contains(' ')
                        && s.len() >= 3
                        && seen.insert(s.to_owned())
                    {
                        out.push(ExpansionTerm {
                            term: s.to_owned(),
                            weight_q8: 180,
                            is_isa: false,
                        });
                    }
                }
            }

            if !allow_broad_isa {
                continue;
            }

            let mut hypo_added = 0usize;
            let mut frontier: Vec<(u32, u8)> = active_syns.iter().map(|&s| (s, 0)).collect();
            let mut visited_syns: HashSet<u32> = active_syns.iter().copied().collect();
            let mut f_idx = 0usize;
            while f_idx < frontier.len() && hypo_added < MAX_HYPONYM_EXPAND {
                let (cur_syn, depth) = frontier[f_idx];
                f_idx += 1;
                self.synset_edges(cur_syn, &mut edge_buf);
                for e in &edge_buf {
                    let is_hypo = e.rel_kind == RelKind::Hyponym as u8;
                    let is_domain_or_deriv = e.rel_kind == RelKind::DomainTopic as u8
                        || e.rel_kind == RelKind::Derivation as u8
                        || e.rel_kind == RelKind::Entailment as u8;
                    if !is_hypo && !(depth == 0 && is_domain_or_deriv) {
                        continue;
                    }
                    if is_hypo && depth < 1 && visited_syns.insert(e.target_syn) {
                        frontier.push((e.target_syn, depth + 1));
                    }
                    self.synset_head_lexemes(e.target_syn, &mut head_buf);
                    for &hl in head_buf.iter().take(2) {
                        if hypo_added >= MAX_HYPONYM_EXPAND {
                            break;
                        }
                        if let Some(s) = self.canonical_str(hl)
                            && !s.contains(' ')
                            && s.len() >= 3
                            && seen.insert(s.to_owned())
                        {
                            let w = if is_hypo {
                                if depth == 0 { 148 } else { 132 }
                            } else {
                                156
                            };
                            out.push(ExpansionTerm {
                                term: s.to_owned(),
                                weight_q8: w,
                                is_isa: is_hypo,
                            });
                            hypo_added += 1;
                        }
                    }
                }
            }
        }

        out
    }
}

fn has_peer_coherence(
    lex: &Nlx1Lexicon,
    syn_id: u32,
    self_idx: usize,
    token_syns: &[(u32, SurfaceKind, String, Vec<LexemeSynRef>)],
    edge_buf: &mut Vec<SynsetEdge>,
) -> bool {
    if token_syns.len() < 2 {
        return false;
    }
    let mut nbrs: HashSet<u32> = HashSet::with_capacity(16);
    nbrs.insert(syn_id);
    lex.synset_edges(syn_id, edge_buf);
    for e in edge_buf.iter() {
        nbrs.insert(e.target_syn);
    }
    for (j, (_, _, _, peer_syns)) in token_syns.iter().enumerate() {
        if j == self_idx {
            continue;
        }
        for ps in peer_syns.iter().take(3) {
            if nbrs.contains(&ps.syn_id) {
                return true;
            }
            lex.synset_edges(ps.syn_id, edge_buf);
            for pe in edge_buf.iter() {
                if nbrs.contains(&pe.target_syn) {
                    return true;
                }
            }
        }
    }
    false
}

fn is_category_headword(s: &str) -> bool {
    matches!(
        s,
        "meat"
            | "pet"
            | "animal"
            | "dance"
            | "sport"
            | "instrument"
            | "allergy"
            | "charity"
            | "drink"
            | "beverage"
            | "food"
            | "fruit"
            | "vegetable"
            | "vehicle"
            | "car"
            | "music"
            | "genre"
            | "color"
            | "hobby"
            | "language"
            | "disease"
            | "condition"
            | "profession"
            | "job"
            | "clothing"
            | "garment"
            | "furniture"
            | "bird"
            | "fish"
            | "reptile"
            | "flower"
            | "tree"
            | "dessert"
            | "snack"
            | "cuisine"
            | "art"
            | "game"
            | "book"
            | "movie"
            | "film"
    )
}

static WH_MATCHER: OnceLock<AhoCorasick> = OnceLock::new();

const WH_PATTERNS: &[(&str, WhTarget)] = &[
    ("in what country", WhTarget::Country),
    ("which country", WhTarget::Country),
    ("what country", WhTarget::Country),
    ("from what country", WhTarget::Country),
    ("what nation", WhTarget::Country),
    ("which nation", WhTarget::Country),
    ("in what city", WhTarget::City),
    ("which city", WhTarget::City),
    ("what city", WhTarget::City),
    ("in what town", WhTarget::City),
    ("which town", WhTarget::City),
    ("in what state", WhTarget::Region),
    ("which state", WhTarget::Region),
    ("what state", WhTarget::Region),
    ("what province", WhTarget::Region),
    ("which province", WhTarget::Region),
    ("what region", WhTarget::Region),
    ("which continent", WhTarget::Continent),
    ("what continent", WhTarget::Continent),
];

pub fn detect_wh_targets(query_lower: &str) -> Vec<WhTarget> {
    let ac = WH_MATCHER.get_or_init(|| {
        let pats: Vec<&str> = WH_PATTERNS.iter().map(|&(p, _)| p).collect();
        AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .match_kind(MatchKind::LeftmostFirst)
            .build(pats)
            .unwrap_or_else(|_| AhoCorasick::new(["\x00"]).unwrap_or_else(|_| unreachable!()))
    });
    let mut out = Vec::new();
    for m in ac.find_iter(query_lower) {
        if let Some(&(_, target)) = WH_PATTERNS.get(m.pattern().as_usize())
            && !out.contains(&target)
        {
            out.push(target);
        }
    }
    out
}

fn section_slice<'a>(
    raw: &'a [u8],
    off: u64,
    len: u64,
    name: &'static str,
) -> Result<&'a [u8], Nlx1Error> {
    let s = usize::try_from(off).map_err(|_| Nlx1Error::Overflow(name))?;
    let l = usize::try_from(len).map_err(|_| Nlx1Error::Overflow(name))?;
    let e = s.checked_add(l).ok_or(Nlx1Error::Overflow(name))?;
    raw.get(s..e).ok_or(Nlx1Error::Truncated(name))
}
