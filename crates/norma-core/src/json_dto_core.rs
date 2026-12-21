use std::collections::BTreeMap;

use crate::budget::KnapsackItem;
use crate::compiler::{CandidateAtom, CompileInput, CompiledContext};
use crate::json::{FromJson, JsonError, JsonValue, ToJson, write_json_escaped_str};
use crate::types::{
    Anchor, Atom, AtomKind, AtomValue, AttributionVerdict, Blob, BlobKind, BlobMeta, Cardinality,
    CompactStep, CreditStats, EpistemicTier, EventRecord, EventType, Frame, GuardPolarity,
    LearningEdge, LifecycleState, OutcomeVerdict, ScopeKey, WitnessKind,
};

use super::{
    as_obj, impl_json_str_enum, impl_json_struct, opt_field, req_field, req_str, write_field_val,
    write_opt_field_skip_none,
};

impl_json_str_enum!(
    EpistemicTier,
    "EpistemicTier",
    |s: &EpistemicTier| s.as_str(),
    EpistemicTier::from_str_opt
);
impl_json_str_enum!(
    LifecycleState,
    "LifecycleState",
    |s: &LifecycleState| s.as_str(),
    LifecycleState::from_str_opt
);
impl_json_str_enum!(
    Cardinality,
    "Cardinality",
    |s: &Cardinality| s.as_str(),
    Cardinality::from_str_opt
);
impl_json_str_enum!(
    GuardPolarity,
    "GuardPolarity",
    |s: &GuardPolarity| s.as_str(),
    GuardPolarity::from_str_opt
);
impl_json_str_enum!(
    WitnessKind,
    "WitnessKind",
    |s: &WitnessKind| s.as_str(),
    WitnessKind::from_str_opt
);
impl_json_str_enum!(
    AttributionVerdict,
    "AttributionVerdict",
    |s: &AttributionVerdict| s.as_str(),
    AttributionVerdict::from_str_opt
);
impl_json_str_enum!(
    OutcomeVerdict,
    "OutcomeVerdict",
    |s: &OutcomeVerdict| s.as_str(),
    OutcomeVerdict::from_str_opt
);
impl_json_str_enum!(
    BlobKind,
    "BlobKind",
    |s: &BlobKind| s.as_str(),
    BlobKind::from_str_opt
);
impl_json_str_enum!(
    EventType,
    "EventType",
    |s: &EventType| s.as_str(),
    EventType::from_str_opt
);

impl ToJson for ScopeKey {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("workspace".into(), self.workspace.to_json());
        map.insert("repo".into(), self.repo.to_json());
        map.insert("task".into(), self.task.to_json());
        map.insert("session".into(), self.session.to_json());
        JsonValue::Object(map)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field_val(out, &mut first, "workspace", &self.workspace);
        write_field_val(out, &mut first, "repo", &self.repo);
        write_field_val(out, &mut first, "task", &self.task);
        write_field_val(out, &mut first, "session", &self.session);
        out.push('}');
    }
}

impl FromJson for ScopeKey {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "ScopeKey")?;
        Ok(Self {
            workspace: opt_field(map, "workspace", "ScopeKey")?,
            repo: opt_field(map, "repo", "ScopeKey")?,
            task: opt_field(map, "task", "ScopeKey")?,
            session: opt_field(map, "session", "ScopeKey")?,
        })
    }
}
impl_json_struct!(CompactStep, "CompactStep" { cmd, expect });
impl_json_struct!(
    LearningEdge,
    "LearningEdge" {
        failure_pattern,
        root_cause,
        splitter_rule_update
    }
);
impl_json_struct!(
    CreditStats,
    "CreditStats" {
        alpha_milli,
        beta_milli,
        exposures,
        citations,
        ghost_exposures,
        last_outcome_seq
    }
);

impl ToJson for AtomValue {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        let (tag, val) = match self {
            Self::Int(n) => ("int", n.to_json()),
            Self::Bool(b) => ("bool", b.to_json()),
            Self::Sym(s) => ("sym", s.to_json()),
            Self::Literal(s) => ("literal", s.to_json()),
            Self::Tuple(items) => ("tuple", items.to_json()),
            Self::BlobRef(b) => ("blob_ref", b.to_json()),
        };
        map.insert(tag.to_owned(), val);
        JsonValue::Object(map)
    }
}

