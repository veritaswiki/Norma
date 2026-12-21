# Third-party notices

This source tree contains dependency references, not vendored Cargo packages. `Cargo.lock` fixes each version and registry checksum. The following are available license choices for these versions, not a change to their upstream licenses.

| License choice | Locked crates |
| --- | --- |
| [MIT](licenses/MIT-BurntSushi.txt) | aho-corasick 1.1.5, fst 0.4.7, memchr 2.8.3 |
| [Apache-2.0](LICENSE) | arc-swap 1.9.5, arrayvec 0.7.9, blake3 1.8.9, cc 1.12.0, cfg-if 1.0.5, constant_time_eq 0.6.2, cpufeatures 0.3.1, find-msvc-tools 0.1.16, libc 0.2.189, regex 1.13.2, regex-automata 0.4.19, regex-syntax 0.8.12, rustversion 1.0.23, shlex 2.0.1 |

`regex-syntax` also supplies a [Unicode data notice](licenses/Unicode.txt). Check the actual dependency graph, runtime, copyright notices and package contents before redistributing binaries or vendored sources. These files are not a binary release manifest.

## Sources of the built-in tables

The Rust source includes selected labels and relationships. Their upstream terms still apply. Cargo builds from the checked-in tables without downloading these inputs.

| Input | Terms and transformation |
| --- | --- |
| [Natural Earth 5.1.2](https://github.com/nvkelso/natural-earth-vector/tree/v5.1.2/geojson), 1:10m countries and populated places | [Public domain](https://www.naturalearthdata.com/about/terms-of-use/). We join places to administrative units, normalize names and derive parent links and bilingual names. |
| [Botocore 1.40.0](https://github.com/boto/botocore/blob/1.40.0/botocore/data/endpoints.json) | [Apache-2.0](LICENSE). We converted the standard `aws` partition's region descriptions to location links in `geo_hierarchy_table.rs`. [NOTICE](NOTICE) retains the applicable upstream credit. No vendored HTTP libraries are included. |
| [Unicode Emoji 17.0](https://www.unicode.org/Public/17.0.0/emoji/emoji-test.txt) and [CLDR 48](https://github.com/unicode-org/cldr/tree/release-48/common/annotations) | [Unicode-3.0](licenses/Unicode-3.0.txt) under the [Unicode data terms](https://www.unicode.org/copyright.html). Emoji data © 2025 Unicode®, Inc. CLDR annotations © 1991–2025 Unicode, Inc. We derive search categories and Chinese labels from text data only. No glyphs, artwork or fonts are distributed. |
| [GitHub Linguist 9.0.0](https://github.com/github-linguist/linguist/tree/v9.0.0/lib/linguist) | [MIT](licenses/MIT-Linguist.txt). We intersect the popular list with programming languages and retain alphabetic names of at least three characters. |

The geographic fallback uses six inhabited continents and admin-0 records with a UN or ISO code. `Country` means an admin-0 lookup unit, including some territories. This is neither an official gazetteer nor a position on sovereignty. Names and population estimates reflect the source version. We take the shorter of `NAME_LONG` and `ADMIN`, include `NAME_ZH` where available, and add the `ADM1NAME` layer for Australia, Canada, China and the US. We include capitals (`ADM0CAP`) and places with `POP_MAX` ≥ 1,000,000. Country and region keys take priority over city keys. Ties between cities prefer greater population, then smaller Natural Earth ID. For a romanized city name shared by multiple regions in one country, we omit the region step. Cloud labels use the parenthesized location, resolving “Central” to the country and dropping the northern qualifier for US states.

For the optional pack generator we pair country and unambiguous capital labels and use fully qualified emoji in 12 subgroups with single-word English CLDR short names. We exclude generic labels, accessories, imaginary animals and other mismatches listed in [the generator](scripts/generate-tables.py). We derive meat terms from the poultry leg, cut of meat and bacon keywords. We drop ambiguous Chinese translations. Categories and terms sort lexically; geographic matches take priority in the static fallback. A query can expand to only part of a large category.

`curated.rs` adds project-defined shortcuts for command-line terms and favorites. Two sets of topic hints connect related words without asserting a subtype. They use facts about [indoor allergens](https://www.epa.gov/asthma/asthma-triggers-gain-control) and [dance forms](https://www.arts.gov/sites/default/files/2012-sppa-feb2015.pdf) (NEA report 58, figures 2-1 and 6-11). No dictionary entries, report text or survey records are included. The associations are retrieval hints, not medical advice.

### Reproduce the Rust tables

Use Bash, curl, Python 3.9+ and rustfmt (edition 2024) from the source root. The script checks all eight SHA-256 digests before generating `crates/norma-core/src/geo_hierarchy_table.rs` and `crates/norma-lexicon-gen/src/vocabulary.rs`. It reads no prior tables or optional word packs.

```bash
set -eu
inputs=$(mktemp -d)
raw=https://raw.githubusercontent.com
for f in ne_10m_admin_0_countries.geojson ne_10m_populated_places.geojson; do
  curl -fsSL "$raw/nvkelso/natural-earth-vector/v5.1.2/geojson/$f" -o "$inputs/$f"
done
for f in en.xml zh.xml; do
  curl -fsSL "$raw/unicode-org/cldr/release-48/common/annotations/$f" -o "$inputs/$f"
done
for f in languages.yml popular.yml; do
  curl -fsSL "$raw/github-linguist/linguist/v9.0.0/lib/linguist/$f" -o "$inputs/$f"
done
curl -fsSL "$raw/boto/botocore/1.40.0/botocore/data/endpoints.json" -o "$inputs/endpoints.json"
curl -fsSL https://www.unicode.org/Public/17.0.0/emoji/emoji-test.txt -o "$inputs/emoji-test.txt"
python3 -B scripts/generate-tables.py "$inputs"
```

## Optional inputs are separate

No external lexicon or benchmark corpus is required by the quick start. A generated NLX1 file is a separate artifact. Preserve the notices for any included data when redistributing it.

- `norma-lexicon-gen` can read local WordNet-format files and GeoNames extracts. [Open English WordNet](https://en-word.net/) and [GeoNames](https://download.geonames.org/export/dump/readme.txt) describe [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) terms. Check the exact inputs. Preserve the applicable Princeton WordNet notice for WNDB files, upstream credits, versions, license links and a description of any transformations when redistributing derived material.
- The session parsers and evaluation tools support external formats. Examples in the tests are synthetic. Obtain separate rights for any external data and its derivatives. [LoCoMo](https://github.com/snap-research/locomo/blob/3eb6f2c585f5e1699204e3c3bdf7adc5c28cb376/LICENSE.txt) uses CC BY-NC 4.0. The [LongMemEval-cleaned dataset card](https://huggingface.co/datasets/xiaowu0162/longmemeval-cleaned/tree/98d7416c24c778c2fee6e6f3006e7a073259d48f) lists MIT. These terms are separate from Norma's source license.
