use std::collections::BTreeMap;

use norma_core::json::{FromJson, JsonError, JsonValue, ToJson};

use crate::folding_store::{
    BlobWindowSlice, FoldedDocumentRequest, FoldedDocumentResponse, LosslessMicroAtomRequest,
    LosslessMicroAtomResponse, NarrativeTileHit,
};
use crate::maintenance::{
    BackupReport, ChainVerifyReport, CompactReport, CompactRequest, DoctorReport, ExportReport,
    ImportReport, ProjectionParityReport,
};
use crate::projection_markdown::MarkdownWikiExportReport;
use crate::recall::{ExcludedCandidate, ExclusionReason, ExplainReport, SelectedExplanation};
use crate::store_json::{
    as_obj, f32_to_json, opt_field, path_to_json, req_f32_field, req_field, req_path_field,
    req_str, write_f32_field, write_field, write_opt_skip_none, write_path_field,
};
use crate::store_json_struct;
use crate::workspace_lint::{
    BrokenWikilinkIssue, ContestedForkSummary, ExpiredLeaseIssue, FileAnchorDriftIssue,
    FrontmatterCollisionIssue, SecretPatternIssue, WorkspaceLintReport,
};

impl ToJson for ExclusionReason {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(self.as_str().to_owned())
    }
}

impl FromJson for ExclusionReason {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        match req_str(v, "ExclusionReason")? {
            "SUPERSEDED" => Ok(Self::Superseded),
            "Drifted" => Ok(Self::Drifted),
            "Quarantine" => Ok(Self::Quarantine),
            "ScopeMismatch" => Ok(Self::ScopeMismatch),
            "BudgetTrimmed" => Ok(Self::BudgetTrimmed),
            "Tombstoned" => Ok(Self::Tombstoned),
            other => Err(JsonError::new(format!("unknown ExclusionReason '{other}'"))),
        }
    }
}

impl ToJson for SelectedExplanation {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("atom_id".into(), self.atom_id.to_json());
        m.insert("rank".into(), self.rank.to_json());
        m.insert("status".into(), self.status.to_json());
        m.insert("tier".into(), self.tier.to_json());
        m.insert("scope".into(), self.scope.to_json());
        m.insert("clause".into(), self.clause.to_json());
        m.insert("matched_channels".into(), self.matched_channels.to_json());
        m.insert("score_milli".into(), self.score_milli.to_json());
        m.insert(
            "struct_score_milli".into(),
            self.struct_score_milli.to_json(),
        );
        m.insert("trig_score_milli".into(), self.trig_score_milli.to_json());
        m.insert("lex_score_milli".into(), self.lex_score_milli.to_json());
        m.insert("sem_score_milli".into(), self.sem_score_milli.to_json());
        m.insert("recency_boost".into(), self.recency_boost.to_json());
        m.insert("conflict_boost".into(), self.conflict_boost.to_json());
        m.insert("origin_seq".into(), self.origin_seq.to_json());
        if let Some(ref cg) = self.conflict_group {
            m.insert("conflict_group".into(), cg.to_json());
        }
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "atom_id", &self.atom_id);
        write_field(out, &mut first, "rank", &self.rank);
        write_field(out, &mut first, "status", &self.status);
        write_field(out, &mut first, "tier", &self.tier);
        write_field(out, &mut first, "scope", &self.scope);
        write_field(out, &mut first, "clause", &self.clause);
        write_field(out, &mut first, "matched_channels", &self.matched_channels);
        write_field(out, &mut first, "score_milli", &self.score_milli);
        write_field(
            out,
            &mut first,
            "struct_score_milli",
            &self.struct_score_milli,
        );
        write_field(out, &mut first, "trig_score_milli", &self.trig_score_milli);
        write_field(out, &mut first, "lex_score_milli", &self.lex_score_milli);
        write_field(out, &mut first, "sem_score_milli", &self.sem_score_milli);
        write_field(out, &mut first, "recency_boost", &self.recency_boost);
        write_field(out, &mut first, "conflict_boost", &self.conflict_boost);
        write_field(out, &mut first, "origin_seq", &self.origin_seq);
        write_opt_skip_none(out, &mut first, "conflict_group", &self.conflict_group);
        out.push('}');
    }
}

