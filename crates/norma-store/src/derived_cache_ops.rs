use std::collections::BTreeSet;
use std::sync::Arc;

use norma_core::fxhash::FxHashMap;
use norma_core::{
    Atom, EventRecord, collect_atom_blob_refs, estimate_tokens, for_each_doc_token_hash_tf,
};
use norma_engine::NativeDb;
use norma_engine::epistemic::EpistemicState;
use norma_engine::ledger::EventRecord as EngineEventRecord;
use norma_engine::native_db::soa::SpaceSoaArena;

use crate::derived_cache_types::{
    BlobTokenCache, CachedBlobIndex, DocId, EmptyQueryDoc, IndexedBlobTile, SOA_FLAG_ACTIVE,
    SOA_FLAG_CONTESTED, SOA_FLAG_QUARANTINE, token_bloom_mask,
};
use crate::error::StoreError;
use crate::projection::{engine_blob_id, normalize_blob_id, strip_handle_prefix};

const EVENTS_PAGE_LIMIT: usize = 5_000;
const BLOB_AUTO_TILE_MIN_CHARS: usize = 2_000;
const BLOB_AUTO_TILE_TOKENS: u16 = 160;
const MAX_BLOB_TILES: usize = 48;

pub(crate) fn resolve_blob_id_via_db(db: &NativeDb, raw: &str) -> String {
    let clean = strip_handle_prefix(raw, "@blob:");
    let norm = normalize_blob_id(clean);
    if db.get_aux_blob_record(&norm).ok().flatten().is_some() {
        return norm;
    }
    if clean.len() >= 8
        && let Some(found) = db.resolve_blob_id_or_prefix(clean).ok().flatten()
    {
        return found;
    }
    norm
}

pub(crate) fn resolve_atom_id_or_prefix_via_db(
    db: &NativeDb,
    raw_id: &str,
    space_id: Option<&str>,
) -> Result<Option<Atom>, StoreError> {
    let clean = strip_handle_prefix(raw_id, "@atom:");
    if clean.is_empty() {
        return Ok(None);
    }
    if let Some(atom) = db.get_atom(clean)? {
        return Ok(space_id
            .is_none_or(|sp| atom.space_id == sp)
            .then_some(atom));
    }
    if clean.len() < 6 {
        return Ok(None);
    }
    let spaces: Vec<String> = match space_id {
        Some(sp) => vec![sp.to_owned()],
        None => db
            .list_spaces_summary()?
            .into_iter()
            .map(|s| s.space_id)
            .collect(),
    };
    let mut matched: Option<Atom> = None;
    for sp in spaces {
        let hit = db.with_space_soa(&sp, |soa, ep| {
            let mut local: Option<Atom> = None;
            for idx in 0..soa.len() {
                if let Some(aid) = soa.atom_id_at(idx as DocId)
                    && aid.starts_with(clean)
                {
                    if local.is_some() {
                        return Err(());
                    }
                    local = ep.get_atom(aid).cloned();
                }
            }
            Ok(local)
        })?;
        match hit {
            Ok(Some(a)) => {
                if matched.is_some() {
                    return Ok(None);
                }
                matched = Some(a);
            }
            Ok(None) => {}
            Err(()) => return Ok(None),
        }
    }
    Ok(matched)
}

pub(crate) fn collect_all_space_events(
    db: &NativeDb,
    space_id: &str,
) -> Result<Vec<EngineEventRecord>, StoreError> {
    let mut out = Vec::new();
    let mut since = 0u64;
    loop {
        let batch = db.events_after(Some(space_id), since, EVENTS_PAGE_LIMIT)?;
        if batch.is_empty() {
            break;
        }
        let next_since = batch.last().map_or(since, |e| e.event_seq);
        let len = batch.len();
        out.extend(batch);
        if len < EVENTS_PAGE_LIMIT || next_since <= since {
            break;
        }
        since = next_since;
    }
    Ok(out)
}

pub(crate) fn global_event_stats_for(
    db: &NativeDb,
    space_id: Option<&str>,
) -> Result<Option<(u64, u64)>, StoreError> {
    let (last_seq, total, by_space, _) = db.global_event_stats()?;
    Ok(match space_id {
        Some(sp) => by_space.get(sp).copied().filter(|&(_, c)| c > 0),
        None => (total > 0).then_some((last_seq, total)),
    })
}

