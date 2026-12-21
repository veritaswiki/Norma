use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use norma_core::fxhash::FxHashMap;
use norma_core::{
    DefaultNarrativeSlicingEngine, NarrativeSliceAblationConfig, NarrativeSlicingSubEngine,
    QueryTokenScratch, extract_compact_evidence_snippet, for_each_doc_token_hash_tf, hash_term_u64,
    lemmatize_english_token, tokenize_query_into,
};
use norma_engine::NativeDb;
use norma_sys::mmap_ro::{MmapAdvice, SealedMmapRo};

use crate::NormaStore;
use crate::derived_cache_types::{BlobTokenCache, DocId, SOA_FLAG_ACTIVE, SOA_FLAG_CONTESTED};
use crate::error::StoreError;
use crate::fs_guard::{ensure_dir_0700, ensure_file_0600};
use crate::projection::{engine_blob_id, normalize_blob_id};

const FIELD_BLOB_TILE_WEIGHT_Q8: f32 = 240.0 / 256.0;
const BM25_K1: f32 = 1.2;
const BM25_B: f32 = 0.65;
pub(crate) const LARGE_BLOB_THRESHOLD_BYTES: usize = 16_384;
static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobTilePostingHit {
    pub blob_id: String,
    pub doc_id: u32,
    pub tile_idx: u16,
    pub byte_start: u32,
    pub byte_end: u32,
    pub score_milli: u32,
    pub matched_terms: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobTileRecord {
    pub blob_idx: u32,
    pub doc_id: u32,
    pub tile_idx: u16,
    pub token_len: u16,
    pub byte_start: u32,
    pub byte_end: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobTilePosting {
    pub tile_global_idx: u32,
    pub tf: u16,
}

#[derive(Clone, Debug, Default)]
pub struct BlobTilePostingsIndex {
    pub blob_sig: u64,
    pub blob_ids: Vec<String>,
    pub tiles: Vec<BlobTileRecord>,
    pub term_index: Vec<(u64, u32, u32)>,
    pub postings: Vec<BlobTilePosting>,
    pub avg_tile_tokens: f32,
}

pub fn blob_tiles_segment_path(data_dir: &Path, space_id: &str) -> PathBuf {
    let hash = blake3::hash(space_id.as_bytes());
    let slug = norma_core::hex::encode(hash.as_bytes().get(..8).unwrap_or(&[]));
    data_dir.join("spaces").join(slug).join("blob_tiles.nmg")
}

#[must_use]
pub(crate) fn compute_space_blob_sig(blob_docs: &[u32], doc_blobs: &[(DocId, Vec<String>)]) -> u64 {
    let mut h = (blob_docs.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for &d in blob_docs {
        h = (h ^ u64::from(d)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    for (doc_id, refs) in doc_blobs {
        h = (h ^ u64::from(*doc_id)).wrapping_mul(0x517c_c1b7_2722_0a95);
        for raw_bid in refs {
            for &b in normalize_blob_id(raw_bid).as_bytes() {
                h = (h ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
            }
            h = (h ^ 0xff).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    h
}

pub(crate) fn blob_owned_by_space(db: &NativeDb, space_id: &str, raw_bid: &str) -> bool {
    let norm = normalize_blob_id(raw_bid);
    let sp = space_id.trim();
    if sp.is_empty() || norm.is_empty() {
        return false;
    }
    if db
        .blob_accessible_in_spaces(&norm, &[sp.to_owned()])
        .unwrap_or(false)
    {
        return true;
    }
    let eng = engine_blob_id(&norm);
    db.blob_meta(eng).is_some_and(|bm| bm.spaces.contains(sp))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn attach_4mib_postings_cache(
    db: &NativeDb,
    data_dir: &Path,
    space_id: &str,
    read_only: bool,
    cfg: NarrativeSliceAblationConfig,
    blob_docs: &[u32],
    doc_blobs: &[(DocId, Vec<String>)],
    cache: &mut BlobTokenCache,
) {
    if !cfg.is_blob_tile_4mib_active() || doc_blobs.is_empty() {
        return;
    }
    let has_large_blob = cache
        .by_blob
        .values()
        .any(|c| c.byte_len > LARGE_BLOB_THRESHOLD_BYTES);
    if !has_large_blob {
        return;
    }
    let disk_sig = compute_space_blob_sig(blob_docs, doc_blobs);
    let seg_path = blob_tiles_segment_path(data_dir, space_id);
    let index = if let Some(loaded) = BlobTilePostingsIndex::load_mmap(&seg_path, disk_sig) {
        loaded
    } else {
        let built = BlobTilePostingsIndex::build_from_blobs(db, space_id, disk_sig, doc_blobs);
        if !read_only && !built.tiles.is_empty() {
            let _ = built.write_atomic(&seg_path);
        }
        built
    };
    if index.tiles.is_empty() {
        return;
    }
    cache.postings_4mib = Some(Arc::new(index));
}

impl BlobTilePostingsIndex {
    #[must_use]
    pub fn build_from_blobs(
        db: &NativeDb,
        space_id: &str,
        blob_sig: u64,
        doc_blobs: &[(u32, Vec<String>)],
    ) -> Self {
        let engine =
            DefaultNarrativeSlicingEngine::new(NarrativeSliceAblationConfig::all_enabled());
        let mut blob_id_to_idx: FxHashMap<String, u32> = FxHashMap::default();
        let mut blob_ids: Vec<String> = Vec::new();
        let mut blob_texts: Vec<Option<String>> = Vec::new();
        let mut tiles: Vec<BlobTileRecord> = Vec::new();
        let mut term_postings: FxHashMap<u64, Vec<BlobTilePosting>> = FxHashMap::default();
        let mut total_toks: u64 = 0;

        for (doc_id, refs) in doc_blobs {
            let mut seen_doc: Vec<String> = Vec::new();
            for raw_bid in refs {
                let norm = normalize_blob_id(raw_bid);
                if seen_doc.iter().any(|s| s == &norm) {
                    continue;
                }
                seen_doc.push(norm.clone());
                let blob_idx = if let Some(&idx) = blob_id_to_idx.get(&norm) {
                    if idx == u32::MAX {
                        continue;
                    }
                    idx
                } else {
                    if !blob_owned_by_space(db, space_id, &norm) {
                        blob_id_to_idx.insert(norm, u32::MAX);
                        continue;
                    }
                    let txt = db
                        .get_blob(Some(space_id), engine_blob_id(&norm))
                        .ok()
                        .flatten()
                        .filter(|b| b.len() > LARGE_BLOB_THRESHOLD_BYTES)
                        .and_then(|b| String::from_utf8(b).ok());
                    let Some(text) = txt else {
                        blob_id_to_idx.insert(norm, u32::MAX);
                        continue;
                    };
                    let idx = u32::try_from(blob_ids.len()).unwrap_or(u32::MAX);
                    if idx == u32::MAX {
                        continue;
                    }
                    blob_id_to_idx.insert(norm.clone(), idx);
                    blob_ids.push(norm);
                    blob_texts.push(Some(text));
                    idx
                };
                let Some(Some(text)) = blob_texts.get(blob_idx as usize) else {
                    continue;
                };
                for sp in engine.slice_blob_tiles_4mib(text) {
                    let bs = sp.byte_start as usize;
                    let be = sp.byte_end as usize;
                    let Some(chunk) = text.get(bs..be) else {
                        continue;
                    };
                    let Ok(t_gidx) = u32::try_from(tiles.len()) else {
                        break;
                    };
                    tiles.push(BlobTileRecord {
                        blob_idx,
                        doc_id: *doc_id,
                        tile_idx: sp.tile_idx,
                        token_len: sp.token_est.max(1),
                        byte_start: sp.byte_start,
                        byte_end: sp.byte_end,
                    });
                    total_toks = total_toks.saturating_add(u64::from(sp.token_est.max(1)));
                    for_each_doc_token_hash_tf(chunk, |h, tf| {
                        let list = term_postings.entry(h).or_default();
                        let tf16 = tf;
                        if let Some(last) = list.last_mut()
                            && last.tile_global_idx == t_gidx
                        {
                            last.tf = last.tf.saturating_add(tf16);
                        } else {
                            list.push(BlobTilePosting {
                                tile_global_idx: t_gidx,
                                tf: tf16,
                            });
                        }
                    });
                }
            }
        }

        let mut terms_sorted: Vec<(u64, Vec<BlobTilePosting>)> =
            term_postings.into_iter().collect();
        terms_sorted.sort_unstable_by_key(|&(h, _)| h);

        let mut term_index = Vec::with_capacity(terms_sorted.len());
        let mut postings = Vec::new();
        for (h, plist) in terms_sorted {
            let start = u32::try_from(postings.len()).unwrap_or(u32::MAX);
            let len = u32::try_from(plist.len()).unwrap_or(u32::MAX);
            postings.extend(plist);
            term_index.push((h, start, len));
        }
        let avg_tile_tokens = if tiles.is_empty() {
            1.0
        } else {
            (total_toks as f32) / (tiles.len() as f32)
        };
        Self {
            blob_sig,
            blob_ids,
            tiles,
            term_index,
            postings,
            avg_tile_tokens,
        }
    }

    #[must_use]
    pub fn encode_bytes(&self) -> Vec<u8> {
        crate::blob_tile_codec::encode_nbt1(self)
    }

    pub fn decode_bytes(bytes: &[u8]) -> Option<Self> {
        crate::blob_tile_codec::decode_nbt1(bytes)
    }

    pub fn write_atomic(&self, path: &Path) -> Result<(), StoreError> {
        if let Some(parent) = path.parent() {
            ensure_dir_0700(parent)?;
        }
        let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!("blob_tiles.nmg.{}.{seq}.tmp", std::process::id()));
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&self.encode_bytes())?;
            f.sync_all()?;
        }
        ensure_file_0600(&tmp)?;
        fs::rename(&tmp, path)?;
        ensure_file_0600(path)?;
        Ok(())
    }

    pub fn load_mmap(path: &Path, expected_sig: u64) -> Option<Self> {
        let map = SealedMmapRo::open(path, MmapAdvice::Random).ok()?;
        let parsed = Self::decode_bytes(map.as_slice())?;
        (parsed.blob_sig == expected_sig).then_some(parsed)
    }

    pub(crate) fn score_hashes(&self, q_hashes: &[u64]) -> FxHashMap<u32, (f32, u16, u64)> {
        let mut acc: FxHashMap<u32, (f32, u16, u64)> = FxHashMap::default();
        if self.tiles.is_empty() || q_hashes.is_empty() {
            return acc;
        }
        let n_tiles = self.tiles.len() as f32;
        let avg_dl = self.avg_tile_tokens.max(1.0);
        for (q_idx, &h) in q_hashes.iter().enumerate() {
            let Ok(pos) = self.term_index.binary_search_by_key(&h, |&(k, _, _)| k) else {
                continue;
            };
            let (_, start, len) = self.term_index[pos];
            let s = start as usize;
            let e = s.saturating_add(len as usize).min(self.postings.len());
            let slice = self.postings.get(s..e).unwrap_or(&[]);
            let df = slice.len() as f32;
            if df <= 0.0 {
                continue;
            }
            let idf = ((n_tiles - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.25);
            let q_bit = if q_idx < 64 { 1u64 << q_idx } else { 0 };
            for post in slice {
                let Some(tile) = self.tiles.get(post.tile_global_idx as usize) else {
                    continue;
                };
                let tf = f32::from(post.tf.max(1));
                let dl = f32::from(tile.token_len.max(1));
                let denom = tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (dl / avg_dl));
                let gain =
                    idf * ((tf * (BM25_K1 + 1.0)) / denom.max(0.01)) * FIELD_BLOB_TILE_WEIGHT_Q8;
                let entry = acc.entry(post.tile_global_idx).or_insert((0.0, 0, 0));
                entry.0 += gain;
                entry.1 = entry.1.saturating_add(1);
                entry.2 |= q_bit;
            }
        }
        acc
    }

    #[must_use]
    pub fn search_query(&self, query: &str, top_k: usize) -> Vec<BlobTilePostingHit> {
        if self.tiles.is_empty() || query.trim().is_empty() || top_k == 0 {
            return Vec::new();
        }
        let (clean_q, _) = norma_core::strip_prompt_metadata_wrapper(query);
        let q_hashes = query_term_hashes(clean_q.as_ref(), true);
        if q_hashes.is_empty() {
            return Vec::new();
        }
        let acc = self.score_hashes(&q_hashes);
        let mut ranked: Vec<(u32, u32, u16)> = acc
            .into_iter()
            .map(|(tidx, (sc, hits, _))| (tidx, ((sc * 420.0) as u32).max(1), hits))
            .collect();
        ranked.sort_unstable_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        ranked
            .into_iter()
            .take(top_k)
            .filter_map(|(tidx, score_milli, matched_terms)| {
                let rec = self.tiles.get(tidx as usize)?;
                Some(BlobTilePostingHit {
                    blob_id: self.blob_ids.get(rec.blob_idx as usize)?.clone(),
                    doc_id: rec.doc_id,
                    tile_idx: rec.tile_idx,
                    byte_start: rec.byte_start,
                    byte_end: rec.byte_end,
                    score_milli,
                    matched_terms,
                })
            })
            .collect()
    }
}

pub(crate) fn score_blob_tiles_bm25(
    blob_tiles: &BlobTokenCache,
    q_hashes: &[u64],
    soa_flags: &[u16],
) -> Vec<(DocId, u32, usize)> {
    let Some(ref idx) = blob_tiles.postings_4mib else {
        return Vec::new();
    };
    let acc = idx.score_hashes(q_hashes);
    let mut doc_best: FxHashMap<DocId, (f32, usize)> = FxHashMap::default();
    for (tidx, (sc, ov, _)) in acc {
        let Some(rec) = idx.tiles.get(tidx as usize) else {
            continue;
        };
        let flags = soa_flags.get(rec.doc_id as usize).copied().unwrap_or(0);
        if (flags & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let entry = doc_best.entry(rec.doc_id).or_insert((0.0, 0));
        let ov_u = usize::from(ov);
        if sc > entry.0 || (sc == entry.0 && ov_u > entry.1) {
            *entry = (sc, ov_u);
        }
    }
    let mut out: Vec<(DocId, u32, usize)> = doc_best
        .into_iter()
        .map(|(doc_id, (sc, ov))| (doc_id, ((sc * 480.0) as u32).clamp(250, 3_200), ov))
        .collect();
    out.sort_unstable_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

fn query_term_hashes(query: &str, alpha_only_if_any: bool) -> Vec<u64> {
    let mut scratch = QueryTokenScratch::default();
    tokenize_query_into(query, &mut scratch);
    let arena = scratch.arena();
    let filter_alpha = alpha_only_if_any
        && scratch
            .terms()
            .iter()
            .any(|qt| qt.text(arena).chars().any(char::is_alphabetic));
    let mut hashes = Vec::with_capacity(scratch.terms().len().saturating_mul(2));
    for qt in scratch.terms() {
        let txt = qt.text(arena);
        if filter_alpha && !txt.chars().any(char::is_alphabetic) {
            continue;
        }
        hashes.push(qt.hash);
        if txt.len() >= 4 && txt.is_ascii() {
            let lemma = lemmatize_english_token(txt);
            if lemma.len() >= 3 && lemma != txt {
                hashes.push(hash_term_u64(&lemma));
            }
        }
    }
    hashes.sort_unstable();
    hashes.dedup();
    hashes
}

fn has_alpha_query_hits(text: &str, query: &str) -> bool {
    let low = text.to_ascii_lowercase();
    let mut scratch = QueryTokenScratch::default();
    tokenize_query_into(query, &mut scratch);
    let arena = scratch.arena();
    scratch.terms().iter().any(|qt| {
        let txt = qt.text(arena);
        txt.chars().count() >= 3 && txt.chars().any(char::is_alphabetic) && low.contains(txt)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn best_matching_blob_excerpt_v3(
    db: &NativeDb,
    space_id: &str,
    blob_tiles: &BlobTokenCache,
    blob_ids: &[String],
    raw_len: usize,
    query: &str,
    q_hashes: &[u64],
) -> Option<String> {
    let idx = blob_tiles.postings_4mib.as_ref()?;
    if q_hashes.is_empty() || blob_ids.is_empty() {
        return None;
    }
    let wanted: Vec<String> = blob_ids.iter().map(|b| normalize_blob_id(b)).collect();
    let (clean_q_cow, _) = norma_core::strip_prompt_metadata_wrapper(query);
    let clean_q = clean_q_cow.as_ref();
    let alpha_hashes = query_term_hashes(clean_q, true);
    let active = if alpha_hashes.is_empty() {
        q_hashes
    } else {
        &alpha_hashes
    };
    let mut best_score = 0.0f32;
    let mut cands: Vec<(f32, u64, &str, BlobTileRecord)> = Vec::new();
    for (tidx, (sc, _, cov_mask)) in idx.score_hashes(active) {
        if let Some(&rec) = idx.tiles.get(tidx as usize)
            && let Some(bid) = idx
                .blob_ids
                .get(rec.blob_idx as usize)
                .filter(|b| wanted.iter().any(|w| w == *b))
        {
            let blob_len = blob_tiles
                .get(bid.as_str())
                .map(|c| c.byte_len)
                .or_else(|| {
                    db.blob_meta(engine_blob_id(bid))
                        .map(|m| m.raw_len as usize)
                })
                .unwrap_or(0);
            if blob_len > LARGE_BLOB_THRESHOLD_BYTES && blob_len > raw_len {
                best_score = best_score.max(sc);
                cands.push((sc, cov_mask, bid.as_str(), rec));
            }
        }
    }
    if cands.is_empty() || best_score <= 0.0 {
        return None;
    }
    let mut covered_mask = 0u64;
    let mut first_rec: Option<BlobTileRecord> = None;
    let mut excerpts: Vec<String> = Vec::with_capacity(2);
    for pick_idx in 0..2usize {
        let best = cands
            .iter()
            .filter(|&&(_, cov_mask, _, rec)| {
                first_rec.is_none_or(|t1| {
                    (rec.blob_idx != t1.blob_idx || rec.tile_idx.abs_diff(t1.tile_idx) >= 2)
                        && (cov_mask & !covered_mask) != 0
                })
            })
            .max_by(|a, b| {
                let ea = a.0 + ((a.1 & !covered_mask).count_ones() as f32) * 2.5;
                let eb = b.0 + ((b.1 & !covered_mask).count_ones() as f32) * 2.5;
                ea.total_cmp(&eb)
            });
        let Some(&(_, cov_mask, bid, rec)) = best else {
            break;
        };
        covered_mask |= cov_mask;
        if first_rec.is_none() {
            first_rec = Some(rec);
        }
        let bs = rec.byte_start as usize;
        let span = (rec.byte_end as usize).saturating_sub(bs);
        if span > 0
            && blob_owned_by_space(db, space_id, bid)
            && let Ok(Some(slice)) =
                db.get_blob_slice(Some(space_id), engine_blob_id(bid), bs, span)
            && let Ok(chunk) = std::str::from_utf8(&slice.data)
        {
            let target_tok = if pick_idx == 0 { 135 } else { 75 };
            let snippet = extract_compact_evidence_snippet(chunk, clean_q, target_tok);
            let trimmed = snippet.trim();
            if !trimmed.is_empty() {
                excerpts.push(format!(
                    "[@blob:{bid}[{}..{}]] {trimmed}",
                    rec.byte_start, rec.byte_end
                ));
            }
        }
    }
    (!excerpts.is_empty()).then(|| excerpts.join(" | "))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_large_blob_excerpt_v3(
    db: &NativeDb,
    space_id: &str,
    blob_tiles: &BlobTokenCache,
    blob_tile_4mib_active: bool,
    atom: &norma_core::Atom,
    orig_text: &str,
    is_blob_ref: bool,
    query: &str,
    q_hashes: &[u64],
    working: &mut String,
    modified: &mut bool,
) -> bool {
    if !blob_tile_4mib_active || blob_tiles.postings_4mib.is_none() {
        return false;
    }
    let refs = norma_core::collect_atom_blob_refs(atom);
    let has_large = refs.iter().any(|bid| {
        blob_tiles
            .get(&normalize_blob_id(bid))
            .is_some_and(|e| e.byte_len > LARGE_BLOB_THRESHOLD_BYTES)
    });
    let raw_len = if is_blob_ref { 0 } else { orig_text.len() };
    let Some(excerpt) = has_large
        .then(|| {
            best_matching_blob_excerpt_v3(db, space_id, blob_tiles, &refs, raw_len, query, q_hashes)
        })
        .flatten()
    else {
        return false;
    };
    let cur = if *modified {
        working.as_str()
    } else {
        orig_text
    };
    if cur.contains(&excerpt) {
        return false;
    }
    *working = if !is_blob_ref && cur.len() > 500 && !has_alpha_query_hits(cur, query) {
        let t = cur.trim();
        let hdr = t.get(..t.floor_char_boundary(240)).unwrap_or(t).trim_end();
        if hdr.is_empty() {
            excerpt
        } else {
            format!("{hdr} ... | {excerpt}")
        }
    } else if is_blob_ref {
        format!("{orig_text} | {excerpt}")
    } else {
        format!("{cur} | {excerpt}")
    };
    *modified = true;
    true
}

impl NormaStore {
    pub fn read_blob_tile_slice(
        &self,
        space_id: &str,
        blob_id: &str,
        byte_offset: usize,
        byte_limit: usize,
    ) -> Result<Option<String>, StoreError> {
        let norm = normalize_blob_id(blob_id);
        let eng = engine_blob_id(&norm);
        if eng.is_empty() || !blob_owned_by_space(&self.db, space_id, &norm) {
            return Ok(None);
        }
        let cap = byte_limit.clamp(1, crate::ops::MAX_DEREF_BYTES);
        let Some(slice) = self
            .db
            .get_blob_slice(Some(space_id), eng, byte_offset, cap)?
        else {
            return Ok(None);
        };
        Ok(String::from_utf8(slice.data)
            .ok()
            .map(|raw| norma_core::Redactor::global().redact_text(&raw)))
    }

    pub fn search_blob_tiles_4mib(
        &self,
        space_id: &str,
        query: &str,
        top_k: usize,
    ) -> Vec<BlobTilePostingHit> {
        if !self.narrative_slice_config().is_blob_tile_4mib_active() {
            return Vec::new();
        }
        let meta = self.db.with_space_recall_view(space_id, |view| {
            (!view.soa.meta.blob_docs.is_empty()).then(|| {
                (
                    view.prefix_epoch(),
                    view.head_seq(),
                    view.doc_count(),
                    crate::recall::blob_docs_sig(&view.soa.meta.blob_docs),
                )
            })
        });
        let Ok(Some(Some((prefix_epoch, head_seq, doc_count, cache_key)))) = meta else {
            return Vec::new();
        };
        let space_cache =
            self.cache
                .get_or_sync_prefix_epoch(space_id, prefix_epoch, head_seq, doc_count);
        if let Some(cached) = space_cache.get_cached_blob_tiles(cache_key) {
            return cached
                .postings_4mib
                .as_ref()
                .map_or_else(Vec::new, |idx| idx.search_query(query, top_k));
        }
        let Ok(Some((disk_sig, per_doc))) = self.db.with_space_soa(space_id, |soa, ep| {
            (!soa.meta.blob_docs.is_empty()).then(|| {
                let (_, per_doc) = crate::derived_cache::collect_doc_blob_refs_from_soa(
                    soa,
                    ep,
                    &soa.meta.blob_docs,
                );
                (
                    compute_space_blob_sig(&soa.meta.blob_docs, &per_doc),
                    per_doc,
                )
            })
        }) else {
            return Vec::new();
        };
        let has_large_blob = per_doc.iter().any(|(_, refs)| {
            refs.iter().any(|raw_bid| {
                let norm = normalize_blob_id(raw_bid);
                blob_owned_by_space(&self.db, space_id, &norm)
                    && self
                        .db
                        .blob_meta(engine_blob_id(&norm))
                        .is_some_and(|m| (m.raw_len as usize) > LARGE_BLOB_THRESHOLD_BYTES)
            })
        });
        if !has_large_blob {
            return Vec::new();
        }
        let seg_path = blob_tiles_segment_path(&self.config.data_dir, space_id);
        let index = if let Some(loaded) = BlobTilePostingsIndex::load_mmap(&seg_path, disk_sig) {
            loaded
        } else {
            let built =
                BlobTilePostingsIndex::build_from_blobs(&self.db, space_id, disk_sig, &per_doc);
            if !self.shared.read_only && !built.tiles.is_empty() {
                let _ = built.write_atomic(&seg_path);
            }
            built
        };
        let mut hits = index.search_query(query, top_k.saturating_mul(3).max(8));
        crate::recall::rerank_blob_tile_hits_decision2(self, space_id, query, &mut hits);
        hits.truncate(top_k);
        hits
    }
}
