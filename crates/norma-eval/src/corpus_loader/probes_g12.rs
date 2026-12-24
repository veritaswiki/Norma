use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind, is_cjk_char};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};

use crate::harness::DeterministicRng;

use super::types::*;

pub(super) fn prepare_g12_bilingual_probes(
    mut cjk_probes: Vec<BilingualProbe>,
    mut mixed_probes: Vec<BilingualProbe>,
    seed_items: &mut Vec<BulkIngestItem>,
    rng: &mut DeterministicRng,
) -> Result<(Vec<BilingualProbe>, Vec<SpaceIsolationProbe>), String> {
    let mut probes: Vec<BilingualProbe> = Vec::with_capacity(140);

    let canonical_cjk_facts: &[(&str, &str)] = &[
        ("海镜台节点", "海镜台节点保存多条光谱线的校准记录"),
        ("参考星图", "参考星图以北方天空的冬季亮星为基准"),
        ("光栅间距", "光栅间距决定相邻衍射条纹的位置"),
        ("导星误差", "导星误差记录在每次曝光后的附表中"),
        ("冷却水流量", "冷却水流量下降时暂停长时间曝光"),
        ("视场旋转", "视场旋转补偿与赤道仪速率同时调整"),
        ("光电计数器", "光电计数器支持事件触发与定时采集"),
        ("望远镜基座", "望远镜基座使用多级减振结构"),
        ("风速报警线", "风速报警线仅在穹顶打开后生效"),
        ("方位角标记", "方位角标记用于区分东西镜筒的起始位置"),
    ];
    let mut extra_cjk_idx = 0usize;
    while cjk_probes.len() < 32 {
        let (phrase, desc) = canonical_cjk_facts[extra_cjk_idx % canonical_cjk_facts.len()];
        let suffix = extra_cjk_idx;
        let uniq_phrase = if extra_cjk_idx < canonical_cjk_facts.len() {
            phrase.to_string()
        } else {
            format!("{phrase}策略{suffix}")
        };
        let aid = format!("g12_cjk_{suffix:02}_{}", rng.hex(6));
        let mut a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("zh:topic_{suffix:02}"),
                slot: "summary".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("{uniq_phrase}：{desc}")),
            },
            WitnessKind::ToolReceipt,
        );
        a.custom_atom_id = Some(aid.clone());
        seed_items.push(BulkIngestItem::Atom(Box::new(a)));
        cjk_probes.push(BilingualProbe {
            cohort: "pure_cjk",
            space_id: "infra-lab".to_string(),
            scope: ScopeKey::global(),
            query: uniq_phrase.clone(),
            expected_substrings: vec![uniq_phrase],
            expected_atom_id: Some(aid),
            expect_channel: None,
            from_real_corpus: false,
        });
        extra_cjk_idx += 1;
    }
    probes.extend(cjk_probes);

    let required_mixed: &[(&str, &str, &str, &str)] = &[
        ("Dome控制器", "Dome", "控制器", "Dome控制器会验证闭合信号"),
        ("24119端口", "24119", "端口", "观测模拟器占用24119端口"),
        ("Cove镜头", "Cove", "镜头", "切换Cove镜头后重新调焦"),
        ("Quartz时钟", "Quartz", "时钟", "Quartz时钟提供多路脉冲"),
        ("RGB通道", "RGB", "通道", "逐个检查RGB通道的增益"),
        ("IR7光谱", "IR7", "光谱", "IR7光谱缓存等待归档"),
        (
            "FerryMap水位",
            "FerryMap",
            "水位",
            "FerryMap水位线跟随潮汐改变",
        ),
        (
            "StarGrid星图",
            "StarGrid",
            "星图",
            "StarGrid星图支持任意角度旋转",
        ),
        ("Rust驱动", "Rust", "驱动", "Rust驱动连接控制台和传感器"),
        ("FFT2变换", "FFT2", "变换", "FFT2变换可用于分析周期误差"),
        ("UTC时标", "UTC", "时标", "UTC时标记录曝光起点"),
        ("PNG预览", "PNG", "预览", "PNG预览保留中央区域色彩"),
    ];
    let mut m_idx = 0usize;
    while mixed_probes.len() < 32 {
        let (q_base, exp_a, exp_c, body) = required_mixed[m_idx % required_mixed.len()];
        let q = if m_idx < required_mixed.len() {
            q_base.to_string()
        } else {
            format!("{exp_a}{m_idx}{exp_c}")
        };
        let aid = format!("g12_mix_{m_idx:02}_{}", rng.hex(6));
        let mut a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("mix:topic_{m_idx:02}"),
                slot: "detail".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(if m_idx < required_mixed.len() {
                    body.to_string()
                } else {
                    format!("{body} 标识 {exp_a}{m_idx}{exp_c}")
                }),
            },
            WitnessKind::ToolReceipt,
        );
        a.custom_atom_id = Some(aid.clone());
        seed_items.push(BulkIngestItem::Atom(Box::new(a)));
        mixed_probes.push(BilingualProbe {
            cohort: "mixed_cjk_ascii",
            space_id: "infra-lab".to_string(),
            scope: ScopeKey::global(),
            query: q,
            expected_substrings: vec![exp_a.to_string(), exp_c.to_string()],
            expected_atom_id: Some(aid),
            expect_channel: None,
            from_real_corpus: false,
        });
        m_idx += 1;
    }
    probes.extend(mixed_probes);

    let voice_alias_specs: &[(&str, &str, &str, &str, &[&str])] = &[
        (
            "ir",
            "IR / 虹镜头 = Cove 7 Iris",
            "Cove 7 Iris",
            "短曝光 批量校准 参考图像",
            &["IR", "虹镜头", "ir 短曝光", "虹镜头 批量校准"],
        ),
        (
            "ir_id",
            "虹镜头 = cove-7-iris",
            "cove-7-iris",
            "sensor_id_ir exposure_module",
            &["虹镜头 sensor_id_ir", "IR exposure_module"],
        ),
        (
            "flt",
            "FLT = Cove 7 Flint",
            "Cove 7 Flint",
            "长曝光 弱光成像",
            &["FLT", "FLT 长曝光", "flt 弱光成像"],
        ),
        (
            "vela",
            "VE LA / Vella = Vela",
            "Vela",
            "风速测定 转台警报",
            &["VE LA", "Vella", "VE LA 风速测定", "Vella 转台警报"],
        ),
        (
            "reef",
            "R MAX 3.2 = Reef Max 3.2",
            "Reef Max 3.2",
            "定时取样 dark_frame",
            &["R MAX 3.2", "R MAX 3.2 定时取样", "r max 3.2 dark_frame"],
        ),
        (
            "grid",
            "星图仪 = StarGrid",
            "StarGrid",
            "天球坐标 guide_display",
            &["星图仪", "星图仪 天球坐标", "星图仪 guide_display"],
        ),
        (
            "brine",
            "海镜台 = brinelab",
            "brinelab",
            "双镜拓扑 station_host",
            &["海镜台", "海镜台 双镜拓扑", "海镜台 station_host"],
        ),
    ];

    for (slug, def_text, canonical_target, domain_cues, queries) in voice_alias_specs {
        let alias_def_atom = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("alias:g12_{slug}"),
                slot: "canonical".to_string(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal((*def_text).to_string()),
            },
            WitnessKind::ToolReceipt,
        );
        seed_items.push(BulkIngestItem::Atom(Box::new(alias_def_atom)));

        let target_cue = format!("canon_{slug}_{}", rng.hex(4));
        let target_aid = format!("g12_alias_tgt_{slug}_{}", rng.hex(6));
        let mut target_atom = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("entity:{slug}"),
                slot: "spec".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "{canonical_target} canonical profile {target_cue} {domain_cues}"
                )),
            },
            WitnessKind::ToolReceipt,
        );
        target_atom.custom_atom_id = Some(target_aid.clone());
        seed_items.push(BulkIngestItem::Atom(Box::new(target_atom)));

        for &q in *queries {
            probes.push(BilingualProbe {
                cohort: "voice_alias",
                space_id: "infra-lab".to_string(),
                scope: ScopeKey::global(),
                query: q.to_string(),
                expected_substrings: vec![(*canonical_target).to_string()],
                expected_atom_id: None,
                expect_channel: None,
                from_real_corpus: false,
            });
        }
    }

    let synth_cjk_prefixes = [
        "星尘引擎",
        "脉冲核心",
        "量子网关",
        "玄武节点",
        "青龙总线",
        "白虎路由",
        "朱雀缓存",
        "麒麟编译",
        "天枢索引",
        "玉衡账本",
        "开阳快照",
        "摇光防火墙",
    ];
    for (i, cjk_alias) in synth_cjk_prefixes.iter().enumerate() {
        let salt = rng.hex(4);
        let canonical = format!("SynthEngine{i:02}{salt}");
        let alias_phrase = format!("{cjk_alias}{i:02}");
        let cue = format!("telemetry_{i:02}_{salt}");

        let def_atom = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("alias:synth_{i:02}_{salt}"),
                slot: "canonical".to_string(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal(format!("{alias_phrase} = {canonical}")),
            },
            WitnessKind::ToolReceipt,
        );
        seed_items.push(BulkIngestItem::Atom(Box::new(def_atom)));

        let tgt_id = format!("g12_synth_alias_{i:02}_{salt}");
        let mut tgt_atom = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("synth:node_{i:02}"),
                slot: "runtime".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("{canonical} verified {cue} online")),
            },
            WitnessKind::ToolReceipt,
        );
        tgt_atom.custom_atom_id = Some(tgt_id.clone());
        seed_items.push(BulkIngestItem::Atom(Box::new(tgt_atom)));

        probes.push(BilingualProbe {
            cohort: "voice_alias",
            space_id: "infra-lab".to_string(),
            scope: ScopeKey::global(),
            query: format!("{alias_phrase} {cue}"),
            expected_substrings: vec![canonical],
            expected_atom_id: Some(tgt_id),
            expect_channel: Some("alias"),
            from_real_corpus: false,
        });
    }

    let mut typo_count = 0usize;

    let sep_cases: &[(&str, &str, &str)] = &[
        (
            "norma_eval",
            "norma-eval",
            "norma-eval crate adversarial harness",
        ),
        (
            "norma_core",
            "norma-core",
            "norma-core deterministic compiler crate",
        ),
        (
            "norma_store",
            "norma-store",
            "norma-store nmg1 wal engine crate",
        ),
        (
            "infra_lab",
            "infra-lab",
            "infra-lab synthetic observation lab",
        ),
        ("sky_map", "sky-map", "sky-map optical survey renderer"),
        ("ALTIMETER", "HeightGrid", "HeightGrid instrument panel"),
        ("OBSERVATORY", "Observatory", "Observatory calibration log"),
        (
            "SNAPSHOT_ENGINE",
            "snapshot_engine",
            "snapshot_engine arcswap catalog",
        ),
        (
            "PREFIX_COMPILER",
            "prefix_compiler",
            "prefix_compiler stratum0 cache",
        ),
        (
            "REDACTION_FIREWALL",
            "redaction_firewall",
            "redaction_firewall zero leak",
        ),
    ];
    for (i, (q_swapped, canonical, desc)) in sep_cases.iter().enumerate() {
        let nonce = rng.hex(8);
        let cue = format!("sep{i:02}");
        let aid = format!("g12_sep_{i:02}_{}", rng.hex(6));
        let mut a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("sep:case_{i:02}"),
                slot: "desc".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("{canonical} {cue} {desc}")),
            },
            WitnessKind::ToolReceipt,
        );
        a.custom_atom_id = Some(aid.clone());
        seed_items.push(BulkIngestItem::Atom(Box::new(a)));

        probes.push(BilingualProbe {
            cohort: "typo_and_perturbation",
            space_id: "infra-lab".to_string(),
            scope: ScopeKey::global(),
            query: format!("{q_swapped} {cue} [{nonce}]"),
            expected_substrings: vec![(*canonical).to_string()],
            expected_atom_id: Some(aid),
            expect_channel: None,
            from_real_corpus: false,
        });
        typo_count += 1;
    }

    let typo_words: &[&str] = &[
        "HeightGrid",
        "ObservatoryMem",
        "Deterministic",
        "Quarantine",
        "Supersession",
        "Corroboration",
        "Counterfactual",
        "Compaction",
        "Linearizable",
        "Projection",
        "Checkpoint",
        "Governance",
        "Orchestration",
        "Cryptography",
        "Verification",
        "Benchmarking",
        "Invariants",
        "Throughput",
        "Concurrency",
        "Serialization",
        "Tokenization",
        "Resurrection",
    ];
    for (i, word) in typo_words.iter().enumerate() {
        let unique_word = format!(
            "{word}{}",
            char::from(b'a' + u8::try_from(i % 20).unwrap_or(0))
        );
        let perturbed = make_single_edit_typo(&unique_word, i);
        let nonce = rng.hex(8);
        let aid = format!("g12_typo_{i:02}_{}", rng.hex(6));
        let mut a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("typo:word_{i:02}"),
                slot: "label".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("canonical keyword {unique_word} verified")),
            },
            WitnessKind::ToolReceipt,
        );
        a.custom_atom_id = Some(aid.clone());
        seed_items.push(BulkIngestItem::Atom(Box::new(a)));

        probes.push(BilingualProbe {
            cohort: "typo_and_perturbation",
            space_id: "infra-lab".to_string(),
            scope: ScopeKey::global(),
            query: format!("{perturbed} [{nonce}]"),
            expected_substrings: vec![unique_word],
            expected_atom_id: Some(aid),
            expect_channel: Some("typo"),
            from_real_corpus: false,
        });
        typo_count += 1;
    }
    let _ = typo_count;

    let mut isolation_probes = Vec::new();
    let iso_pairs: &[(&str, &str, &str)] = &[
        ("team-doc", "infra-lab", "TEAMDOC_ISOLATION"),
        ("sim", "infra-lab", "SIM_ISOLATION"),
        ("infra-lab", "team-doc", "INFRALAB_ISOLATION"),
        ("sim", "team-doc", "SIM_TO_BIZ_ISOLATION"),
        ("team-doc", "sim", "BIZ_TO_SIM_ISOLATION"),
        ("default", "infra-lab", "DEFAULT_TO_OPS_ISOLATION"),
    ];
    for (i, (owner, queried, tag)) in iso_pairs.iter().enumerate() {
        let marker = format!("{tag}_{i:02}_{}", rng.upper_alnum(10));
        let a = BulkAtomInput::new(
            (*owner).to_string(),
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("iso:sentinel_{i:02}"),
                slot: "secret_tag".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "{marker} HeightGrid Cove 7 Iris 海镜台 127.0.0.1:19420"
                )),
            },
            WitnessKind::ToolReceipt,
        );
        seed_items.push(BulkIngestItem::Atom(Box::new(a)));
        isolation_probes.push(SpaceIsolationProbe {
            owner_space: (*owner).to_string(),
            queried_space: (*queried).to_string(),
            query: marker.clone(),
            forbidden_marker: marker,
        });
    }

    Ok((probes, isolation_probes))
}