pub(crate) fn inspect_global_events_via_db(
    db: &NativeDb,
    sp: Option<&str>,
    aid: Option<&str>,
    cap: usize,
) -> Result<Option<Vec<EventRecord>>, StoreError> {
    let (last_seq, total, _, _) = db.global_event_stats()?;
    if total == 0 {
        return Ok(None);
    }
    let (_, _, retained) = db.inspect_events(sp, 0, cap.max(64))?;
    let all_in_ring = total <= retained.len() as u64;
    if !all_in_ring && aid.is_some() {
        return Ok(None);
    }
    if retained.is_empty() && last_seq > 0 {
        return Ok(None);
    }
    let mut matched: Vec<EventRecord> = retained
        .into_iter()
        .filter(|r| sp.is_none_or(|s| r.space_id == s) && aid.is_none_or(|a| r.atom_id == a))
        .collect();
    if matched.is_empty() && sp.is_some() && !all_in_ring {
        return Ok(None);
    }
    if matched.len() > cap {
        let drop_n = matched.len().saturating_sub(cap);
        matched.drain(0..drop_n);
    }
    Ok(Some(matched))
}

pub(crate) fn global_events_after_via_db(
    db: &NativeDb,
    since_seq: u64,
    lim: usize,
) -> Result<Option<(u64, Vec<EventRecord>)>, StoreError> {
    let (_, total, _, _) = db.global_event_stats()?;
    if total == 0 {
        return Ok(None);
    }
    let (head, events) = db.global_events_after(since_seq, lim)?;
    if head > since_seq && events.is_empty() && lim > 0 {
        return Ok(None);
    }
    Ok(Some((head, events)))
}

pub(crate) fn collect_doc_blob_refs_from_soa(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
    blob_docs: &[DocId],
) -> (Vec<String>, Vec<(DocId, Vec<String>)>) {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut per_doc: Vec<(DocId, Vec<String>)> = Vec::with_capacity(blob_docs.len());
    for &doc_id in blob_docs {
        let f = soa.flag(doc_id as usize);
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED | SOA_FLAG_QUARANTINE)) == 0 {
            continue;
        }
        if let Some(atom) = soa.atom_id_at(doc_id).and_then(|aid| ep.get_atom(aid)) {
            let refs = collect_atom_blob_refs(atom);
            if !refs.is_empty() {
                for b in &refs {
                    seen.insert(b.clone());
                }
                per_doc.push((doc_id, refs));
            }
        }
    }
    (seen.into_iter().collect(), per_doc)
}

pub(crate) fn populate_blob_doc_tile_index(
    cache: &mut BlobTokenCache,
    doc_blobs: &[(DocId, Vec<String>)],
) {
    let mut tile_docs: Vec<DocId> = Vec::new();
    let mut tok_vecs: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
    let mut seen_norm: Vec<String> = Vec::new();
    for (doc_id, refs) in doc_blobs {
        seen_norm.clear();
        for bid in refs {
            let norm = normalize_blob_id(bid);
            if seen_norm.iter().any(|s| s == &norm) {
                continue;
            }
            let Some(entry) = cache.by_blob.get(norm.as_str()) else {
                continue;
            };
            seen_norm.push(norm);
            for tile in entry.tiles.iter() {
                let Ok(tidx) = u32::try_from(tile_docs.len()) else {
                    break;
                };
                tile_docs.push(*doc_id);
                for &h in &tile.hashes {
                    let list = tok_vecs.entry(h).or_default();
                    if list.last().copied() != Some(tidx) {
                        list.push(tidx);
                    }
                }
            }
        }
    }
    cache.has_any_tiles = !tile_docs.is_empty();
    cache.tile_docs = tile_docs.into_boxed_slice();
    cache.tok_to_tiles = tok_vecs
        .into_iter()
        .map(|(k, v)| (k, v.into_boxed_slice()))
        .collect();
    cache.tok_to_tiles.shrink_to_fit();
}

pub(crate) fn build_empty_query_order(
    soa: &SpaceSoaArena,
    ep: &EpistemicState,
) -> Box<[EmptyQueryDoc]> {
    let flags = soa.flags_slice();
    let mut eligible: Vec<(EmptyQueryDoc, bool, &str)> = Vec::new();
    for (idx, &f) in flags.iter().enumerate() {
        if (f & (SOA_FLAG_ACTIVE | SOA_FLAG_CONTESTED)) == 0 {
            continue;
        }
        let doc_id = idx as DocId;
        let Some(aid) = soa.atom_id_at(doc_id) else {
            continue;
        };
        let util = ep
            .get_atom(aid)
            .map_or(0, |a| norma_core::utility_milli(&a.credit, a.tier));
        let is_cont = (f & SOA_FLAG_CONTESTED) != 0;
        let oseq = soa.origin_seq(idx);
        eligible.push((
            EmptyQueryDoc {
                doc_id,
                flags: f,
                utility_milli: util,
                origin_seq: oseq,
            },
            is_cont,
            aid,
        ));
    }
    eligible.sort_unstable_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.0.utility_milli.cmp(&a.0.utility_milli))
            .then_with(|| b.0.origin_seq.cmp(&a.0.origin_seq))
            .then_with(|| a.2.cmp(b.2))
    });
    eligible
        .into_iter()
        .map(|(doc, _, _)| doc)
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn ceil_char_boundary(s: &str, min_bytes: usize) -> usize {
    if min_bytes >= s.len() {
        return s.len();
    }
    let mut pos = min_bytes;
    while pos < s.len() && !s.is_char_boundary(pos) {
        pos += 1;
    }
    pos
}