impl FromJson for SelectedExplanation {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "SelectedExplanation")?;
        Ok(Self {
            atom_id: req_field(m, "atom_id", "SelectedExplanation")?,
            rank: req_field(m, "rank", "SelectedExplanation")?,
            status: req_field(m, "status", "SelectedExplanation")?,
            tier: req_field(m, "tier", "SelectedExplanation")?,
            scope: req_field(m, "scope", "SelectedExplanation")?,
            clause: req_field(m, "clause", "SelectedExplanation")?,
            matched_channels: req_field(m, "matched_channels", "SelectedExplanation")?,
            score_milli: req_field(m, "score_milli", "SelectedExplanation")?,
            struct_score_milli: req_field(m, "struct_score_milli", "SelectedExplanation")?,
            trig_score_milli: req_field(m, "trig_score_milli", "SelectedExplanation")?,
            lex_score_milli: req_field(m, "lex_score_milli", "SelectedExplanation")?,
            sem_score_milli: req_field(m, "sem_score_milli", "SelectedExplanation")?,
            recency_boost: req_field(m, "recency_boost", "SelectedExplanation")?,
            conflict_boost: req_field(m, "conflict_boost", "SelectedExplanation")?,
            origin_seq: req_field(m, "origin_seq", "SelectedExplanation")?,
            conflict_group: opt_field(m, "conflict_group", "SelectedExplanation")?,
        })
    }
}

store_json_struct!(ExcludedCandidate, "ExcludedCandidate" {
    atom_id,
    status,
    tier,
    scope,
    clause,
    reason,
    detail,
    lexical_overlap,
});

store_json_struct!(ExplainReport, "ExplainReport" {
    space_id,
    query,
    scope,
    snapshot_seq,
    total_candidates,
    selected,
    excluded,
    exclusion_counts,
});

store_json_struct!(ChainVerifyReport, "ChainVerifyReport" {
    valid,
    event_count,
    head_seq,
    head_event_hash_hex,
    broken_at_seq,
    reason,
});

store_json_struct!(ProjectionParityReport, "ProjectionParityReport" {
    parity_ok,
    events_replayed,
    live_atom_count,
    replayed_atom_count,
    live_projection_hash,
    replayed_projection_hash,
    first_mismatch,
});

store_json_struct!(DoctorReport, "DoctorReport" {
    healthy,
    permissions_ok,
    wal_ok,
    persisted_wal_bytes,
    pending_wal_bytes,
    projection_parity_ok,
    segment_integrity_ok,
    event_chain,
    redactor_self_test_ok,
    issues,
});

impl ToJson for BackupReport {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("dest_path".into(), path_to_json(&self.dest_path));
        m.insert("byte_len".into(), self.byte_len.to_json());
        m.insert("event_count".into(), self.event_count.to_json());
        m.insert("head_seq".into(), self.head_seq.to_json());
        m.insert("integrity_ok".into(), self.integrity_ok.to_json());
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_path_field(out, &mut first, "dest_path", &self.dest_path);
        write_field(out, &mut first, "byte_len", &self.byte_len);
        write_field(out, &mut first, "event_count", &self.event_count);
        write_field(out, &mut first, "head_seq", &self.head_seq);
        write_field(out, &mut first, "integrity_ok", &self.integrity_ok);
        out.push('}');
    }
}

impl FromJson for BackupReport {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "BackupReport")?;
        Ok(Self {
            dest_path: req_path_field(m, "dest_path", "BackupReport")?,
            byte_len: req_field(m, "byte_len", "BackupReport")?,
            event_count: req_field(m, "event_count", "BackupReport")?,
            head_seq: req_field(m, "head_seq", "BackupReport")?,
            integrity_ok: req_field(m, "integrity_ok", "BackupReport")?,
        })
    }
}

