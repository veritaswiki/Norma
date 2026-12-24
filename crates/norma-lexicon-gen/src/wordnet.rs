use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use norma_lexicon::{
    REL_ANTONYM, REL_DOMAIN_TOPIC, REL_HYPERNYM, REL_HYPONYM, REL_MERONYM, REL_SIMILAR,
};

#[derive(Clone, Debug)]
pub struct ParsedSynset {
    pub pos_code: u8,
    pub lex_filenum: u8,
    pub lemmas: Vec<String>,
    pub raw_ptrs: Vec<(u8, u8, u32)>,
}

pub struct WordNetData {
    pub synsets: Vec<ParsedSynset>,
    pub key_to_syn_id: BTreeMap<(u8, u32), u32>,
    pub exc_map: BTreeMap<String, String>,
    pub lemma_pos: BTreeMap<String, u8>,
}

const DATA_FILES: &[(&str, u8)] = &[
    ("data.noun", 0),
    ("data.verb", 1),
    ("data.adj", 2),
    ("data.adv", 3),
];

const EXC_FILES: &[&str] = &["noun.exc", "verb.exc", "adj.exc", "adv.exc"];

pub fn parse_wordnet(oewn_dir: &Path) -> io::Result<WordNetData> {
    let mut synsets = Vec::with_capacity(120_000);
    let mut key_to_syn_id = BTreeMap::new();
    let mut lemma_pos = BTreeMap::new();

    for &(fname, pos_code) in DATA_FILES {
        let path = oewn_dir.join(fname);
        let content = fs::read_to_string(&path)?;
        for line in content.lines() {
            if line.is_empty() || line.starts_with(' ') {
                continue;
            }
            let main_part = line.split('|').next().unwrap_or("");
            let mut toks = main_part.split_whitespace();
            let Some(off_s) = toks.next() else {
                continue;
            };
            let Ok(offset) = off_s.parse::<u32>() else {
                continue;
            };
            let lex_filenum = toks
                .next()
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(0);
            let _ss_type = toks.next();
            let w_cnt = toks
                .next()
                .and_then(|s| usize::from_str_radix(s, 16).ok())
                .unwrap_or(0);
            let mut lemmas = Vec::with_capacity(w_cnt);
            for _ in 0..w_cnt {
                let Some(raw_w) = toks.next() else {
                    break;
                };
                let _lex_id = toks.next();
                let cleaned = normalize_wn_lemma(raw_w);
                if !cleaned.is_empty() && cleaned.len() <= 64 {
                    lemma_pos
                        .entry(cleaned.clone())
                        .and_modify(|m| *m |= 1u8 << pos_code)
                        .or_insert(1u8 << pos_code);
                    if !lemmas.contains(&cleaned) {
                        lemmas.push(cleaned);
                    }
                }
            }
            let p_cnt = toks
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let mut raw_ptrs = Vec::with_capacity(p_cnt);
            for _ in 0..p_cnt {
                let Some(sym) = toks.next() else {
                    break;
                };
                let Some(tgt_off_s) = toks.next() else {
                    break;
                };
                let Some(tgt_pos_s) = toks.next() else {
                    break;
                };
                let _src_tgt = toks.next();
                if let (Some(rel), Ok(tgt_off), Some(tgt_pos)) = (
                    map_ptr_symbol(sym),
                    tgt_off_s.parse::<u32>(),
                    map_pos_char(tgt_pos_s),
                ) {
                    raw_ptrs.push((rel, tgt_pos, tgt_off));
                }
            }
            let syn_id = synsets.len() as u32;
            key_to_syn_id.insert((pos_code, offset), syn_id);
            synsets.push(ParsedSynset {
                pos_code,
                lex_filenum,
                lemmas,
                raw_ptrs,
            });
        }
    }

    let mut exc_map = BTreeMap::new();
    for &fname in EXC_FILES {
        let path = oewn_dir.join(fname);
        if !path.is_file() {
            continue;
        }
        let content = fs::read_to_string(&path)?;
        for line in content.lines() {
            let mut parts = line.split_whitespace();
            let Some(inflected) = parts.next() else {
                continue;
            };
            let Some(base) = parts.next() else {
                continue;
            };
            let inf = normalize_wn_lemma(inflected);
            let b = normalize_wn_lemma(base);
            if !inf.is_empty() && !b.is_empty() && inf != b {
                exc_map.entry(inf).or_insert(b);
            }
        }
    }

    Ok(WordNetData {
        synsets,
        key_to_syn_id,
        exc_map,
        lemma_pos,
    })
}

