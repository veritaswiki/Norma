use std::collections::{BTreeMap, BTreeSet};
use std::io;

use fst::MapBuilder;
use norma_lexicon::{
    GEO_LEVEL_CITY, GEO_LEVEL_COUNTRY, GeoNode, LEX_FLAG_ABBREV, LEX_FLAG_CATEGORY_HEAD,
    LEX_FLAG_GEO, LEX_FLAG_PHRASE, LEX_FLAG_POLYSEMOUS, LEX_RECORD_BYTES, LexRecord, LexSynEntry,
    NLX1_HEADER_BYTES, NLX1_MAGIC, NLX1_VERSION, Nlx1Header, REL_HYPERNYM, REL_HYPONYM, SynEdge,
    align8, pack_fst_val,
};

use crate::curated::{ABBREV_PAIRS, CATEGORY_HEADS, SUPPLEMENTAL_HYPONYMS};
use crate::geonames::RawGeoNode;
use crate::wordnet::{WordNetData, generate_regular_inflections};

pub struct BuildStats {
    pub num_lexemes: usize,
    pub num_fst_keys: usize,
    pub num_synsets: usize,
    pub num_syn_edges: usize,
    pub num_geo_nodes: usize,
    pub total_bytes: usize,
    pub blake3_hex: String,
}