impl ToJson for ExportReport {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("dest_path".into(), path_to_json(&self.dest_path));
        m.insert("event_count".into(), self.event_count.to_json());
        m.insert("byte_len".into(), self.byte_len.to_json());
        m.insert(
            "head_event_hash_hex".into(),
            self.head_event_hash_hex.to_json(),
        );
        m.insert("stream_blake3".into(), self.stream_blake3.to_json());
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_path_field(out, &mut first, "dest_path", &self.dest_path);
        write_field(out, &mut first, "event_count", &self.event_count);
        write_field(out, &mut first, "byte_len", &self.byte_len);
        write_field(
            out,
            &mut first,
            "head_event_hash_hex",
            &self.head_event_hash_hex,
        );
        write_field(out, &mut first, "stream_blake3", &self.stream_blake3);
        out.push('}');
    }
}

impl FromJson for ExportReport {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "ExportReport")?;
        Ok(Self {
            dest_path: req_path_field(m, "dest_path", "ExportReport")?,
            event_count: req_field(m, "event_count", "ExportReport")?,
            byte_len: req_field(m, "byte_len", "ExportReport")?,
            head_event_hash_hex: req_field(m, "head_event_hash_hex", "ExportReport")?,
            stream_blake3: req_field(m, "stream_blake3", "ExportReport")?,
        })
    }
}

store_json_struct!(ImportReport, "ImportReport" {
    verify_only,
    events_imported,
    spaces_count,
    atoms_count,
    stream_blake3,
    integrity_ok,
});

store_json_struct!(CompactReport, "CompactReport" {
    dry_run,
    keep_events,
    before_bytes,
    after_bytes,
    reclaimed_bytes,
    events_before,
    events_after,
    blobs_swept,
    stale_payloads_pruned,
    merkle_root_hex,
    integrity_ok,
    permissions_ok,
});

store_json_struct!(CompactRequest, "CompactRequest" {
    dry_run,
    keep_events,
    prune_diagnostic_logs,
});

store_json_struct!(FoldedDocumentRequest, "FoldedDocumentRequest" {
    space_id,
    doc_id,
    scope,
    content,
    max_section_bytes,
    witness_kind,
    actor_harness,
    actor_agent,
    session_id,
    now_ms,
});

store_json_struct!(FoldedDocumentResponse, "FoldedDocumentResponse" {
    blob_id,
    map_atom_id,
    section_atom_ids,
    fold_index,
});

impl ToJson for NarrativeTileHit {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("tile_index".into(), self.tile_index.to_json());
        m.insert("byte_start".into(), self.byte_start.to_json());
        m.insert("byte_end".into(), self.byte_end.to_json());
        m.insert("score".into(), f32_to_json(self.score));
        m.insert("text".into(), self.text.to_json());
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "tile_index", &self.tile_index);
        write_field(out, &mut first, "byte_start", &self.byte_start);
        write_field(out, &mut first, "byte_end", &self.byte_end);
        write_f32_field(out, &mut first, "score", self.score);
        write_field(out, &mut first, "text", &self.text);
        out.push('}');
    }
}

impl FromJson for NarrativeTileHit {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "NarrativeTileHit")?;
        Ok(Self {
            tile_index: req_field(m, "tile_index", "NarrativeTileHit")?,
            byte_start: req_field(m, "byte_start", "NarrativeTileHit")?,
            byte_end: req_field(m, "byte_end", "NarrativeTileHit")?,
            score: req_f32_field(m, "score", "NarrativeTileHit")?,
            text: req_field(m, "text", "NarrativeTileHit")?,
        })
    }
}

store_json_struct!(LosslessMicroAtomRequest, "LosslessMicroAtomRequest" {
    space_id,
    subject,
    slot_prefix,
    scope,
    content,
    witness_kind,
    actor_harness,
    actor_agent,
    session_id,
    now_ms,
});

store_json_struct!(LosslessMicroAtomResponse, "LosslessMicroAtomResponse" {
    blob_id,
    atom_ids,
    slice_count,
    total_bytes,
});

store_json_struct!(BlobWindowSlice, "BlobWindowSlice" {
    blob_id,
    byte_start,
    byte_end,
    total_bytes,
    truncated,
    text,
});