pub fn generate_regular_inflections(
    lemma_pos: &BTreeMap<String, u8>,
    existing_canonical: &BTreeSet<String>,
    exc_map: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (inf, base) in exc_map {
        out.insert(inf.clone(), base.clone());
    }
    let mut add = |surface: String, lemma: &str| {
        if surface.len() >= 3
            && surface.len() <= 64
            && surface != lemma
            && !existing_canonical.contains(&surface)
        {
            out.entry(surface).or_insert_with(|| lemma.to_string());
        }
    };

    for (lemma, &pos_mask) in lemma_pos {
        if lemma.contains(' ') || !lemma.bytes().all(|b| b.is_ascii_lowercase()) || lemma.len() < 3
        {
            continue;
        }
        if (pos_mask & (1 << 0)) != 0 {
            for pl in pluralize_noun(lemma) {
                add(pl, lemma);
            }
        }
        if (pos_mask & (1 << 1)) != 0 {
            for form in inflect_verb(lemma) {
                add(form, lemma);
            }
        }
        if (pos_mask & (1 << 2)) != 0 && lemma.len() <= 10 {
            for form in inflect_adj(lemma) {
                add(form, lemma);
            }
        }
    }
    out
}

fn pluralize_noun(w: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    if w.ends_with("ch")
        || w.ends_with("sh")
        || w.ends_with('s')
        || w.ends_with('x')
        || w.ends_with('z')
    {
        out.push(format!("{w}es"));
    } else if let Some(stem) = w
        .strip_suffix('y')
        .filter(|_| !ends_with_vowel_before_last(w))
    {
        out.push(format!("{stem}ies"));
    } else {
        out.push(format!("{w}s"));
    }
    out
}

fn inflect_verb(w: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    if let Some(stem) = w.strip_suffix('e').filter(|_| !w.ends_with("ee")) {
        out.push(format!("{w}s"));
        out.push(format!("{w}d"));
        out.push(format!("{stem}ing"));
    } else if let Some(stem) = w
        .strip_suffix('y')
        .filter(|_| !ends_with_vowel_before_last(w))
    {
        out.push(format!("{stem}ies"));
        out.push(format!("{stem}ied"));
        out.push(format!("{w}ing"));
    } else {
        if w.ends_with("ch")
            || w.ends_with("sh")
            || w.ends_with('s')
            || w.ends_with('x')
            || w.ends_with('z')
            || w.ends_with('o')
        {
            out.push(format!("{w}es"));
        } else {
            out.push(format!("{w}s"));
        }
        out.push(format!("{w}ed"));
        out.push(format!("{w}ing"));
        if should_double_final_consonant(w) {
            if let Some(last) = w.chars().last() {
                out.push(format!("{w}{last}ed"));
                out.push(format!("{w}{last}ing"));
            }
        }
    }
    out
}

fn inflect_adj(w: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    if w.ends_with('e') {
        out.push(format!("{w}r"));
        out.push(format!("{w}st"));
    } else if let Some(stem) = w
        .strip_suffix('y')
        .filter(|_| !ends_with_vowel_before_last(w))
    {
        out.push(format!("{stem}ier"));
        out.push(format!("{stem}iest"));
    } else {
        out.push(format!("{w}er"));
        out.push(format!("{w}est"));
    }
    out
}

fn ends_with_vowel_before_last(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() >= 2 && matches!(b[b.len() - 2], b'a' | b'e' | b'i' | b'o' | b'u')
}

fn should_double_final_consonant(w: &str) -> bool {
    let b = w.as_bytes();
    if b.len() < 3 || b.len() > 7 {
        return false;
    }
    let last = b[b.len() - 1];
    let prev = b[b.len() - 2];
    let prev2 = b[b.len() - 3];
    let is_v = |c: u8| matches!(c, b'a' | b'e' | b'i' | b'o' | b'u');
    !is_v(last)
        && !matches!(last, b'w' | b'x' | b'y')
        && is_v(prev)
        && !is_v(prev2)
}

fn normalize_wn_lemma(raw: &str) -> String {
    let stripped = raw.split('(').next().unwrap_or(raw);
    stripped.replace('_', " ").trim().to_ascii_lowercase()
}

fn map_pos_char(s: &str) -> Option<u8> {
    match s {
        "n" => Some(0),
        "v" => Some(1),
        "a" | "s" => Some(2),
        "r" => Some(3),
        _ => None,
    }
}

fn map_ptr_symbol(sym: &str) -> Option<u8> {
    match sym {
        "@" | "@i" => Some(REL_HYPERNYM),
        "~" | "~i" => Some(REL_HYPONYM),
        "&" | "=" | "+" | "^" | "\\" => Some(REL_SIMILAR),
        ";c" | "-c" | ";r" | ";u" => Some(REL_DOMAIN_TOPIC),
        "#m" | "#s" | "#p" | "%m" | "%s" | "%p" => Some(REL_MERONYM),
        "!" => Some(REL_ANTONYM),
        _ => None,
    }
}