impl FromJson for AtomValue {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "AtomValue")?;
        if map.len() != 1 {
            return Err(JsonError::new("AtomValue expects single-key object"));
        }
        let (k, val) = map
            .iter()
            .next()
            .ok_or_else(|| JsonError::new("empty AtomValue object"))?;
        match k.as_str() {
            "int" => Ok(Self::Int(i64::from_json(val)?)),
            "bool" => Ok(Self::Bool(bool::from_json(val)?)),
            "sym" => Ok(Self::Sym(String::from_json(val)?)),
            "literal" => Ok(Self::Literal(String::from_json(val)?)),
            "tuple" => Ok(Self::Tuple(Vec::<Self>::from_json(val)?)),
            "blob_ref" => Ok(Self::BlobRef(String::from_json(val)?)),
            other => Err(JsonError::new(format!(
                "unknown AtomValue variant '{other}'"
            ))),
        }
    }
}

impl ToJson for AtomKind {
    fn to_json(&self) -> JsonValue {
        let mut outer = BTreeMap::new();
        let mut inner = BTreeMap::new();
        let tag = match self {
            Self::State {
                subject,
                slot,
                cardinality,
                value,
            } => {
                inner.insert("subject".to_owned(), subject.to_json());
                inner.insert("slot".to_owned(), slot.to_json());
                inner.insert("cardinality".to_owned(), cardinality.to_json());
                inner.insert("value".to_owned(), value.to_json());
                "state"
            }
            Self::Operator {
                domain,
                match_terms,
                steps,
                postcondition,
            } => {
                inner.insert("domain".to_owned(), domain.to_json());
                inner.insert("match_terms".to_owned(), match_terms.to_json());
                inner.insert("steps".to_owned(), steps.to_json());
                inner.insert("postcondition".to_owned(), postcondition.to_json());
                "operator"
            }
            Self::Guard {
                target,
                polarity,
                rule,
                redirect,
                hard_pin,
            } => {
                inner.insert("target".to_owned(), target.to_json());
                inner.insert("polarity".to_owned(), polarity.to_json());
                inner.insert("rule".to_owned(), rule.to_json());
                inner.insert("redirect".to_owned(), redirect.to_json());
                inner.insert("hard_pin".to_owned(), hard_pin.to_json());
                "guard"
            }
        };
        outer.insert(tag.to_owned(), JsonValue::Object(inner));
        JsonValue::Object(outer)
    }
}

impl FromJson for AtomKind {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let outer = as_obj(v, "AtomKind")?;
        if outer.len() != 1 {
            return Err(JsonError::new("AtomKind expects single-key object"));
        }
        let (tag, inner_val) = outer
            .iter()
            .next()
            .ok_or_else(|| JsonError::new("empty AtomKind object"))?;
        let map = as_obj(inner_val, "AtomKind")?;
        match tag.as_str() {
            "state" => Ok(Self::State {
                subject: req_field(map, "subject", "AtomKind::State")?,
                slot: req_field(map, "slot", "AtomKind::State")?,
                cardinality: req_field(map, "cardinality", "AtomKind::State")?,
                value: req_field(map, "value", "AtomKind::State")?,
            }),
            "operator" => Ok(Self::Operator {
                domain: req_field(map, "domain", "AtomKind::Operator")?,
                match_terms: req_field(map, "match_terms", "AtomKind::Operator")?,
                steps: req_field(map, "steps", "AtomKind::Operator")?,
                postcondition: req_field(map, "postcondition", "AtomKind::Operator")?,
            }),
            "guard" => Ok(Self::Guard {
                target: req_field(map, "target", "AtomKind::Guard")?,
                polarity: req_field(map, "polarity", "AtomKind::Guard")?,
                rule: req_field(map, "rule", "AtomKind::Guard")?,
                redirect: req_field(map, "redirect", "AtomKind::Guard")?,
                hard_pin: req_field(map, "hard_pin", "AtomKind::Guard")?,
            }),
            other => Err(JsonError::new(format!(
                "unknown AtomKind variant '{other}'"
            ))),
        }
    }
}