pub fn build_nlx1_bytes(
    wn: &WordNetData,
    raw_geos: &[RawGeoNode],
) -> io::Result<(Vec<u8>, BuildStats)> {
    let mut canonical_set: BTreeSet<String> = BTreeSet::new();
    for syn in &wn.synsets {
        for l in &syn.lemmas {
            canonical_set.insert(l.clone());
        }
    }
    for &(_, target) in ABBREV_PAIRS {
        canonical_set.insert(target.to_string());
    }
    for &head in CATEGORY_HEADS {
        canonical_set.insert(head.to_string());
    }
    for &(head, children) in SUPPLEMENTAL_HYPONYMS {
        canonical_set.insert(head.to_string());
        for &c in children {
            canonical_set.insert(c.to_string());
        }
    }
    for g in raw_geos {
        canonical_set.insert(g.canonical_name.clone());
    }

    let canonical_list: Vec<String> = canonical_set.iter().cloned().collect();
    let mut lex_to_id: BTreeMap<String, u32> = BTreeMap::new();
    for (idx, s) in canonical_list.iter().enumerate() {
        lex_to_id.insert(s.clone(), idx as u32);
    }
    let num_lex = canonical_list.len();

    let mut lex_flags: Vec<u16> = vec![0; num_lex];
    let mut lex_geo_id: Vec<u32> = vec![u32::MAX; num_lex];
    let mut lex_geo_pop: Vec<u16> = vec![0; num_lex];
    let mut lex_domain_mask: Vec<u32> = vec![0; num_lex];

    for &head in CATEGORY_HEADS {
        if let Some(&id) = lex_to_id.get(head) {
            lex_flags[id as usize] |= LEX_FLAG_CATEGORY_HEAD;
        }
    }

    let mut geo_nodes: Vec<GeoNode> = Vec::with_capacity(raw_geos.len());
    for (gidx, rg) in raw_geos.iter().enumerate() {
        let Some(&lid) = lex_to_id.get(&rg.canonical_name) else {
            continue;
        };
        let parent_geo_id = rg.parent_idx.map_or(u32::MAX, |p| p as u32);
        geo_nodes.push(GeoNode {
            lex_id: lid,
            parent_geo_id,
            level: rg.level,
            continent: rg.continent,
            country_iso2: rg.country_iso2,
            population_log_q8: rg.population_log_q8,
            reserved: 0,
        });
        let lu = lid as usize;
        lex_flags[lu] |= LEX_FLAG_GEO;
        if rg.canonical_name.contains(' ')
            && (rg.level <= GEO_LEVEL_COUNTRY
                || (rg.level == GEO_LEVEL_CITY && rg.population_log_q8 >= 3000))
        {
            lex_flags[lu] |= LEX_FLAG_PHRASE;
        }
        if lex_geo_id[lu] == u32::MAX || rg.population_log_q8 > lex_geo_pop[lu] {
            lex_geo_id[lu] = gidx as u32;
            lex_geo_pop[lu] = rg.population_log_q8;
        }
    }

    let mut syn_members: Vec<Vec<u32>> = Vec::with_capacity(wn.synsets.len() + 64);
    let mut syn_domains: Vec<u8> = Vec::with_capacity(wn.synsets.len() + 64);
    let mut syn_edges: Vec<Vec<SynEdge>> = Vec::with_capacity(wn.synsets.len() + 64);
    let mut lex_to_syn: Vec<Vec<LexSynEntry>> = vec![Vec::new(); num_lex];

    for (sid_usize, syn) in wn.synsets.iter().enumerate() {
        let sid = sid_usize as u32;
        let dom_bucket = syn.lex_filenum % 32;
        syn_domains.push(dom_bucket);

        let mut members = Vec::with_capacity(syn.lemmas.len());
        for (rank, lemma) in syn.lemmas.iter().enumerate() {
            if let Some(&lid) = lex_to_id.get(lemma) {
                members.push(lid);
                lex_domain_mask[lid as usize] |= 1u32 << dom_bucket;
                let prior = 255u16.saturating_sub((rank as u16).saturating_mul(16)).max(64);
                let pos_and_rank = (u16::from(syn.pos_code) << 12) | ((rank as u16) & 0x0FFF);
                lex_to_syn[lid as usize].push(LexSynEntry {
                    syn_id: sid,
                    pos_and_rank,
                    prior_q8: prior,
                });
            }
        }
        syn_members.push(members);

        let mut edges = Vec::with_capacity(syn.raw_ptrs.len());
        for &(rel_kind, tgt_pos, tgt_off) in &syn.raw_ptrs {
            if let Some(&tgt_syn) = wn.key_to_syn_id.get(&(tgt_pos, tgt_off))
                && tgt_syn != sid
                && !edges
                    .iter()
                    .any(|e: &SynEdge| e.target_syn == tgt_syn && e.rel_kind == rel_kind)
            {
                let weight_q8 = match rel_kind {
                    REL_HYPONYM | REL_HYPERNYM => 180,
                    _ => 160,
                };
                edges.push(SynEdge {
                    target_syn: tgt_syn,
                    rel_kind,
                    weight_q8,
                    depth_hint: 1,
                });
            }
        }
        edges.sort_unstable_by_key(|e| (e.rel_kind, e.target_syn));
        syn_edges.push(edges);
    }

    for &(head, children) in SUPPLEMENTAL_HYPONYMS {
        let Some(&head_lid) = lex_to_id.get(head) else {
            continue;
        };
        let head_syn = syn_members.len() as u32;
        syn_members.push(vec![head_lid]);
        syn_domains.push(0);
        syn_edges.push(Vec::new());
        lex_to_syn[head_lid as usize].push(LexSynEntry {
            syn_id: head_syn,
            pos_and_rank: 0,
            prior_q8: 255,
        });
        for &child in children {
            let Some(&child_lid) = lex_to_id.get(child) else {
                continue;
            };
            let child_syn = syn_members.len() as u32;
            syn_members.push(vec![child_lid]);
            syn_domains.push(0);
            syn_edges.push(vec![SynEdge {
                target_syn: head_syn,
                rel_kind: REL_HYPERNYM,
                weight_q8: 220,
                depth_hint: 1,
            }]);
            syn_edges[head_syn as usize].push(SynEdge {
                target_syn: child_syn,
                rel_kind: REL_HYPONYM,
                weight_q8: 220,
                depth_hint: 1,
            });
            lex_to_syn[child_lid as usize].push(LexSynEntry {
                syn_id: child_syn,
                pos_and_rank: 0,
                prior_q8: 250,
            });
        }
    }

    for (lid, syns) in lex_to_syn.iter_mut().enumerate() {
        syns.sort_unstable_by(|a, b| b.prior_q8.cmp(&a.prior_q8).then(a.syn_id.cmp(&b.syn_id)));
        if lex_domain_mask[lid].count_ones() > 2 && syns.len() >= 4 {
            lex_flags[lid] |= LEX_FLAG_POLYSEMOUS;
        }
    }

    let inflections = generate_regular_inflections(&wn.lemma_pos, &canonical_set, &wn.exc_map);

    let mut fst_map: BTreeMap<String, u64> = BTreeMap::new();
    for (s, &lid) in &lex_to_id {
        fst_map.insert(s.clone(), pack_fst_val(lid, lid));
    }
    for (surface, base) in &inflections {
        if let Some(&cid) = lex_to_id.get(base) {
            fst_map
                .entry(surface.clone())
                .or_insert_with(|| pack_fst_val(cid, cid));
        }
    }
    for &(abbr, target) in ABBREV_PAIRS {
        if let Some(&cid) = lex_to_id.get(target) {
            if let Some(&aid) = lex_to_id.get(abbr) {
                lex_flags[aid as usize] |= LEX_FLAG_ABBREV;
                fst_map.insert(abbr.to_string(), pack_fst_val(aid, cid));
            } else {
                fst_map.insert(abbr.to_string(), pack_fst_val(cid, cid));
            }
        }
    }
    for (gidx, rg) in raw_geos.iter().enumerate() {
        let Some(&cid) = lex_to_id.get(&rg.canonical_name) else {
            continue;
        };
        let _ = gidx;
        for alt in &rg.aliases {
            if !alt.is_empty() {
                fst_map
                    .entry(alt.clone())
                    .or_insert_with(|| pack_fst_val(cid, cid));
            }
        }
    }

    let mut fst_bytes = Vec::new();
    let mut fst_builder = MapBuilder::new(&mut fst_bytes)
        .map_err(|e| io::Error::other(format!("fst builder: {e}")))?;
    for (k, &v) in &fst_map {
        fst_builder
            .insert(k.as_bytes(), v)
            .map_err(|e| io::Error::other(format!("fst insert: {e}")))?;
    }
    fst_builder
        .finish()
        .map_err(|e| io::Error::other(format!("fst finish: {e}")))?;

    let mut lex_canon = Vec::with_capacity(8 + num_lex * LEX_RECORD_BYTES + num_lex * 10);
    let arena_off = (8 + num_lex * LEX_RECORD_BYTES) as u32;
    lex_canon.extend_from_slice(&(num_lex as u32).to_le_bytes());
    lex_canon.extend_from_slice(&arena_off.to_le_bytes());
    let mut arena = Vec::with_capacity(num_lex * 10);
    for (lid, s) in canonical_list.iter().enumerate() {
        let rec = LexRecord {
            str_off: arena.len() as u32,
            str_len: s.len() as u16,
            flags: lex_flags[lid],
            geo_node_id: lex_geo_id[lid],
            domain_mask: lex_domain_mask[lid],
        };
        rec.encode(&mut lex_canon);
        arena.extend_from_slice(s.as_bytes());
    }
    lex_canon.extend_from_slice(&arena);

    let total_l2s: u32 = lex_to_syn.iter().map(|v| v.len() as u32).sum();
    let mut l2s = Vec::with_capacity(8 + (num_lex + 1) * 4 + (total_l2s as usize) * 8);
    l2s.extend_from_slice(&(num_lex as u32).to_le_bytes());
    l2s.extend_from_slice(&total_l2s.to_le_bytes());
    let mut off = 0u32;
    l2s.extend_from_slice(&off.to_le_bytes());
    for v in &lex_to_syn {
        off = off.saturating_add(v.len() as u32);
        l2s.extend_from_slice(&off.to_le_bytes());
    }
    for v in &lex_to_syn {
        for e in v {
            e.encode(&mut l2s);
        }
    }

    let num_syn = syn_members.len();
    let total_edges: u32 = syn_edges.iter().map(|v| v.len() as u32).sum();
    let mut sc = Vec::with_capacity(8 + (num_syn + 1) * 4 + (total_edges as usize) * 8);
    sc.extend_from_slice(&(num_syn as u32).to_le_bytes());
    sc.extend_from_slice(&total_edges.to_le_bytes());
    let mut eoff = 0u32;
    sc.extend_from_slice(&eoff.to_le_bytes());
    for es in &syn_edges {
        eoff = eoff.saturating_add(es.len() as u32);
        sc.extend_from_slice(&eoff.to_le_bytes());
    }
    for es in &syn_edges {
        for e in es {
            e.encode(&mut sc);
        }
    }

    let total_members: u32 = syn_members.iter().map(|v| v.len() as u32).sum();
    let dom_aligned = (num_syn + 3) & !3;
    let mut sl =
        Vec::with_capacity(8 + dom_aligned + (num_syn + 1) * 4 + (total_members as usize) * 4);
    sl.extend_from_slice(&(num_syn as u32).to_le_bytes());
    sl.extend_from_slice(&total_members.to_le_bytes());
    sl.extend_from_slice(&syn_domains);
    sl.resize(8 + dom_aligned, 0);
    let mut moff = 0u32;
    sl.extend_from_slice(&moff.to_le_bytes());
    for ms in &syn_members {
        moff = moff.saturating_add(ms.len() as u32);
        sl.extend_from_slice(&moff.to_le_bytes());
    }
    for ms in &syn_members {
        for &m in ms {
            sl.extend_from_slice(&m.to_le_bytes());
        }
    }

    let mut gn = Vec::with_capacity(8 + geo_nodes.len() * 16);
    gn.extend_from_slice(&(geo_nodes.len() as u32).to_le_bytes());
    gn.extend_from_slice(&0u32.to_le_bytes());
    for g in &geo_nodes {
        g.encode(&mut gn);
    }

    let mut payload = Vec::with_capacity(
        fst_bytes.len() + lex_canon.len() + l2s.len() + sc.len() + sl.len() + gn.len() + 64,
    );
    let append_sec = |buf: &mut Vec<u8>, data: &[u8]| -> (u64, u64) {
        let pad = align8(buf.len()) - buf.len();
        buf.resize(buf.len() + pad, 0);
        let off = (NLX1_HEADER_BYTES + buf.len()) as u64;
        buf.extend_from_slice(data);
        (off, data.len() as u64)
    };
    let (lemma_fst_off, lemma_fst_len) = append_sec(&mut payload, &fst_bytes);
    let (lex_canonical_off, lex_canonical_len) = append_sec(&mut payload, &lex_canon);
    let (lex_to_syn_off, lex_to_syn_len) = append_sec(&mut payload, &l2s);
    let (syn_csr_off, syn_csr_len) = append_sec(&mut payload, &sc);
    let (syn_lemmas_off, syn_lemmas_len) = append_sec(&mut payload, &sl);
    let (geo_nodes_off, geo_nodes_len) = append_sec(&mut payload, &gn);

    let hash = blake3::hash(&payload);
    let hdr = Nlx1Header {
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
        lex_canonical_off,
        lex_canonical_len,
        blake3_payload: *hash.as_bytes(),
    };

    let mut full = Vec::with_capacity(NLX1_HEADER_BYTES + payload.len());
    full.extend_from_slice(&hdr.encode());
    full.extend_from_slice(&payload);

    let stats = BuildStats {
        num_lexemes: num_lex,
        num_fst_keys: fst_map.len(),
        num_synsets: num_syn,
        num_syn_edges: total_edges as usize,
        num_geo_nodes: geo_nodes.len(),
        total_bytes: full.len(),
        blake3_hex: hash.to_hex().to_string(),
    };

    Ok((full, stats))
}
