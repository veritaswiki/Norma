use norma_core::fxhash::FxHashSet;
use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};

use crate::harness::DeterministicRng;

use super::types::ExactProbe;

pub(super) fn prepare_g11_probes_and_distractors(
    mut cohort_ip: Vec<ExactProbe>,
    mut cohort_host: Vec<ExactProbe>,
    mut cohort_path: Vec<ExactProbe>,
    mut cohort_cfg: Vec<ExactProbe>,
    prep_items: &mut Vec<BulkIngestItem>,
    rng: &mut DeterministicRng,
) -> Result<(Vec<ExactProbe>, FxHashSet<String>, usize), String> {
    let mut supplement_meta: Vec<(&'static str, String, ScopeKey, String, String)> = Vec::new();

    while cohort_ip.len() + count_cohort(&supplement_meta, "ip_port") < 28 {
        let k = cohort_ip.len() + count_cohort(&supplement_meta, "ip_port");
        let port = 31_000 + (rng.next_usize(18_000));
        let ip_port = format!("10.201.{}.{}:{port}", 1 + (k % 200), 10 + (k % 220));
        let tag = format!("ep_probe_{k:02}_{}", rng.hex(4));
        let mut a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("net:{tag}"),
                slot: "listen".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("endpoint {tag} listens on {ip_port}")),
            },
            WitnessKind::ToolReceipt,
        );
        a.custom_atom_id = Some(format!("g11_ip_{k:02}_{}", rng.hex(8)));
        supplement_meta.push((
            "ip_port",
            "infra-lab".to_string(),
            ScopeKey::global(),
            format!("{tag} {ip_port}"),
            ip_port,
        ));
        prep_items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    while cohort_host.len() + count_cohort(&supplement_meta, "hostname_service") < 28 {
        let k = cohort_host.len() + count_cohort(&supplement_meta, "hostname_service");
        let host = format!("ops-edge-{k:02}-{}.test", rng.hex(4));
        let slot_val = format!("relay_{k:02}");
        let a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("host:{host}"),
                slot: "mesh_role".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("host {host} serves {slot_val} tunnel")),
            },
            WitnessKind::ToolReceipt,
        );
        supplement_meta.push((
            "hostname_service",
            "infra-lab".to_string(),
            ScopeKey::global(),
            format!("{host} {slot_val}"),
            host,
        ));
        prep_items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    while cohort_path.len() + count_cohort(&supplement_meta, "filesystem_path") < 28 {
        let k = cohort_path.len() + count_cohort(&supplement_meta, "filesystem_path");
        let path = format!(
            "/srv/norma/crates/norma-eval/fixtures/probe_{k:02}_{}.toml",
            rng.hex(4)
        );
        let a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("path:cfg_{k:02}"),
                slot: "manifest".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("config file {path} verified")),
            },
            WitnessKind::ToolReceipt,
        );
        supplement_meta.push((
            "filesystem_path",
            "infra-lab".to_string(),
            ScopeKey::global(),
            path.clone(),
            path,
        ));
        prep_items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    while cohort_cfg.len() + count_cohort(&supplement_meta, "config_invariant") < 28 {
        let k = cohort_cfg.len() + count_cohort(&supplement_meta, "config_invariant");
        let inv = format!("INV_RULE_{k:02}_{}", rng.upper_alnum(4));
        let val = format!("budget_cap_{}", 512 + (k * 64));
        let a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("rule:{inv}"),
                slot: "setting".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("invariant {inv} enforces {val} mode=0600")),
            },
            WitnessKind::ToolReceipt,
        );
        supplement_meta.push((
            "config_invariant",
            "infra-lab".to_string(),
            ScopeKey::global(),
            format!("{inv} {val}"),
            inv,
        ));
        prep_items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    for (cohort, space_id, scope, query, expected_literal) in supplement_meta {
        let probe = ExactProbe {
            cohort,
            space_id,
            scope,
            query,
            expected_literal,
            source_atom_id: String::new(),
            from_real_corpus: false,
        };
        match cohort {
            "ip_port" => cohort_ip.push(probe),
            "hostname_service" => cohort_host.push(probe),
            "filesystem_path" => cohort_path.push(probe),
            _ => cohort_cfg.push(probe),
        }
    }

    let mut all_probes = Vec::with_capacity(120);
    all_probes.extend(cohort_ip);
    all_probes.extend(cohort_host);
    all_probes.extend(cohort_path);
    all_probes.extend(cohort_cfg);

    if all_probes.is_empty() {
        return Err("no G11 probes available".to_string());
    }

    let gt_literals: FxHashSet<String> = all_probes
        .iter()
        .map(|p| p.expected_literal.clone())
        .collect();

    let target_distractors: usize = 2_048;
    let mut distractor_ids: FxHashSet<String> =
        FxHashSet::with_capacity_and_hasher(target_distractors, Default::default());

    for d in 0..target_distractors {
        let Some(base) = all_probes.get(d % all_probes.len()) else {
            continue;
        };
        let mutated = mutate_near_miss_literal(&base.expected_literal, d + 1, &gt_literals);
        let did = format!("g11_nearmiss_{d:04}_{}", rng.hex(6));
        distractor_ids.insert(did.clone());
        let mut a = BulkAtomInput::new(
            base.space_id.clone(),
            base.scope.clone(),
            AtomKind::State {
                subject: format!("distractor:nm_{d:04}"),
                slot: "near_miss".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!(
                    "near-miss candidate {} value={mutated}",
                    base.cohort
                )),
            },
            WitnessKind::ToolReceipt,
        );
        a.custom_atom_id = Some(did);
        a.actor_harness = "eval:g11_distractor".to_string();
        prep_items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    Ok((all_probes, distractor_ids, target_distractors))
}