fn make_single_edit_typo(word: &str, mode: usize) -> String {
    let mut bytes: Vec<u8> = word.as_bytes().to_vec();
    let n = bytes.len();
    if n < 6 {
        return word.to_string();
    }
    match mode % 3 {
        0 => {
            let p = n / 2;
            if bytes[p].eq_ignore_ascii_case(&bytes[p - 1]) {
                bytes.swap(p, p + 1);
            } else {
                bytes.swap(p - 1, p);
            }
        }
        1 => {
            let p = n / 2;
            bytes[p] = if bytes[p].eq_ignore_ascii_case(&b'x') {
                b'z'
            } else {
                b'x'
            };
        }
        _ => {
            let p = n / 2;
            bytes.remove(p);
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|_| word.to_string())
}

pub(super) fn extract_cjk_phrase_slice(
    text: &str,
    min_chars: usize,
    max_chars: usize,
) -> Option<String> {
    let mut run: Vec<char> = Vec::new();
    for ch in text.chars() {
        if is_cjk_char(ch) {
            run.push(ch);
        } else {
            if run.len() >= min_chars {
                let take = run.len().min(max_chars);
                return Some(run.iter().take(take).collect());
            }
            run.clear();
        }
    }
    if run.len() >= min_chars {
        let take = run.len().min(max_chars);
        return Some(run.iter().take(take).collect());
    }
    None
}

pub(super) fn extract_mixed_cjk_ascii(text: &str) -> Option<(String, String, String)> {
    let chars: Vec<char> = text.chars().collect();
    for i in 0..chars.len().saturating_sub(3) {
        if chars[i].is_ascii_alphanumeric() && is_cjk_char(chars[i + 1]) {
            let mut l = i;
            while l > 0 && chars[l - 1].is_ascii_alphanumeric() {
                l -= 1;
            }
            let mut r = i + 1;
            while r < chars.len() && is_cjk_char(chars[r]) && (r - (i + 1)) < 3 {
                r += 1;
            }
            let ascii_part: String = chars.get(l..=i).unwrap_or(&[]).iter().collect();
            let cjk_part: String = chars.get((i + 1)..r).unwrap_or(&[]).iter().collect();
            if ascii_part.len() >= 3 && cjk_part.chars().count() >= 2 {
                let merged = format!("{ascii_part}{cjk_part}");
                return Some((merged, ascii_part, cjk_part));
            }
        }
    }
    None
}
