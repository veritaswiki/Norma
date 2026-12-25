use std::collections::BTreeMap;

use norma_core::{JsonValue, MAX_BUDGET_TOKENS, MIN_BUDGET_TOKENS, json_obj};
use norma_store::{MAX_DEREF_BYTES, MAX_STATUS_LIST_LIMIT};

pub const TOOL_MEM_COMPILE: &str = "mem_compile";
pub const TOOL_MEM_DEREF: &str = "mem_deref";
pub const TOOL_MEM_ASSERT: &str = "mem_assert";
pub const TOOL_MEM_ASSERT_BATCH: &str = "mem_assert_batch";
pub const TOOL_MEM_BLOB_PUT: &str = "mem_blob_put";
pub const TOOL_MEM_TRANSITION: &str = "mem_transition";
pub const TOOL_MEM_FEEDBACK: &str = "mem_feedback";
pub const TOOL_MEM_STATUS: &str = "mem_status";
pub const TOOL_MEM_WIKI_EXPORT: &str = "mem_wiki_export";

const TOOL_SPECS: &[(&str, &str, &str, &str)] = &[
    (
        TOOL_MEM_COMPILE,
        "Compile deterministic token-budgeted NORM/1 context (FROZEN_PREFIX, LAZY_HANDLES, SCOPED_DELTA) and lease a session frame. Consume prefix_block directly at byte 0 as the byte-identical frozen KV prefix (with zero volatile header bytes before it) and append handles_block/delta_block as the dynamic tail pulse; pass known_prefix_hash for unchanged-epoch short-circuiting. Always pass an explicit space_id (e.g. 'default', 'infra-lab', 'team-doc', 'sim'); omitting it defaults to 'global' which typically has 0 atoms.",
        "",
        "space_id|s|Memory space identifier. ALWAYS pass explicitly (common spaces: 'default', 'infra-lab', 'team-doc', 'sim'); omitting defaults to 'global', which typically returns 0 hits.\nworkspace|s|Optional workspace scope filter.\nrepo|s|Optional repository scope filter.\ntask|s|Optional task scope filter.\nsession|s|Optional session scope filter.\nactive_symbols|sa|Seed symbols for 1-hop symbol graph recall.\nquery|s|Lexical and operator-trigger recall query.\nmax_tokens|i:min_budget:max_budget|Hard token budget ceiling (64..=8192).\nprefix_ratio|n:0.0:0.8|Fraction of token budget reserved for FROZEN_PREFIX (0.0..=0.8).\nprev_frame_id|s|Previous frame_id for sound KV-cache epoch reuse.\nknown_prefix_hash|s|Caller-cached prefix_hash for unchanged-epoch short-circuiting (sets prefix_unchanged=true and omits prefix_block when unchanged).\ninclude_quarantine|b|Include session-local E0 quarantined hypotheses in delta recall.\ncheck_file_anchors|b|Verify FileDigest anchors against disk and exclude drifted atoms (default false).\nworkspace_dir|s|Optional directory root used to resolve relative FileDigest anchor paths when check_file_anchors is true.\nauto_deref_blobs|b|Automatically dereference emitted @blob handles inline within the <= 16 KiB outbound cap (default false).\nderef_byte_limit|i:1:max_deref|Optional byte ceiling for auto_deref_blobs (clamped to <= 16384).\ninclude_evidence_report|b|Include structured evidence-sufficiency metadata (coverage_gaps, unexpanded_blob_handles, bridge_candidates, suggested_followup_queries) in compile response (default false).\ndynamic_budget|b|Enable adaptive dynamic token-budget allocation based on query complexity within 64..=8192 while preserving frozen-prefix determinism (default false).\nmax_compile_rounds|i:1:3|Optional bounded multi-round iterative query planning rounds (1..=3, default 1).\nverify_evidence|b|Run deterministic evidence-pointer & arithmetic verifier gate over compiled evidence (default false).\nexplain|b|Include structured EXPLAIN decision attribution for selected items and excluded nearby candidates (default false).\nquestion_date|s|Optional calendar date anchor (e.g. YYYY-MM-DD) for resolving relative temporal expressions in the query.\nreference_timestamp_ms|i::|Optional reference Unix timestamp in milliseconds for resolving relative temporal expressions in the query.",
    ),
    (
        TOOL_MEM_DEREF,
        "Dereference specific atom or blob handles (bounded to <= 16 KiB egress).",
        "",
        "space_id|s|Optional space filter for short atom prefix resolution (common spaces: 'default', 'infra-lab', 'team-doc', 'sim').\natom_ids|sa|Atom IDs or @atom:<id8> prefixes to dereference.\nblob_ids|sa|Blob IDs or @blob:b3:<hex12> prefixes to dereference.\nbyte_offset|i:0:|Starting byte offset for blob slices.\nbyte_limit|i:1:max_deref|Maximum bytes per blob slice (capped at 16384).\ninclude_provenance|b|Include recent ledger provenance events for dereferenced atoms.\ninclude_quarantined|b|Include quarantined atoms (default false).\ninclude_superseded|b|Include superseded or tombstoned atoms (default false).\nneighbor_turn_radius|i:0:5|Optional conversational/temporal neighbor window radius around target atom_ids (0..=5, default 0).\nsection_id|s|Optional DocTree chapter/section identifier to dereference its extractive arc and byte-range handle.",
    ),
    (
        TOOL_MEM_ASSERT,
        "Assert, CAS-update, or supersede a canonical State, Operator, or Guard atom.",
        "kind",
        "kind|e:state,operator,guard|Atom variant: state, operator, or guard.\nsubject|s|State atom subject identifier (required when kind='state').\nslot|s|State atom slot name (required when kind='state').\ncardinality|e:single,set|State atom cardinality (default 'single').\nvalue_type|e:literal,int,bool,sym,blob_ref|Type used to parse state 'value' (default 'literal').\nvalue|s|String representation of the state value (required when kind='state').\ndomain|s|Operator domain (required when kind='operator').\nmatch_terms|sa|Operator trigger match terms.\nsteps|sa|Operator inline steps as 'cmd => expect' or 'cmd' (max 4).\npostcondition|s|Operator expected postcondition (required when kind='operator').\ntarget|s|Guard target identifier (required when kind='guard').\npolarity|e:require,forbid|Guard polarity: require or forbid (required when kind='guard').\nrule|s|Guard rule specification (required when kind='guard').\nredirect|s|Optional positive redirect action for a forbid guard.\nhard_pin|b|Pin guard into FROZEN_PREFIX when tier >= E2.\nspace_id|s|Target memory space ID. ALWAYS pass explicitly (common spaces: 'default', 'infra-lab', 'team-doc', 'sim'); omitting defaults to 'global'.\nworkspace|s|Optional workspace scope component.\nrepo|s|Optional repo scope component.\ntask|s|Optional task scope component.\nsession|s|Optional session scope component.\nwitness_kind|e:model_assertion,corroboration,tool_receipt,test_pass,command_exit,file_hash,principal_directive|Epistemic witness class (defaults to 'model_assertion').\nevidence_ref|s|Reference to deterministic evidence backing the assertion.\nattribution_verdict|e:attributed,confounded,no_entry|Optional causal attribution verdict ('attributed' required for learning-edge writes into E2/E3; 'confounded' and 'no_entry' are blocked from E2/E3).\nlearning_failure_pattern|s|Optional 3-field LearningEdge: failure pattern observed (all 3 learning_* fields required when any is set).\nlearning_root_cause|s|Optional 3-field LearningEdge: verified causal root cause behind the failure pattern.\nlearning_splitter_rule_update|s|Optional 3-field LearningEdge: durable guard/splitter rule update preventing recurrence.\nread_cut_seq|i:0:|Causal read-cut ledger sequence observed before writing.\nframe_id|s|Compiled frame_id observed before writing (tracks read_cut_seq and E0 ancestry).\nsupersedes_id|s|Existing atom_id explicitly superseded by this assertion.\nexpected_rev|i:1:|Expected revision for optimistic CAS checking.\nupdate_atom_id|s|Existing atom_id to update in-place via CAS.\noverride_supersession|b|Allow re-asserting a previously superseded/tombstoned body (requires witness >= E2).\nlease_seconds|i:1:|Optional lease duration in seconds from now.\nanchor_file|s|Optional file path for a FileDigest invalidation anchor (requires anchor_digest).\nanchor_digest|s|Expected BLAKE3 hex digest for anchor_file.\nblob_ids|sa|Referenced out-of-band blob IDs.\nauto_offload_blob|b|Automatically offload oversized (>256 token) state literals to content-addressed @blob handles (default true).\nfeedback_note|b|Record synthesized finding strictly as E0Hypothesis (Quarantine) requiring independent cross-session corroboration before promotion (forces witness_kind='model_assertion').\nidempotency_key|s|Optional client idempotency key for safe retries.",
    ),
    (
        TOOL_MEM_BLOB_PUT,
        "Store a content-addressed, ingress-redacted bulk artifact out-of-band and return its b3:<hex> handle.",
        "kind,content",
        "space_id|s|Space ID recorded on the ledger event. ALWAYS pass explicitly (common spaces: 'default', 'infra-lab', 'team-doc', 'sim'); omitting defaults to 'global'.\nkind|e:json,unified_diff,code_slice,diagnostic_log,script,text_utf8|Artifact category.\nhint|s|Short single-line description shown in @blob handles.\ncontent|s|UTF-8 artifact payload (redacted before hashing and persistence).\nidempotency_key|s|Optional client idempotency key for safe retries.",
    ),
    (
        TOOL_MEM_TRANSITION,
        "Execute an atomic epistemic or lifecycle transition on an atom, or run space GC compaction.",
        "action",
        "space_id|s|Target space ID (used by gc_compact; pass explicitly e.g. 'default', 'infra-lab', 'team-doc', 'sim'; omitting defaults to 'global').\natom_id|s|Target atom ID (required for all actions except gc_compact).\nexpected_rev|i:1:|Optional CAS expected revision.\naction|e:promote,corroborate,drift,reverify,quarantine,supersede,retract,gc_compact|State-machine transition action.\ntarget_tier|e:e0_hypothesis,e1_corroborated,e2_verified,e3_axiom|Target epistemic tier (required for action='promote').\nsource_event_seqs|ia|Independent source event sequences (required for action='corroborate').\nnew_atom_id|s|Replacement atom ID (required for action='supersede').\nretention_seq_delta|i:0:|Retention sequence horizon for action='gc_compact'.\nwitness_kind|e:model_assertion,corroboration,tool_receipt,test_pass,command_exit,file_hash,principal_directive,system_gc,outcome_feedback|Witness authorizing this transition.\nevidence_ref|s|Evidence reference for audit provenance.\nreason|s|Short rationale recorded on the ledger event.\nanchor_file|s|Optional refreshed file anchor path for action='reverify'.\nanchor_digest|s|Optional refreshed BLAKE3 file digest for action='reverify'.\nlease_seconds|i:1:|Optional refreshed lease duration in seconds for action='reverify'.\nidempotency_key|s|Optional client idempotency key for safe retries.",
    ),
    (
        TOOL_MEM_FEEDBACK,
        "Submit counterfactual outcome feedback for a compiled frame to update credit stats and apply attention-rent tax.",
        "frame_id,verdict",
        "frame_id|s|Frame ID returned by mem_compile.\ncited_atoms|sa|Atom IDs or 8-char prefixes cited during execution.\nverdict|e:verified_success,verified_failure,contradicted|Observed execution outcome verdict.\noutcome_kind|e:hit,miss,late_deref_rescue,false_abstention,stale_conflict|Optional query outcome telemetry class for bounded epistemic routing self-calibration.\nevidence_ref|s|Optional test or command receipt reference.\nidempotency_key|s|Optional client idempotency key for safe retries.",
    ),
    (
        TOOL_MEM_STATUS,
        "Inspect space telemetry (head_seq, prefix_epoch, prefix_hash), counts by status/tier, and bounded diagnostic lists.",
        "",
        "space_id|s|Optional space ID filter (common spaces: 'default', 'infra-lab', 'team-doc', 'sim'; omitted returns totals across all spaces and lists non-empty available_spaces).\nlist_quarantined|b|Include bounded list of quarantined atoms.\nlist_contested|b|Include bounded list of contested atoms.\nlist_drifted|b|Include bounded list of drifted atoms.\nlimit|i:1:max_status|Maximum atoms per diagnostic list (1..=50).",
    ),
];