impl ToJson for FileAnchorDriftIssue {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("atom_id".into(), self.atom_id.to_json());
        m.insert("space_id".into(), self.space_id.to_json());
        m.insert("path".into(), self.path.to_json());
        m.insert("expected_blake3".into(), self.expected_blake3.to_json());
        if let Some(ref ab) = self.actual_blake3 {
            m.insert("actual_blake3".into(), ab.to_json());
        }
        m.insert("reason".into(), self.reason.to_json());
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field(out, &mut first, "atom_id", &self.atom_id);
        write_field(out, &mut first, "space_id", &self.space_id);
        write_field(out, &mut first, "path", &self.path);
        write_field(out, &mut first, "expected_blake3", &self.expected_blake3);
        write_opt_skip_none(out, &mut first, "actual_blake3", &self.actual_blake3);
        write_field(out, &mut first, "reason", &self.reason);
        out.push('}');
    }
}

impl FromJson for FileAnchorDriftIssue {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "FileAnchorDriftIssue")?;
        Ok(Self {
            atom_id: req_field(m, "atom_id", "FileAnchorDriftIssue")?,
            space_id: req_field(m, "space_id", "FileAnchorDriftIssue")?,
            path: req_field(m, "path", "FileAnchorDriftIssue")?,
            expected_blake3: req_field(m, "expected_blake3", "FileAnchorDriftIssue")?,
            actual_blake3: opt_field(m, "actual_blake3", "FileAnchorDriftIssue")?,
            reason: req_field(m, "reason", "FileAnchorDriftIssue")?,
        })
    }
}

store_json_struct!(ContestedForkSummary, "ContestedForkSummary" {
    space_id,
    conflict_group,
    atom_ids,
});

store_json_struct!(ExpiredLeaseIssue, "ExpiredLeaseIssue" {
    atom_id,
    space_id,
    expired_at_ms,
    now_ms,
});

store_json_struct!(FrontmatterCollisionIssue, "FrontmatterCollisionIssue" {
    file,
    key,
    lines,
});

store_json_struct!(BrokenWikilinkIssue, "BrokenWikilinkIssue" {
    file,
    line,
    raw_link,
    target,
});

store_json_struct!(SecretPatternIssue, "SecretPatternIssue" {
    file,
    rule_id,
    hit_count,
});

impl ToJson for WorkspaceLintReport {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("workspace_dir".into(), path_to_json(&self.workspace_dir));
        if let Some(ref sf) = self.space_filter {
            m.insert("space_filter".into(), sf.to_json());
        }
        m.insert("clean".into(), self.clean.to_json());
        m.insert(
            "markdown_files_scanned".into(),
            self.markdown_files_scanned.to_json(),
        );
        m.insert(
            "contested_atom_count".into(),
            self.contested_atom_count.to_json(),
        );
        m.insert(
            "file_anchor_drifts".into(),
            self.file_anchor_drifts.to_json(),
        );
        m.insert(
            "unresolved_conflict_groups".into(),
            self.unresolved_conflict_groups.to_json(),
        );
        m.insert("expired_leases".into(), self.expired_leases.to_json());
        m.insert(
            "frontmatter_collisions".into(),
            self.frontmatter_collisions.to_json(),
        );
        m.insert("broken_wikilinks".into(), self.broken_wikilinks.to_json());
        m.insert(
            "secret_pattern_hits".into(),
            self.secret_pattern_hits.to_json(),
        );
        m.insert("total_issues".into(), self.total_issues.to_json());
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_path_field(out, &mut first, "workspace_dir", &self.workspace_dir);
        write_opt_skip_none(out, &mut first, "space_filter", &self.space_filter);
        write_field(out, &mut first, "clean", &self.clean);
        write_field(
            out,
            &mut first,
            "markdown_files_scanned",
            &self.markdown_files_scanned,
        );
        write_field(
            out,
            &mut first,
            "contested_atom_count",
            &self.contested_atom_count,
        );
        write_field(
            out,
            &mut first,
            "file_anchor_drifts",
            &self.file_anchor_drifts,
        );
        write_field(
            out,
            &mut first,
            "unresolved_conflict_groups",
            &self.unresolved_conflict_groups,
        );
        write_field(out, &mut first, "expired_leases", &self.expired_leases);
        write_field(
            out,
            &mut first,
            "frontmatter_collisions",
            &self.frontmatter_collisions,
        );
        write_field(out, &mut first, "broken_wikilinks", &self.broken_wikilinks);
        write_field(
            out,
            &mut first,
            "secret_pattern_hits",
            &self.secret_pattern_hits,
        );
        write_field(out, &mut first, "total_issues", &self.total_issues);
        out.push('}');
    }
}

