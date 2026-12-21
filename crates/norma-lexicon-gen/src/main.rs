#![forbid(unsafe_code)]

mod curated;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use norma_lexicon::{
    GeoLevel, GeoNode, LexemeSynRef, NO_GEO_PARENT, Nlx1Builder, Nlx1Lexicon, RelKind, SurfaceKind,
    SynsetEdge, normalize_key,
};

struct RawSynset {
    key: (u8, u32),
    lemmas: Vec<String>,
    ptrs: Vec<(u8, (u8, u32))>,
}

fn pos_char_to_code(c: &str) -> Option<u8> {
    match c {
        "n" => Some(0),
        "v" => Some(1),
        "a" | "s" => Some(2),
        "r" => Some(3),
        _ => None,
    }
}

fn ptr_sym_to_rel(sym: &str) -> Option<RelKind> {
    match sym {
        "@" | "@i" => Some(RelKind::Hypernym),
        "~" | "~i" => Some(RelKind::Hyponym),
        "#m" | "#s" | "#p" => Some(RelKind::Holonym),
        "%m" | "%s" | "%p" => Some(RelKind::Meronym),
        "+" => Some(RelKind::Derivation),
        "*" => Some(RelKind::Entailment),
        ";c" | "-c" => Some(RelKind::DomainTopic),
        "&" | "^" => Some(RelKind::Similar),
        _ => None,
    }
}

fn parse_wndb_data_file(path: &Path, pos_code: u8, out: &mut Vec<RawSynset>) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    for line_res in reader.lines() {
        let line = line_res.map_err(|e| format!("read {}: {e}", path.display()))?;
        if line.starts_with(' ') || line.is_empty() {
            continue;
        }
        let body = line.split('|').next().unwrap_or("");
        let mut toks = body.split_ascii_whitespace();
        let Some(off_s) = toks.next() else { continue };
        let Ok(off) = off_s.parse::<u32>() else {
            continue;
        };
        let _lex_file = toks.next();
        let _ss_type = toks.next();
        let Some(w_cnt_s) = toks.next() else { continue };
        let Ok(w_cnt) = usize::from_str_radix(w_cnt_s, 16) else {
            continue;
        };
        let mut lemmas = Vec::with_capacity(w_cnt);
        for _ in 0..w_cnt {
            let Some(word) = toks.next() else { break };
            let _lex_id = toks.next();
            let clean = word.split('(').next().unwrap_or(word);
            let norm = normalize_key(clean);
            if !norm.is_empty() && norm.len() <= 48 {
                lemmas.push(norm);
            }
        }
        let Some(p_cnt_s) = toks.next() else { continue };
        let Ok(p_cnt) = p_cnt_s.parse::<usize>() else {
            continue;
        };
        let mut ptrs = Vec::new();
        for _ in 0..p_cnt {
            let (Some(sym), Some(t_off_s), Some(t_pos_s), Some(_src_tgt)) =
                (toks.next(), toks.next(), toks.next(), toks.next())
            else {
                break;
            };
            if let (Some(rel), Ok(t_off), Some(t_pos)) = (
                ptr_sym_to_rel(sym),
                t_off_s.parse::<u32>(),
                pos_char_to_code(t_pos_s),
            ) {
                ptrs.push((rel as u8, (t_pos, t_off)));
            }
        }
        out.push(RawSynset {
            key: (pos_code, off),
            lemmas,
            ptrs,
        });
    }
    Ok(())
}

fn parse_wndb_index_file(
    path: &Path,
    pos_code: u8,
    syn_map: &BTreeMap<(u8, u32), u32>,
    builder: &mut Nlx1Builder,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    for line_res in reader.lines() {
        let line = line_res.map_err(|e| format!("read {}: {e}", path.display()))?;
        if line.starts_with(' ') || line.is_empty() {
            continue;
        }
        let mut toks = line.split_ascii_whitespace();
        let Some(lemma_raw) = toks.next() else {
            continue;
        };
        let _pos = toks.next();
        let Some(syn_cnt_s) = toks.next() else {
            continue;
        };
        let Ok(syn_cnt) = syn_cnt_s.parse::<usize>() else {
            continue;
        };
        let Some(p_cnt_s) = toks.next() else { continue };
        let Ok(p_cnt) = p_cnt_s.parse::<usize>() else {
            continue;
        };
        for _ in 0..p_cnt {
            let _ = toks.next();
        }
        let _sense_cnt = toks.next();
        let _tagsense_cnt = toks.next();
        let norm = normalize_key(lemma_raw);
        if norm.is_empty() || norm.len() > 48 {
            continue;
        }
        let lid = builder.intern_lexeme(&norm);
        let mut rank = 0u16;
        for _ in 0..syn_cnt {
            let Some(off_s) = toks.next() else { break };
            if let Ok(off) = off_s.parse::<u32>()
                && let Some(&syn_id) = syn_map.get(&(pos_code, off))
            {
                let prior_q8 = 250u16.saturating_sub(rank.saturating_mul(24)).max(32);
                builder.add_lex_syn(
                    lid,
                    LexemeSynRef {
                        syn_id,
                        pos_and_rank: LexemeSynRef::pack_pos_rank(pos_code, rank),
                        prior_q8,
                    },
                );
                rank = rank.saturating_add(1);
            }
        }
        add_regular_inflections(builder, &norm, lid, pos_code);
    }
    Ok(())
}