const EXTRA_TOOL_SPECS: &[(&str, &str, &str, &str)] = &[
    (
        TOOL_MEM_ASSERT_BATCH,
        "Atomically assert a batch of State, Operator, or Guard atoms in a single transaction with incremental delta-field application.",
        "items",
        "space_id|s|Default target memory space ID for batch items.\nitems|oa|Array of atom assertion objects (up to 2048 per call).\ncanonicalize_dialogue|b|Enable deterministic 0-LLM dialogue canonicalization (coreference stack, temporal intervals, EAV single-value supersession, exemplar bank auto-mount).",
    ),
    (
        TOOL_MEM_WIKI_EXPORT,
        "Render a one-way read-only deterministic compiled Markdown wiki bundle (index.md, per-subject pages with wikilinks, contested conflict callouts, log.md, BLAKE3 provenance).",
        "",
        "space_id|s|Optional space ID filter.\ninclude_superseded|b|Include superseded atoms in rendered pages (default false).\npage|s|Optional relative page path to return only a single page.",
    ),
];

pub(crate) fn tool_allows_field(tool: &str, field: &str) -> bool {
    field != "idempotency_key"
        && TOOL_SPECS
            .iter()
            .chain(EXTRA_TOOL_SPECS.iter())
            .find(|&&(n, ..)| n == tool)
            .is_some_and(|&(.., spec)| spec.lines().any(|l| l.split('|').next() == Some(field)))
}