fn count_cohort(
    items: &[(&'static str, String, ScopeKey, String, String)],
    cohort: &'static str,
) -> usize {
    items.iter().filter(|x| x.0 == cohort).count()
}

pub(super) fn extract_context_cue_from_kind(kind: &AtomKind, lit: &str) -> String {
    let lit_low = lit.to_ascii_lowercase();
    match kind {
        AtomKind::State { subject, slot, .. } => {
            for seg in subject
                .split([':', '/', '.'])
                .chain(std::iter::once(slot.as_str()))
            {
                let s = seg.trim();
                let sl = s.to_ascii_lowercase();
                if s.len() >= 4
                    && !lit_low.contains(&sl)
                    && !matches!(
                        sl.as_str(),
                        "summary"
                            | "spec"
                            | "state"
                            | "memory"
                            | "fact"
                            | "store"
                            | "refs"
                            | "session"
                    )
                {
                    return s.to_string();
                }
            }
        }
        AtomKind::Guard { target, .. } => {
            if let Some(seg) = target.split(':').next_back()
                && seg.len() >= 4
                && !lit_low.contains(&seg.to_ascii_lowercase())
            {
                return seg.to_string();
            }
        }
        AtomKind::Operator { domain, .. } => {
            if domain.len() >= 4 && !lit_low.contains(&domain.to_ascii_lowercase()) {
                return domain.clone();
            }
        }
    }
    String::new()
}

pub(super) fn mutate_near_miss_literal(
    lit: &str,
    delta: usize,
    gt_literals: &FxHashSet<String>,
) -> String {
    if let Some((ip, port_str)) = lit.rsplit_once(':')
        && let Ok(port) = port_str.parse::<u32>()
    {
        for step in 1..=200u32 {
            let offset = u32::try_from((delta % 89) + 1).unwrap_or(1) + step;
            let new_port = ((port.saturating_add(offset)) % 60_000).max(1_025);
            let cand = format!("{ip}:{new_port}");
            if !gt_literals.contains(&cand) && cand != lit {
                return cand;
            }
        }
    }

    if lit.starts_with('/') {
        let cand = format!("{lit}-old-{delta:04}");
        if !gt_literals.contains(&cand) {
            return cand;
        }
    }

    format!("{lit}_alt_{delta:04}")
}