fn add_regular_inflections(builder: &mut Nlx1Builder, lemma: &str, lid: u32, pos_code: u8) {
    if lemma.contains(' ') || lemma.len() < 3 || !lemma.bytes().all(|b| b.is_ascii_lowercase()) {
        return;
    }
    match pos_code {
        0 => {
            if lemma.ends_with('s')
                || lemma.ends_with('x')
                || lemma.ends_with('z')
                || lemma.ends_with("ch")
                || lemma.ends_with("sh")
            {
                builder.add_surface(&format!("{lemma}es"), lid, SurfaceKind::Inflection);
            } else if let Some(stem) = lemma.strip_suffix('y')
                && lemma.len() >= 4
                && !is_vowel(lemma.as_bytes()[lemma.len() - 2])
            {
                builder.add_surface(&format!("{stem}ies"), lid, SurfaceKind::Inflection);
            } else {
                builder.add_surface(&format!("{lemma}s"), lid, SurfaceKind::Inflection);
            }
        }
        1 => {
            if let Some(stem) = lemma.strip_suffix('e') {
                builder.add_surface(&format!("{lemma}s"), lid, SurfaceKind::Inflection);
                builder.add_surface(&format!("{lemma}d"), lid, SurfaceKind::Inflection);
                if !lemma.ends_with("ee") {
                    builder.add_surface(&format!("{stem}ing"), lid, SurfaceKind::Inflection);
                }
            } else if let Some(stem) = lemma.strip_suffix('y')
                && lemma.len() >= 4
                && !is_vowel(lemma.as_bytes()[lemma.len() - 2])
            {
                builder.add_surface(&format!("{stem}ies"), lid, SurfaceKind::Inflection);
                builder.add_surface(&format!("{stem}ied"), lid, SurfaceKind::Inflection);
                builder.add_surface(&format!("{lemma}ing"), lid, SurfaceKind::Inflection);
            } else {
                builder.add_surface(&format!("{lemma}s"), lid, SurfaceKind::Inflection);
                builder.add_surface(&format!("{lemma}ed"), lid, SurfaceKind::Inflection);
                builder.add_surface(&format!("{lemma}ing"), lid, SurfaceKind::Inflection);
            }
        }
        2 if lemma.len() <= 8 => {
            if lemma.ends_with('e') {
                builder.add_surface(&format!("{lemma}r"), lid, SurfaceKind::Inflection);
                builder.add_surface(&format!("{lemma}st"), lid, SurfaceKind::Inflection);
            } else if let Some(stem) = lemma.strip_suffix('y')
                && lemma.len() >= 4
                && !is_vowel(lemma.as_bytes()[lemma.len() - 2])
            {
                builder.add_surface(&format!("{stem}ier"), lid, SurfaceKind::Inflection);
                builder.add_surface(&format!("{stem}iest"), lid, SurfaceKind::Inflection);
            } else {
                builder.add_surface(&format!("{lemma}er"), lid, SurfaceKind::Inflection);
                builder.add_surface(&format!("{lemma}est"), lid, SurfaceKind::Inflection);
            }
        }
        _ => {}
    }
}

#[inline]
fn is_vowel(b: u8) -> bool {
    matches!(b, b'a' | b'e' | b'i' | b'o' | b'u')
}