fn parse_prop(kind: &str, desc: &str) -> JsonValue {
    let bnd = |t: &str| match t {
        "min_budget" => Some(i64::from(MIN_BUDGET_TOKENS)),
        "max_budget" => Some(i64::from(MAX_BUDGET_TOKENS)),
        "max_deref" => i64::try_from(MAX_DEREF_BYTES).ok(),
        "max_status" => i64::try_from(MAX_STATUS_LIST_LIMIT).ok(),
        x => x.parse().ok(),
    };
    if let Some(v) = kind.strip_prefix("e:") {
        let opts: Vec<JsonValue> = v.split(',').map(JsonValue::from).collect();
        return json_obj!({ "type": "string", "enum": (JsonValue::Array(opts)), "description": desc });
    }
    if let Some(b) = kind.strip_prefix("i:") {
        let (lo, hi) = b.split_once(':').unwrap_or(("", ""));
        let mut m = BTreeMap::from([
            ("type".into(), JsonValue::from("integer")),
            ("description".into(), JsonValue::from(desc)),
        ]);
        if let Some(v) = bnd(lo) {
            m.insert("minimum".into(), JsonValue::from(v));
        }
        if let Some(v) = bnd(hi) {
            m.insert("maximum".into(), JsonValue::from(v));
        }
        return JsonValue::Object(m);
    }
    if let Some(b) = kind.strip_prefix("n:") {
        let (lo, hi) = b.split_once(':').unwrap_or(("0.0", "1.0"));
        let min_v = lo.parse::<f64>().unwrap_or(0.0);
        let max_v = hi.parse::<f64>().unwrap_or(1.0);
        return json_obj!({ "type": "number", "minimum": min_v, "maximum": max_v, "description": desc });
    }
    match kind {
        "b" => json_obj!({ "type": "boolean", "description": desc }),
        "sa" => {
            json_obj!({ "type": "array", "items": { "type": "string" }, "description": desc })
        }
        "ia" => {
            json_obj!({ "type": "array", "items": { "type": "integer" }, "description": desc })
        }
        "oa" => {
            json_obj!({ "type": "array", "items": { "type": "object" }, "description": desc })
        }
        _ => json_obj!({ "type": "string", "description": desc }),
    }
}

#[must_use]
pub fn tool_definitions() -> Vec<JsonValue> {
    TOOL_SPECS
        .iter()
        .map(|&(name, description, req, spec)| {
            let props: BTreeMap<String, JsonValue> = spec
                .lines()
                .filter_map(|l| {
                    let mut p = l.splitn(3, '|');
                    Some((p.next()?.into(), parse_prop(p.next()?, p.next()?)))
                })
                .collect();
            let mut s = BTreeMap::from([
                ("type".into(), JsonValue::from("object")),
                ("additionalProperties".into(), JsonValue::from(false)),
                ("properties".into(), JsonValue::Object(props)),
            ]);
            if !req.is_empty() {
                let req_vals: Vec<JsonValue> = req.split(',').map(JsonValue::from).collect();
                s.insert("required".into(), JsonValue::Array(req_vals));
            }
            json_obj!({
                "name": name,
                "description": description,
                "inputSchema": (JsonValue::Object(s))
            })
        })
        .collect()
}