impl ToJson for Anchor {
    fn to_json(&self) -> JsonValue {
        let mut outer = BTreeMap::new();
        let mut inner = BTreeMap::new();
        let tag = match self {
            Self::FileDigest { path, blake3_hex } => {
                inner.insert("path".to_owned(), path.to_json());
                inner.insert("blake3_hex".to_owned(), blake3_hex.to_json());
                "file_digest"
            }
            Self::VcsRevision { repo, oid } => {
                inner.insert("repo".to_owned(), repo.to_json());
                inner.insert("oid".to_owned(), oid.to_json());
                "vcs_revision"
            }
            Self::ProbeHash {
                probe_key,
                expected_blake3_hex,
            } => {
                inner.insert("probe_key".to_owned(), probe_key.to_json());
                inner.insert(
                    "expected_blake3_hex".to_owned(),
                    expected_blake3_hex.to_json(),
                );
                "probe_hash"
            }
            Self::SchemaRev { target, rev } => {
                inner.insert("target".to_owned(), target.to_json());
                inner.insert("rev".to_owned(), rev.to_json());
                "schema_rev"
            }
            Self::LeaseUntilMs { unix_ms } => {
                inner.insert("unix_ms".to_owned(), unix_ms.to_json());
                "lease_until_ms"
            }
        };
        outer.insert(tag.to_owned(), JsonValue::Object(inner));
        JsonValue::Object(outer)
    }
}

impl FromJson for Anchor {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let outer = as_obj(v, "Anchor")?;
        if outer.len() != 1 {
            return Err(JsonError::new("Anchor expects single-key object"));
        }
        let (tag, inner_val) = outer
            .iter()
            .next()
            .ok_or_else(|| JsonError::new("empty Anchor object"))?;
        let map = as_obj(inner_val, "Anchor")?;
        match tag.as_str() {
            "file_digest" => Ok(Self::FileDigest {
                path: req_field(map, "path", "Anchor::FileDigest")?,
                blake3_hex: req_field(map, "blake3_hex", "Anchor::FileDigest")?,
            }),
            "vcs_revision" => Ok(Self::VcsRevision {
                repo: req_field(map, "repo", "Anchor::VcsRevision")?,
                oid: req_field(map, "oid", "Anchor::VcsRevision")?,
            }),
            "probe_hash" => Ok(Self::ProbeHash {
                probe_key: req_field(map, "probe_key", "Anchor::ProbeHash")?,
                expected_blake3_hex: req_field(map, "expected_blake3_hex", "Anchor::ProbeHash")?,
            }),
            "schema_rev" => Ok(Self::SchemaRev {
                target: req_field(map, "target", "Anchor::SchemaRev")?,
                rev: req_field(map, "rev", "Anchor::SchemaRev")?,
            }),
            "lease_until_ms" => Ok(Self::LeaseUntilMs {
                unix_ms: req_field(map, "unix_ms", "Anchor::LeaseUntilMs")?,
            }),
            other => Err(JsonError::new(format!("unknown Anchor variant '{other}'"))),
        }
    }
}

impl_json_struct!(
    Atom,
    "Atom" {
        atom_id,
        space_id,
        revision,
        scope,
        kind,
        slot_key,
        subjects,
        body_hash,
        tier,
        status,
        origin_seq,
        verified_seq,
        superseded_by,
        conflict_group,
        anchors,
        credit,
        token_len,
        deref_blobs,
        created_at_ms,
        updated_at_ms
    }
);
impl_json_struct!(
    BlobMeta,
    "BlobMeta" {
        blob_id,
        kind,
        byte_len,
        est_tokens,
        ref_count,
        created_seq,
        hint,
        created_at_ms
    }
);
impl_json_struct!(Blob, "Blob" { meta, data });
impl_json_struct!(
    Frame,
    "Frame" {
        frame_id,
        space_id,
        session_id,
        target_scope,
        epoch_num,
        epoch_base_seq,
        read_seq,
        prefix_hash,
        pinned_prefix,
        delta_exposed,
        budget_tokens,
        used_tokens,
        created_at_ms,
        expires_at_ms
    }
);
impl ToJson for EventRecord {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("seq".to_owned(), self.seq.to_json());
        map.insert("event_id".to_owned(), self.event_id.to_json());
        map.insert("space_id".to_owned(), self.space_id.to_json());
        map.insert("atom_id".to_owned(), self.atom_id.to_json());
        map.insert("event_type".to_owned(), self.event_type.to_json());
        map.insert("actor_harness".to_owned(), self.actor_harness.to_json());
        map.insert("actor_session".to_owned(), self.actor_session.to_json());
        map.insert("read_cut_seq".to_owned(), self.read_cut_seq.to_json());
        map.insert("causal_parents".to_owned(), self.causal_parents.to_json());
        map.insert("witness_kind".to_owned(), self.witness_kind.to_json());
        map.insert("witness_ref".to_owned(), self.witness_ref.to_json());
        map.insert("expected_rev".to_owned(), self.expected_rev.to_json());
        map.insert("resulting_rev".to_owned(), self.resulting_rev.to_json());
        map.insert("payload_json".to_owned(), self.payload_json.to_json());
        map.insert("prev_hash".to_owned(), self.prev_hash.to_json());
        map.insert("event_hash".to_owned(), self.event_hash.to_json());
        map.insert("hash_version".to_owned(), self.hash_version.to_json());
        map.insert("payload_digest".to_owned(), self.payload_digest.to_json());
        map.insert("created_at_ms".to_owned(), self.created_at_ms.to_json());
        JsonValue::Object(map)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field_val(out, &mut first, "seq", &self.seq);
        write_field_val(out, &mut first, "event_id", &self.event_id);
        write_field_val(out, &mut first, "space_id", &self.space_id);
        write_field_val(out, &mut first, "atom_id", &self.atom_id);
        write_field_val(out, &mut first, "event_type", &self.event_type);
        write_field_val(out, &mut first, "actor_harness", &self.actor_harness);
        write_field_val(out, &mut first, "actor_session", &self.actor_session);
        write_field_val(out, &mut first, "read_cut_seq", &self.read_cut_seq);
        write_field_val(out, &mut first, "causal_parents", &self.causal_parents);
        write_field_val(out, &mut first, "witness_kind", &self.witness_kind);
        write_field_val(out, &mut first, "witness_ref", &self.witness_ref);
        write_field_val(out, &mut first, "expected_rev", &self.expected_rev);
        write_field_val(out, &mut first, "resulting_rev", &self.resulting_rev);
        write_field_val(out, &mut first, "payload_json", &self.payload_json);
        write_field_val(out, &mut first, "prev_hash", &self.prev_hash);
        write_field_val(out, &mut first, "event_hash", &self.event_hash);
        write_field_val(out, &mut first, "hash_version", &self.hash_version);
        write_field_val(out, &mut first, "payload_digest", &self.payload_digest);
        write_field_val(out, &mut first, "created_at_ms", &self.created_at_ms);
        out.push('}');
    }
}