fn parse_wndb_exc_file(path: &Path, builder: &mut Nlx1Builder) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    for line_res in reader.lines() {
        let line = line_res.map_err(|e| format!("read {}: {e}", path.display()))?;
        let mut toks = line.split_ascii_whitespace();
        let (Some(inflected), Some(base)) = (toks.next(), toks.next()) else {
            continue;
        };
        let norm_inf = normalize_key(inflected);
        let norm_base = normalize_key(base);
        if norm_inf.is_empty() || norm_base.is_empty() || norm_inf == norm_base {
            continue;
        }
        let lid = builder.intern_lexeme(&norm_base);
        builder.add_surface(&norm_inf, lid, SurfaceKind::Inflection);
    }
    Ok(())
}

fn continent_code_to_u8(code: &str) -> (u8, &'static str) {
    match code {
        "AF" => (0, "africa"),
        "AN" => (1, "antarctica"),
        "AS" => (2, "asia"),
        "EU" => (3, "europe"),
        "NA" => (4, "north america"),
        "OC" => (5, "oceania"),
        "SA" => (6, "south america"),
        _ => (7, "world"),
    }
}

fn parse_geonames(geo_dir: &Path, builder: &mut Nlx1Builder) -> Result<(), String> {
    let mut continent_gids: BTreeMap<u8, u32> = BTreeMap::new();
    for code in ["AF", "AN", "AS", "EU", "NA", "OC", "SA"] {
        let (cid, cname) = continent_code_to_u8(code);
        let lid = builder.intern_lexeme(cname);
        let gid = builder.add_geo_node(GeoNode {
            lex_id: lid,
            parent_geo_id: NO_GEO_PARENT,
            level: GeoLevel::Continent as u8,
            country_iso2: *b"  ",
            continent: cid,
        });
        continent_gids.insert(cid, gid);
    }

    let mut country_gids: BTreeMap<String, (u32, [u8; 2], u8)> = BTreeMap::new();
    let country_path = geo_dir.join("countryInfo.txt");
    if country_path.is_file() {
        let f = File::open(&country_path).map_err(|e| format!("open countryInfo: {e}"))?;
        for line_res in BufReader::new(f).lines() {
            let line = line_res.map_err(|e| format!("read countryInfo: {e}"))?;
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 9 {
                continue;
            }
            let iso = cols[0].trim();
            let name = normalize_key(cols[4]);
            let (cont_id, _) = continent_code_to_u8(cols[8].trim());
            if iso.len() != 2 || name.is_empty() {
                continue;
            }
            let iso_bytes = [iso.as_bytes()[0], iso.as_bytes()[1]];
            let parent = continent_gids
                .get(&cont_id)
                .copied()
                .unwrap_or(NO_GEO_PARENT);
            let lid = builder.intern_lexeme(&name);
            let gid = builder.add_geo_node(GeoNode {
                lex_id: lid,
                parent_geo_id: parent,
                level: GeoLevel::Country as u8,
                country_iso2: iso_bytes,
                continent: cont_id,
            });
            country_gids.insert(iso.to_owned(), (gid, iso_bytes, cont_id));
        }
    }

    let mut admin1_gids: BTreeMap<String, u32> = BTreeMap::new();
    let admin1_path = geo_dir.join("admin1CodesASCII.txt");
    if admin1_path.is_file() {
        let f = File::open(&admin1_path).map_err(|e| format!("open admin1: {e}"))?;
        for line_res in BufReader::new(f).lines() {
            let line = line_res.map_err(|e| format!("read admin1: {e}"))?;
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 3 {
                continue;
            }
            let key = cols[0].trim();
            let iso = key.split('.').next().unwrap_or("");
            let Some(&(cgid, iso_bytes, cont_id)) = country_gids.get(iso) else {
                continue;
            };
            let ascii_name = normalize_key(cols[2]);
            if ascii_name.is_empty() || ascii_name.len() > 48 {
                continue;
            }
            let lid = builder.intern_lexeme(&ascii_name);
            let gid = builder.add_geo_node(GeoNode {
                lex_id: lid,
                parent_geo_id: cgid,
                level: GeoLevel::Admin1 as u8,
                country_iso2: iso_bytes,
                continent: cont_id,
            });
            admin1_gids.insert(key.to_owned(), gid);
        }
    }

    let cities_path = geo_dir.join("cities5000.txt");
    if cities_path.is_file() {
        let f = File::open(&cities_path).map_err(|e| format!("open cities5000: {e}"))?;
        let mut rows: Vec<(u64, String, String, String)> = Vec::new();
        for line_res in BufReader::new(f).lines() {
            let line = line_res.map_err(|e| format!("read cities5000: {e}"))?;
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 15 {
                continue;
            }
            let ascii_name = normalize_key(cols[2]);
            if ascii_name.len() < 3 || ascii_name.len() > 40 {
                continue;
            }
            let iso = cols[8].trim().to_owned();
            let admin1 = cols[10].trim().to_owned();
            let pop = cols[14].trim().parse::<u64>().unwrap_or(0);
            rows.push((pop, ascii_name, iso, admin1));
        }
        rows.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        for (_, city_name, iso, admin1) in rows {
            let Some(&(cgid, iso_bytes, cont_id)) = country_gids.get(&iso) else {
                continue;
            };
            let admin_key = format!("{iso}.{admin1}");
            let parent = admin1_gids.get(&admin_key).copied().unwrap_or(cgid);
            let lid = builder.intern_lexeme(&city_name);
            builder.add_geo_node(GeoNode {
                lex_id: lid,
                parent_geo_id: parent,
                level: GeoLevel::City as u8,
                country_iso2: iso_bytes,
                continent: cont_id,
            });
        }
    }

    Ok(())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let mut oewn_dir = PathBuf::from(".local_cache/nlx1-sources/oewn/oewn2026-plus");
    let mut geo_dir = PathBuf::from(".local_cache/nlx1-sources/geonames");
    let mut out_path = PathBuf::from(".local_cache/norma_lexicon_v3.nlx");

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--oewn" if i + 1 < args.len() => {
                oewn_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--geonames" if i + 1 < args.len() => {
                geo_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out_path = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            _ => i += 1,
        }
    }

    let mut builder = Nlx1Builder::new();

    curated::apply_curated_layers(&mut builder);

    let mut raw_synsets = Vec::with_capacity(125_000);
    for (fname, pos_code) in [
        ("data.noun", 0u8),
        ("data.verb", 1u8),
        ("data.adj", 2u8),
        ("data.adv", 3u8),
    ] {
        parse_wndb_data_file(&oewn_dir.join(fname), pos_code, &mut raw_synsets)?;
    }

    let mut syn_map: BTreeMap<(u8, u32), u32> = BTreeMap::new();
    for rs in &raw_synsets {
        let mut head_ids = Vec::with_capacity(rs.lemmas.len());
        for lm in &rs.lemmas {
            head_ids.push(builder.intern_lexeme(lm));
        }
        let sid = builder.alloc_synset(head_ids);
        syn_map.insert(rs.key, sid);
    }

    for rs in &raw_synsets {
        let Some(&src_syn) = syn_map.get(&rs.key) else {
            continue;
        };
        for &(rel_kind, tgt_key) in &rs.ptrs {
            if let Some(&target_syn) = syn_map.get(&tgt_key) {
                builder.add_syn_edge(
                    src_syn,
                    SynsetEdge {
                        target_syn,
                        rel_kind,
                        weight_q8: 200,
                        depth_hint: 1,
                    },
                );
            }
        }
    }

    for (fname, pos_code) in [
        ("index.noun", 0u8),
        ("index.verb", 1u8),
        ("index.adj", 2u8),
        ("index.adv", 3u8),
    ] {
        parse_wndb_index_file(&oewn_dir.join(fname), pos_code, &syn_map, &mut builder)?;
    }

    for fname in ["noun.exc", "verb.exc", "adj.exc", "adv.exc"] {
        parse_wndb_exc_file(&oewn_dir.join(fname), &mut builder)?;
    }

    parse_geonames(&geo_dir, &mut builder)?;

    let lex_cnt = builder.lexeme_count();
    let syn_cnt = builder.synset_count();
    let geo_cnt = builder.geo_count();
    let surf_cnt = builder.surface_count();

    let bytes = builder.build_bytes().map_err(|e| e.to_string())?;
    let file_hash = blake3::hash(&bytes);

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
    }
    fs::write(&out_path, &bytes).map_err(|e| format!("write {}: {e}", out_path.display()))?;

    let verified = Nlx1Lexicon::open_mmap_verified(&out_path).map_err(|e| e.to_string())?;
    println!(
        "NLX1 built: {} ({} bytes) | lexemes={} surfaces={} synsets={} geo={} | blake3={}",
        out_path.display(),
        bytes.len(),
        lex_cnt,
        surf_cnt,
        syn_cnt,
        geo_cnt,
        file_hash.to_hex()
    );
    let _ = verified.header();
    Ok(())
}
