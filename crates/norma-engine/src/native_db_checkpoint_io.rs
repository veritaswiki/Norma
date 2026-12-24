use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use crate::epistemic::EpistemicResult;
use crate::error::EngineError;
use crate::native_db::catalog::{
    CatalogSpaceEntry, ROOT_CATALOG_SPACE_KEY, RootCatalog, SPACES_DIR_NAME,
    atomic_write_space_file_opts, space_file_name_for_hash, sync_spaces_dir,
};
use crate::native_db::runtime::PersistedSpaceView;
use crate::native_db::wal_codec::build_space_bloom;
use crate::native_db::{NativeDb, SpaceShardHandle, ensure_dir_0700_fast, lock_err};
use crate::segment::{Nmg1SegmentHeader, Nmg1SegmentWriter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShardCheckpointPlan {
    pub(crate) want_high: bool,
    pub(crate) needs_recompress: bool,
    pub(crate) needs_encode: bool,
    pub(crate) needs_materialize: bool,
    pub(crate) needs_load_events: bool,
    pub(crate) can_reuse_persisted: bool,
    pub(crate) marks_space_dirty: bool,
}

#[must_use]
pub(crate) const fn plan_shard_checkpoint(
    explicit_compact: bool,
    has_state: bool,
    dirty: bool,
    in_segment: bool,
    fast_compressed: bool,
    events_loaded: bool,
) -> ShardCheckpointPlan {
    let want_high = explicit_compact;
    let needs_recompress = want_high && fast_compressed;
    let state_dirty = has_state && dirty;
    let needs_encode = if has_state {
        state_dirty || !in_segment || needs_recompress
    } else {
        needs_recompress
    };
    let needs_materialize = !has_state && needs_recompress;
    let needs_load_events = if has_state {
        needs_encode && !events_loaded
    } else {
        needs_recompress
    };
    let can_reuse_persisted = in_segment && !needs_encode && !needs_recompress;
    let marks_space_dirty = needs_recompress || state_dirty || !in_segment;
    ShardCheckpointPlan {
        want_high,
        needs_recompress,
        needs_encode,
        needs_materialize,
        needs_load_events,
        can_reuse_persisted,
        marks_space_dirty,
    }
}

pub(super) fn plan_for_shard(
    shard: &crate::native_db::SpaceShard,
    explicit_compact: bool,
) -> ShardCheckpointPlan {
    let (has_state, dirty, events_loaded) = match shard.state_ref() {
        Some(space) => (true, space.dirty, space.events_loaded),
        None => (false, false, false),
    };
    plan_shard_checkpoint(
        explicit_compact,
        has_state,
        dirty,
        shard.in_segment,
        shard.fast_compressed,
        events_loaded,
    )
}

pub(super) type PersistedSegmentBatch = (
    Nmg1SegmentHeader,
    u64,
    BTreeSet<String>,
    BTreeMap<String, CatalogSpaceEntry>,
    Vec<String>,
    BTreeMap<String, usize>,
);

impl NativeDb {
    pub(super) fn write_inline_single_space(
        &self,
        seg_path: &Path,
        checkpoint_seq: u64,
        live_shards: &[(String, Arc<SpaceShardHandle>)],
        explicit_compact: bool,
        durable_sync: bool,
    ) -> EpistemicResult<PersistedSegmentBatch> {
        let mut writer = Nmg1SegmentWriter::new(checkpoint_seq);
        let mut written_ids = BTreeSet::new();
        let mut encoded_ledger_lens = BTreeMap::new();

        for (sid, arc) in live_shards {
            let mut shard = arc.write_exclusive()?;
            let plan = plan_for_shard(&shard, explicit_compact);
            if shard.state.is_some()
                && plan.can_reuse_persisted
                && let Some(raw) = self.inner.read_persisted_space(sid)?
            {
                if let Some(space) = shard.state_ref()
                    && space.events_loaded
                {
                    encoded_ledger_lens.insert(sid.clone(), space.epistemic.ledger().len());
                }
                writer.put_space(sid, &raw)?;
                written_ids.insert(sid.clone());
                continue;
            }
            if plan.needs_materialize {
                let _ = self.inner.ensure_shard_materialized(&mut shard)?;
                self.inner.ensure_shard_events_loaded(&mut shard)?;
            }
            if shard.state_ref().is_some_and(|s| !s.events_loaded) {
                self.inner.ensure_shard_events_loaded(&mut shard)?;
            }
            if let Some(space) = shard.state_mut() {
                if explicit_compact && space.recall.has_delta() {
                    space.recall.flush_delta_to_postings()?;
                }
                space.refresh_active_count();
                let payload = space.encode_section_bytes_opts(plan.want_high, explicit_compact)?;
                let sum = space.summary();
                let bloom = build_space_bloom(space.epistemic.atoms().keys().map(String::as_str));
                encoded_ledger_lens.insert(sid.clone(), space.epistemic.ledger().len());
                space.dirty = false;
                writer.put_space_owned(sid, payload)?;
                written_ids.insert(sid.clone());
                shard.summary = sum;
                shard.bloom = Some(bloom);
                shard.in_segment = true;
                shard.fast_compressed = !plan.want_high;
            } else if let Some(raw) = self.inner.read_persisted_space(sid)? {
                writer.put_space(sid, &raw)?;
                written_ids.insert(sid.clone());
            }
        }

        let header = writer.write_to_path_opts(seg_path, durable_sync)?;
        let segment_bytes = std::fs::metadata(seg_path)?.len();
        Ok((
            header,
            segment_bytes,
            written_ids,
            BTreeMap::new(),
            Vec::new(),
            encoded_ledger_lens,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_sharded_spaces_catalog(
        &self,
        data_dir: &Path,
        seg_path: &Path,
        checkpoint_seq: u64,
        live_shards: &[(String, Arc<SpaceShardHandle>)],
        explicit_compact: bool,
        durable_sync: bool,
    ) -> EpistemicResult<PersistedSegmentBatch> {
        let spaces_dir = data_dir.join(SPACES_DIR_NAME);
        ensure_dir_0700_fast(&spaces_dir)?;

        let prev_catalog = {
            let meta = self.inner.meta.read().map_err(|_| lock_err("meta"))?;
            meta.space_catalog.clone()
        };

        let mut used_names = BTreeSet::new();
        for (sid, arc) in live_shards {
            let g = arc.read().map_err(|_| lock_err("shard"))?;
            let plan = plan_for_shard(&g, explicit_compact);
            if !plan.needs_encode
                && !plan.needs_recompress
                && let Some(existing) = prev_catalog.get(sid)
            {
                used_names.insert(existing.file_name.clone());
            }
        }

        let mut next_catalog = BTreeMap::new();
        let mut written_ids = BTreeSet::new();
        let mut old_files = Vec::new();
        let mut encoded_ledger_lens = BTreeMap::new();
        let mut wrote_any_space = false;

        for (sid, arc) in live_shards {
            let mut shard = arc.write_exclusive()?;
            let plan = plan_for_shard(&shard, explicit_compact);
            if !plan.needs_encode
                && !plan.needs_recompress
                && let Some(existing) = prev_catalog.get(sid)
            {
                if let Some(space) = shard.state_ref()
                    && !space.dirty
                    && space.events_loaded
                {
                    encoded_ledger_lens.insert(sid.clone(), space.epistemic.ledger().len());
                }
                next_catalog.insert(sid.clone(), existing.clone());
                written_ids.insert(sid.clone());
                continue;
            }
            if plan.needs_materialize {
                let _ = self.inner.ensure_shard_materialized(&mut shard)?;
                self.inner.ensure_shard_events_loaded(&mut shard)?;
            } else if plan.needs_load_events {
                self.inner.ensure_shard_events_loaded(&mut shard)?;
            }

            let opt_built = if plan.needs_encode {
                if let Some(space) = shard.state_mut() {
                    if explicit_compact && space.recall.has_delta() {
                        space.recall.flush_delta_to_postings()?;
                    }
                    space.refresh_active_count();
                    let bytes =
                        space.encode_section_bytes_opts(plan.want_high, explicit_compact)?;
                    let sum = space.summary();
                    let bloom =
                        build_space_bloom(space.epistemic.atoms().keys().map(String::as_str));
                    encoded_ledger_lens.insert(sid.clone(), space.epistemic.ledger().len());
                    space.dirty = false;
                    Some((bytes, sum, bloom))
                } else {
                    None
                }
            } else {
                None
            };
            let (payload, summary) = if let Some((bytes, sum, bloom)) = opt_built {
                shard.summary = sum.clone();
                shard.bloom = Some(bloom);
                shard.in_segment = true;
                shard.fast_compressed = !plan.want_high;
                (PersistedSpaceView::Owned(bytes), sum)
            } else if let Some(raw) = self.inner.read_persisted_space(sid)? {
                (raw, shard.summary.clone())
            } else {
                continue;
            };

            let file_blake3 = *blake3::hash(&payload).as_bytes();
            let file_len = u32::try_from(payload.len())
                .map_err(|_| EngineError::CapacityOverflow("space file_len"))?;
            let reused = prev_catalog.get(sid).and_then(|prev| {
                (prev.file_blake3 == file_blake3
                    && prev.file_len == file_len
                    && spaces_dir.join(&prev.file_name).is_file())
                .then(|| prev.file_name.clone())
            });
            let file_name = if let Some(name) = reused {
                used_names.insert(name.clone());
                name
            } else {
                let name = space_file_name_for_hash(&file_blake3, &used_names);
                used_names.insert(name.clone());
                atomic_write_space_file_opts(&spaces_dir.join(&name), &payload, durable_sync)?;
                wrote_any_space = true;
                if let Some(prev) = prev_catalog.get(sid)
                    && prev.file_name != name
                {
                    old_files.push(prev.file_name.clone());
                }
                name
            };

            next_catalog.insert(
                sid.clone(),
                CatalogSpaceEntry {
                    space_id: sid.clone(),
                    file_name,
                    file_len,
                    raw_len: 0,
                    file_blake3,
                    summary,
                },
            );
            written_ids.insert(sid.clone());
        }

        if wrote_any_space && durable_sync {
            sync_spaces_dir(&spaces_dir)?;
        }

        let (frame_spaces, blob_count, blob_raw_bytes, blob_packed_bytes) = {
            let meta = self.inner.meta.read().map_err(|_| lock_err("meta"))?;
            let blobs = self.inner.blobs.read().map_err(|_| lock_err("blobs"))?;
            (
                meta.frame_spaces.clone(),
                blobs.len(),
                blobs.total_raw_bytes(),
                blobs.total_packed_bytes(),
            )
        };

        let catalog = RootCatalog {
            spaces: next_catalog,
            frame_spaces,
            blob_count,
            blob_raw_bytes,
            blob_packed_bytes,
        };
        let cat_bytes = catalog.encode()?;
        let space_files_bytes = catalog.total_space_file_bytes();

        let mut writer = Nmg1SegmentWriter::new(checkpoint_seq);
        writer.put_space(ROOT_CATALOG_SPACE_KEY, &cat_bytes)?;
        let header = writer.write_to_path_opts(seg_path, durable_sync)?;
        let root_bytes = std::fs::metadata(seg_path)?.len();
        let total_seg_bytes = root_bytes.saturating_add(space_files_bytes);

        Ok((
            header,
            total_seg_bytes,
            written_ids,
            catalog.spaces,
            old_files,
            encoded_ledger_lens,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::plan_shard_checkpoint;

    #[test]
    fn shard_checkpoint_state_table_exhaustive_invariants() {
        for explicit_compact in [false, true] {
            for has_state in [false, true] {
                for dirty in [false, true] {
                    for in_segment in [false, true] {
                        for fast_compressed in [false, true] {
                            for events_loaded in [false, true] {
                                let p = plan_shard_checkpoint(
                                    explicit_compact,
                                    has_state,
                                    dirty,
                                    in_segment,
                                    fast_compressed,
                                    events_loaded,
                                );

                                // 1. want_high converges strictly to explicit_compact.
                                assert_eq!(p.want_high, explicit_compact);

                                // 2. Auto checkpoint never recompresses persisted fast_compressed shards.
                                if !explicit_compact {
                                    assert!(!p.needs_recompress);
                                    assert!(!p.needs_materialize);
                                    if in_segment && (!has_state || !dirty) {
                                        assert!(!p.needs_encode);
                                        assert!(!p.needs_load_events);
                                        assert!(p.can_reuse_persisted);
                                        assert!(!p.marks_space_dirty);
                                    }
                                }

                                // 3. Hard invariant: dirty materialized shard with !events_loaded MUST load events and encode.
                                if has_state && dirty && !events_loaded {
                                    assert!(p.needs_encode);
                                    assert!(p.needs_load_events);
                                    assert!(!p.can_reuse_persisted);
                                    assert!(p.marks_space_dirty);
                                }

                                // 4. Explicit compact always recompresses fast_compressed shards.
                                if explicit_compact && fast_compressed {
                                    assert!(p.needs_recompress);
                                    assert!(p.needs_encode);
                                    assert!(!p.can_reuse_persisted);
                                    assert!(p.marks_space_dirty);
                                    assert_eq!(p.needs_materialize, !has_state);
                                    if has_state {
                                        assert_eq!(p.needs_load_events, !events_loaded);
                                    } else {
                                        assert!(p.needs_load_events);
                                    }
                                }

                                // 5. Shards not yet in segment always mark space dirty and cannot reuse persisted bytes.
                                if !in_segment {
                                    assert!(!p.can_reuse_persisted);
                                    assert!(p.marks_space_dirty);
                                    if has_state {
                                        assert!(p.needs_encode);
                                        assert_eq!(p.needs_load_events, !events_loaded);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