impl FromJson for EventRecord {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "EventRecord")?;
        let payload_digest = match map.get("payload_digest") {
            None | Some(JsonValue::Null) => [0u8; 32],
            Some(JsonValue::String(hex_str)) => crate::hex::decode_to_array::<32>(hex_str)
                .map_err(|e| JsonError::new(format!("EventRecord.payload_digest: {e}")))?,
            Some(val) => <[u8; 32]>::from_json(val)
                .map_err(|e| JsonError::new(format!("EventRecord.payload_digest: {e}")))?,
        };
        Ok(Self {
            seq: req_field(map, "seq", "EventRecord")?,
            event_id: req_field(map, "event_id", "EventRecord")?,
            space_id: req_field(map, "space_id", "EventRecord")?,
            atom_id: req_field(map, "atom_id", "EventRecord")?,
            event_type: req_field(map, "event_type", "EventRecord")?,
            actor_harness: req_field(map, "actor_harness", "EventRecord")?,
            actor_session: req_field(map, "actor_session", "EventRecord")?,
            read_cut_seq: req_field(map, "read_cut_seq", "EventRecord")?,
            causal_parents: req_field(map, "causal_parents", "EventRecord")?,
            witness_kind: req_field(map, "witness_kind", "EventRecord")?,
            witness_ref: req_field(map, "witness_ref", "EventRecord")?,
            expected_rev: opt_field(map, "expected_rev", "EventRecord")?,
            resulting_rev: req_field(map, "resulting_rev", "EventRecord")?,
            payload_json: req_field(map, "payload_json", "EventRecord")?,
            prev_hash: req_field(map, "prev_hash", "EventRecord")?,
            event_hash: req_field(map, "event_hash", "EventRecord")?,
            hash_version: opt_field::<u8>(map, "hash_version", "EventRecord")?.unwrap_or(1),
            payload_digest,
            created_at_ms: req_field(map, "created_at_ms", "EventRecord")?,
        })
    }
}
impl_json_struct!(
    KnapsackItem,
    "KnapsackItem" {
        index,
        gain_micro,
        tokens,
        mandatory
    }
);
impl_json_struct!(
    CandidateAtom,
    "CandidateAtom" {
        atom,
        struct_score_milli,
        trig_score_milli,
        lex_score_milli,
        sem_score_milli
    }
);
impl_json_struct!(
    CompileInput,
    "CompileInput" {
        space_id,
        session_id,
        target_scope,
        head_seq,
        budget_tokens,
        prefix_ratio_milli,
        prev_frame,
        known_prefix_hash,
        include_quarantine,
        prefix_eligible,
        candidates,
        referenced_blobs
    }
);

