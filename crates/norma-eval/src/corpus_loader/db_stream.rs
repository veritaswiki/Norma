use std::collections::BTreeSet;
use std::path::Path;

use norma_core::{AtomKind, LifecycleState, format_atom_clause};

use crate::harness::DeterministicRng;

use super::db_io::open_store_readonly_from_path;
use super::probe_sampler::{ProbeRegexes, RowSampleContext, sample_row_into_reservoirs};
#[cfg(test)]
pub(super) use super::reservoir::BoundedCohortReservoir;
use super::reservoir::{CohortReservoirs, RowPrios};
use super::types::{BilingualProbe, ExactProbe};

pub(super) struct StreamedCorpusSamples {
    pub(super) initial_active_atoms: usize,
    pub(super) initial_spaces: Vec<String>,
    pub(super) g11_ip: Vec<ExactProbe>,
    pub(super) g11_host: Vec<ExactProbe>,
    pub(super) g11_path: Vec<ExactProbe>,
    pub(super) g11_cfg: Vec<ExactProbe>,
    pub(super) g12_cjk: Vec<BilingualProbe>,
    pub(super) g12_mixed: Vec<BilingualProbe>,
    pub(super) g13_existing_ops: usize,
    pub(super) g13_real_blob_samples: Vec<(String, String, String)>,
}

pub(super) fn stream_corpus_samples_readonly(
    db_path: &Path,
    rng: &mut DeterministicRng,
) -> Result<StreamedCorpusSamples, String> {
    let regexes = ProbeRegexes::compile()?;
    let store = open_store_readonly_from_path(db_path)?;
    let spaces = store
        .list_spaces_summary()
        .map_err(|e| format!("list spaces summary: {e}"))?;

    let mut initial_active_atoms: usize = 0;
    let mut space_set: BTreeSet<String> = BTreeSet::new();
    let mut g13_existing_ops: usize = 0;
    let mut g13_real_blob_samples: Vec<(String, String, String)> = Vec::with_capacity(20);
    let mut reservoirs = CohortReservoirs::new();

    for sp in spaces {
        let atoms = store
            .list_all_atoms_in_space(&sp.space_id)
            .map_err(|e| format!("list atoms in space '{}': {e}", sp.space_id))?;
        for atom in atoms {
            if atom.status != LifecycleState::Active {
                continue;
            }
            let prios = RowPrios::draw(rng, &reservoirs);
            let want_any_sample = prios.want_any();

            initial_active_atoms = initial_active_atoms.saturating_add(1);
            if !space_set.contains(&atom.space_id) {
                space_set.insert(atom.space_id.clone());
            }
            if matches!(atom.kind, AtomKind::Operator { .. }) && atom.space_id == "infra-lab" {
                g13_existing_ops = g13_existing_ops.saturating_add(1);
            }

            if g13_real_blob_samples.len() < 20
                && let Some(bid) = atom.deref_blobs.first()
            {
                g13_real_blob_samples.push((
                    atom.space_id.clone(),
                    atom.atom_id.clone(),
                    bid.clone(),
                ));
            }

            if !want_any_sample {
                continue;
            }
            let clause = format_atom_clause(&atom);
            if clause.contains("[REDACTED:") {
                continue;
            }
            let ctx = RowSampleContext {
                atom_id: &atom.atom_id,
                space_id: &atom.space_id,
                scope: &atom.scope,
                kind: &atom.kind,
                text: clause.as_str(),
            };
            sample_row_into_reservoirs(&mut reservoirs, &regexes, &prios, &ctx);
        }
    }

    Ok(StreamedCorpusSamples {
        initial_active_atoms,
        initial_spaces: space_set.into_iter().collect(),
        g11_ip: reservoirs.ip.into_sorted_values(),
        g11_host: reservoirs.host.into_sorted_values(),
        g11_path: reservoirs.path.into_sorted_values(),
        g11_cfg: reservoirs.cfg.into_sorted_values(),
        g12_cjk: reservoirs.cjk.into_sorted_values(),
        g12_mixed: reservoirs.mixed.into_sorted_values(),
        g13_existing_ops,
        g13_real_blob_samples,
    })
}