impl FromJson for WorkspaceLintReport {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "WorkspaceLintReport")?;
        Ok(Self {
            workspace_dir: req_path_field(m, "workspace_dir", "WorkspaceLintReport")?,
            space_filter: opt_field(m, "space_filter", "WorkspaceLintReport")?,
            clean: req_field(m, "clean", "WorkspaceLintReport")?,
            markdown_files_scanned: req_field(m, "markdown_files_scanned", "WorkspaceLintReport")?,
            contested_atom_count: req_field(m, "contested_atom_count", "WorkspaceLintReport")?,
            file_anchor_drifts: req_field(m, "file_anchor_drifts", "WorkspaceLintReport")?,
            unresolved_conflict_groups: req_field(
                m,
                "unresolved_conflict_groups",
                "WorkspaceLintReport",
            )?,
            expired_leases: req_field(m, "expired_leases", "WorkspaceLintReport")?,
            frontmatter_collisions: req_field(m, "frontmatter_collisions", "WorkspaceLintReport")?,
            broken_wikilinks: req_field(m, "broken_wikilinks", "WorkspaceLintReport")?,
            secret_pattern_hits: req_field(m, "secret_pattern_hits", "WorkspaceLintReport")?,
            total_issues: req_field(m, "total_issues", "WorkspaceLintReport")?,
        })
    }
}

impl ToJson for MarkdownWikiExportReport {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("out_dir".into(), path_to_json(&self.out_dir));
        if let Some(ref sf) = self.space_filter {
            m.insert("space_filter".into(), sf.to_json());
        }
        m.insert("head_seq".into(), self.head_seq.to_json());
        m.insert("page_count".into(), self.page_count.to_json());
        m.insert("atom_count".into(), self.atom_count.to_json());
        m.insert("contested_count".into(), self.contested_count.to_json());
        m.insert("total_bytes".into(), self.total_bytes.to_json());
        m.insert("bundle_blake3_hex".into(), self.bundle_blake3_hex.to_json());
        m.insert("files".into(), self.files.to_json());
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_path_field(out, &mut first, "out_dir", &self.out_dir);
        write_opt_skip_none(out, &mut first, "space_filter", &self.space_filter);
        write_field(out, &mut first, "head_seq", &self.head_seq);
        write_field(out, &mut first, "page_count", &self.page_count);
        write_field(out, &mut first, "atom_count", &self.atom_count);
        write_field(out, &mut first, "contested_count", &self.contested_count);
        write_field(out, &mut first, "total_bytes", &self.total_bytes);
        write_field(
            out,
            &mut first,
            "bundle_blake3_hex",
            &self.bundle_blake3_hex,
        );
        write_field(out, &mut first, "files", &self.files);
        out.push('}');
    }
}

impl FromJson for MarkdownWikiExportReport {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let m = as_obj(v, "MarkdownWikiExportReport")?;
        Ok(Self {
            out_dir: req_path_field(m, "out_dir", "MarkdownWikiExportReport")?,
            space_filter: opt_field(m, "space_filter", "MarkdownWikiExportReport")?,
            head_seq: req_field(m, "head_seq", "MarkdownWikiExportReport")?,
            page_count: req_field(m, "page_count", "MarkdownWikiExportReport")?,
            atom_count: req_field(m, "atom_count", "MarkdownWikiExportReport")?,
            contested_count: req_field(m, "contested_count", "MarkdownWikiExportReport")?,
            total_bytes: req_field(m, "total_bytes", "MarkdownWikiExportReport")?,
            bundle_blake3_hex: req_field(m, "bundle_blake3_hex", "MarkdownWikiExportReport")?,
            files: req_field(m, "files", "MarkdownWikiExportReport")?,
        })
    }
}