impl ToJson for CompiledContext {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("space_id".to_owned(), self.space_id.to_json());
        map.insert("epoch_num".to_owned(), self.epoch_num.to_json());
        map.insert("epoch_base_seq".to_owned(), self.epoch_base_seq.to_json());
        map.insert("prefix_hash".to_owned(), self.prefix_hash.to_json());
        map.insert("tokens_budget".to_owned(), self.tokens_budget.to_json());
        map.insert("pinned_prefix".to_owned(), self.pinned_prefix.to_json());
        map.insert("prefix_block".to_owned(), self.prefix_block.to_json());
        map.insert(
            "prefix_unchanged".to_owned(),
            self.prefix_unchanged.to_json(),
        );
        map.insert("snapshot_seq".to_owned(), self.snapshot_seq.to_json());
        map.insert("tokens_used".to_owned(), self.tokens_used.to_json());
        map.insert("handles_block".to_owned(), self.handles_block.to_json());
        map.insert("delta_block".to_owned(), self.delta_block.to_json());
        map.insert("delta_exposed".to_owned(), self.delta_exposed.to_json());
        map.insert("emitted_blobs".to_owned(), self.emitted_blobs.to_json());
        map.insert(
            "overflow_handles".to_owned(),
            self.overflow_handles.to_json(),
        );
        map.insert("full_text".to_owned(), self.full_text.to_json());
        if let Some(ref ans) = self.tier0_direct_answer {
            map.insert("tier0_direct_answer".to_owned(), ans.to_json());
        }
        JsonValue::Object(map)
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        write_field_val(out, &mut first, "space_id", &self.space_id);
        write_field_val(out, &mut first, "epoch_num", &self.epoch_num);
        write_field_val(out, &mut first, "epoch_base_seq", &self.epoch_base_seq);
        write_field_val(out, &mut first, "prefix_hash", &self.prefix_hash);
        write_field_val(out, &mut first, "tokens_budget", &self.tokens_budget);
        write_field_val(out, &mut first, "pinned_prefix", &self.pinned_prefix);
        write_field_val(out, &mut first, "prefix_block", &self.prefix_block);
        write_field_val(out, &mut first, "prefix_unchanged", &self.prefix_unchanged);
        write_field_val(out, &mut first, "snapshot_seq", &self.snapshot_seq);
        write_field_val(out, &mut first, "tokens_used", &self.tokens_used);
        write_field_val(out, &mut first, "handles_block", &self.handles_block);
        write_field_val(out, &mut first, "delta_block", &self.delta_block);
        write_field_val(out, &mut first, "delta_exposed", &self.delta_exposed);
        write_field_val(out, &mut first, "emitted_blobs", &self.emitted_blobs);
        write_field_val(out, &mut first, "overflow_handles", &self.overflow_handles);
        write_field_val(out, &mut first, "full_text", &self.full_text);
        write_opt_field_skip_none(
            out,
            &mut first,
            "tier0_direct_answer",
            &self.tier0_direct_answer,
        );
        out.push('}');
    }
}

impl FromJson for CompiledContext {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let map = as_obj(v, "CompiledContext")?;
        Ok(Self {
            space_id: req_field(map, "space_id", "CompiledContext")?,
            epoch_num: req_field(map, "epoch_num", "CompiledContext")?,
            epoch_base_seq: req_field(map, "epoch_base_seq", "CompiledContext")?,
            prefix_hash: req_field(map, "prefix_hash", "CompiledContext")?,
            tokens_budget: req_field(map, "tokens_budget", "CompiledContext")?,
            pinned_prefix: req_field(map, "pinned_prefix", "CompiledContext")?,
            prefix_block: req_field(map, "prefix_block", "CompiledContext")?,
            prefix_unchanged: req_field(map, "prefix_unchanged", "CompiledContext")?,
            snapshot_seq: req_field(map, "snapshot_seq", "CompiledContext")?,
            tokens_used: req_field(map, "tokens_used", "CompiledContext")?,
            handles_block: req_field(map, "handles_block", "CompiledContext")?,
            delta_block: req_field(map, "delta_block", "CompiledContext")?,
            delta_exposed: req_field(map, "delta_exposed", "CompiledContext")?,
            emitted_blobs: req_field(map, "emitted_blobs", "CompiledContext")?,
            overflow_handles: req_field(map, "overflow_handles", "CompiledContext")?,
            full_text: req_field(map, "full_text", "CompiledContext")?,
            tier0_direct_answer: opt_field(map, "tier0_direct_answer", "CompiledContext")?,
        })
    }
}
