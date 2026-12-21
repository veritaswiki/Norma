use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use norma_lexicon::{GEO_LEVEL_ADMIN1, GEO_LEVEL_CITY, GEO_LEVEL_CONTINENT, GEO_LEVEL_COUNTRY};

#[derive(Clone, Debug)]
pub struct RawGeoNode {
    pub canonical_name: String,
    pub aliases: Vec<String>,
    pub parent_idx: Option<usize>,
    pub level: u8,
    pub continent: u8,
    pub country_iso2: [u8; 2],
    pub population_log_q8: u16,
}

const CONTINENTS: &[(&str, &str, u8)] = &[
    ("AF", "africa", 1),
    ("AS", "asia", 2),
    ("EU", "europe", 3),
    ("NA", "north america", 4),
    ("OC", "oceania", 5),
    ("SA", "south america", 6),
    ("AN", "antarctica", 7),
];

pub fn parse_geonames(geo_dir: &Path) -> io::Result<Vec<RawGeoNode>> {
    let mut nodes: Vec<RawGeoNode> = Vec::with_capacity(60_000);
    let mut cont_idx: BTreeMap<&str, (usize, u8)> = BTreeMap::new();
    for &(code, name, cid) in CONTINENTS {
        let idx = nodes.len();
        cont_idx.insert(code, (idx, cid));
        nodes.push(RawGeoNode {
            canonical_name: name.to_string(),
            aliases: Vec::new(),
            parent_idx: None,
            level: GEO_LEVEL_CONTINENT,
            continent: cid,
            country_iso2: [0, 0],
            population_log_q8: 6000,
        });
    }

    let mut country_idx: BTreeMap<String, (usize, u8, [u8; 2])> = BTreeMap::new();
    let country_path = geo_dir.join("countryInfo.txt");
    if country_path.is_file() {
        let content = fs::read_to_string(&country_path)?;
        for line in content.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 9 {
                continue;
            }
            let iso2_str = cols[0].trim();
            if iso2_str.len() != 2 {
                continue;
            }
            let iso2_b = iso2_str.as_bytes();
            let iso2 = [
                iso2_b[0].to_ascii_lowercase(),
                iso2_b[1].to_ascii_lowercase(),
            ];
            let name = normalize_geo_name(cols[4]);
            if name.is_empty() {
                continue;
            }
            let pop = cols[7].trim().parse::<u64>().unwrap_or(0);
            let cont_code = cols[8].trim();
            let (p_idx, cid) = cont_idx.get(cont_code).copied().unwrap_or((0, 0));
            let idx = nodes.len();
            let mut aliases = Vec::new();
            let iso3 = cols.get(1).copied().unwrap_or("").trim().to_ascii_lowercase();
            if iso3.len() == 3 {
                aliases.push(iso3);
            }
            nodes.push(RawGeoNode {
                canonical_name: name,
                aliases,
                parent_idx: if cid > 0 { Some(p_idx) } else { None },
                level: GEO_LEVEL_COUNTRY,
                continent: cid,
                country_iso2: iso2,
                population_log_q8: pop_to_log_q8(pop).saturating_add(512),
            });
            country_idx.insert(iso2_str.to_ascii_uppercase(), (idx, cid, iso2));
        }
    }

    let mut admin1_idx: BTreeMap<String, usize> = BTreeMap::new();
    let admin1_path = geo_dir.join("admin1CodesASCII.txt");
    if admin1_path.is_file() {
        let content = fs::read_to_string(&admin1_path)?;
        for line in content.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 3 {
                continue;
            }
            let code_key = cols[0].trim();
            let Some((cc, _a1)) = code_key.split_once('.') else {
                continue;
            };
            let Some(&(c_idx, cid, iso2)) = country_idx.get(cc) else {
                continue;
            };
            let name = normalize_geo_name(cols[2]);
            if name.is_empty() {
                continue;
            }
            let idx = nodes.len();
            let mut aliases = Vec::new();
            let alt = normalize_geo_name(cols[1]);
            if !alt.is_empty() && alt != name {
                aliases.push(alt);
            }
            nodes.push(RawGeoNode {
                canonical_name: name,
                aliases,
                parent_idx: Some(c_idx),
                level: GEO_LEVEL_ADMIN1,
                continent: cid,
                country_iso2: iso2,
                population_log_q8: 1200,
            });
            admin1_idx.insert(code_key.to_string(), idx);
        }
    }

    let cities_path = geo_dir.join("cities5000.txt");
    if cities_path.is_file() {
        let content = fs::read_to_string(&cities_path)?;
        for line in content.lines() {
            if line.is_empty() {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 15 {
                continue;
            }
            let cc = cols[8].trim();
            let Some(&(c_idx, cid, iso2)) = country_idx.get(cc) else {
                continue;
            };
            let ascii_name = normalize_geo_name(cols[2]);
            let utf_name = normalize_geo_name(cols[1]);
            let canonical = if !ascii_name.is_empty() {
                ascii_name
            } else {
                utf_name.clone()
            };
            if canonical.len() < 3 || canonical.len() > 48 {
                continue;
            }
            let a1_code = cols[10].trim();
            let parent = if !a1_code.is_empty() {
                let key = format!("{cc}.{a1_code}");
                admin1_idx.get(&key).copied().or(Some(c_idx))
            } else {
                Some(c_idx)
            };
            let pop = cols[14].trim().parse::<u64>().unwrap_or(0);
            let mut aliases = Vec::new();
            if !utf_name.is_empty() && utf_name != canonical && utf_name.len() <= 48 {
                aliases.push(utf_name);
            }
            if pop >= 100_000 {
                for raw_alt in cols[3].split(',').take(8) {
                    let alt = normalize_geo_name(raw_alt);
                    if alt.len() >= 3
                        && alt.len() <= 40
                        && alt != canonical
                        && alt.is_ascii()
                        && !aliases.contains(&alt)
                    {
                        aliases.push(alt);
                    }
                }
            }
            nodes.push(RawGeoNode {
                canonical_name: canonical,
                aliases,
                parent_idx: parent,
                level: GEO_LEVEL_CITY,
                continent: cid,
                country_iso2: iso2,
                population_log_q8: pop_to_log_q8(pop),
            });
        }
    }

    Ok(nodes)
}

fn normalize_geo_name(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn pop_to_log_q8(pop: u64) -> u16 {
    if pop == 0 {
        return 0;
    }
    let lg = (pop as f64).ln() * 256.0;
    (lg.round() as u32).min(u32::from(u16::MAX)) as u16
}