fn snap_tile_end(text: &str, start: usize, raw_end: usize) -> usize {
    let clamped = floor_char_boundary(text, raw_end.min(text.len()));
    if clamped <= start {
        return ceil_char_boundary(text, start.saturating_add(1));
    }
    let span = clamped.saturating_sub(start);
    let win_start = ceil_char_boundary(text, clamped.saturating_sub((span / 4).min(128)));
    if let Some(win) = text.get(win_start..clamped) {
        if let Some(rel) = win.rfind('\n') {
            let cand = win_start.saturating_add(rel).saturating_add(1);
            if cand > start && cand <= clamped {
                return cand;
            }
        }
        if let Some(rel) = win.as_bytes().iter().rposition(u8::is_ascii_whitespace) {
            let cand = win_start.saturating_add(rel).saturating_add(1);
            if cand > start && cand <= clamped {
                return cand;
            }
        }
    }
    clamped
}

fn snap_tile_start(text: &str, raw_start: usize, end: usize) -> usize {
    let clamped = ceil_char_boundary(text, raw_start.min(end));
    let win_end = floor_char_boundary(text, clamped.saturating_add(64).min(end));
    if let Some(win) = text.get(clamped..win_end)
        && let Some(rel) = win.as_bytes().iter().position(u8::is_ascii_whitespace)
    {
        let cand = clamped.saturating_add(rel).saturating_add(1);
        if cand > clamped && cand < end {
            return cand;
        }
    }
    clamped
}

fn build_indexed_blob_tiles(text: &str) -> Arc<[IndexedBlobTile]> {
    let est_tokens = estimate_tokens(text).max(1) as usize;
    let avg_bpt = ((text.len() as f32) / (est_tokens as f32)).clamp(1.2, 8.0);
    let base_target = ((f32::from(BLOB_AUTO_TILE_TOKENS) * avg_bpt) as usize).clamp(384, 1_400);
    let uniform_span = text.len().div_ceil(MAX_BLOB_TILES);
    let target_bytes = base_target.max(uniform_span.saturating_add(128));
    let stride_bytes = if uniform_span > base_target {
        uniform_span.max(128)
    } else {
        ((target_bytes as f32) * 0.8) as usize
    };
    let mut tiles = Vec::new();
    let mut start = 0usize;
    while start < text.len() && tiles.len() < MAX_BLOB_TILES {
        let end = snap_tile_end(text, start, start.saturating_add(target_bytes));
        if end <= start {
            break;
        }
        if let Some(chunk) = text.get(start..end) {
            let trimmed = chunk.trim();
            if !trimmed.is_empty() {
                let mut bloom = 0u64;
                let mut hashes = Vec::new();
                for_each_doc_token_hash_tf(trimmed, |h, _| {
                    bloom |= token_bloom_mask(h);
                    hashes.push(h);
                });
                hashes.sort_unstable();
                hashes.dedup();
                tiles.push(IndexedBlobTile {
                    text: trimmed.to_owned().into_boxed_str(),
                    bloom,
                    hashes: hashes.into_boxed_slice(),
                });
            }
        }
        if end >= text.len() {
            break;
        }
        let next = snap_tile_start(
            text,
            start.saturating_add(stride_bytes.max(128)),
            text.len(),
        );
        start = if next <= start { end } else { next };
    }
    Arc::from(tiles)
}

pub(crate) fn build_blob_token_cache_for_space(
    db: &NativeDb,
    blob_ids: &[String],
) -> BlobTokenCache {
    let mut out = BlobTokenCache::default();
    for raw_bid in blob_ids {
        let norm = normalize_blob_id(raw_bid);
        let key: Box<str> = norm.clone().into_boxed_str();
        if out.by_blob.contains_key(&key) {
            continue;
        }
        let eng = engine_blob_id(&norm);
        let meta = db.get_blob_meta(&norm).ok().flatten();
        let hint = meta.map_or_else(String::new, |m| m.hint);
        if let Ok(Some(bytes)) = db.get_blob(None, eng)
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            let tiles = if !hint.starts_with("auto_tile:") && text.len() >= BLOB_AUTO_TILE_MIN_CHARS
            {
                build_indexed_blob_tiles(text)
            } else {
                Arc::from([])
            };
            out.by_blob.insert(
                key,
                CachedBlobIndex {
                    tiles,
                    byte_len: bytes.len(),
                },
            );
        }
    }
    out.by_blob.shrink_to_fit();
    out
}
