use std::net::SocketAddr;
use std::path::PathBuf;

use crate::cli::{
    AssertArgs, BenchArgs, CliAtomKind, CliCardinality, CliGuardPolarity, CliValueType, Command,
    CompactArgs, CompileArgs, CompileFormat, DerefArgs, DiagnoseArgs, DoctorArgs, ExportArgs,
    ExportFormat, FeedbackNoteArgs, ImportArgs, ImportFormat, IngestSessionsArgs, InspectArgs,
    McpArgs, RecallArgs, ScopeArgs, ServeArgs, TransitionArgs,
};
use crate::cli_parse::{ArgStream, err_arg};
use crate::error::CliError;

fn parse_scope(cur: &mut ArgStream, flag: &str, scope: &mut ScopeArgs) -> Result<bool, CliError> {
    match flag {
        "--space" => scope.space = cur.next_str(flag)?,
        "--workspace" => scope.workspace = Some(cur.next_str(flag)?),
        "--repo" => scope.repo = Some(cur.next_str(flag)?),
        "--task" => scope.task = Some(cur.next_str(flag)?),
        "--session" => scope.session = Some(cur.next_str(flag)?),
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn parse_serve(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut uds = std::env::var_os("NORMA_UDS_PATH")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mut uds_upstream = None;
    let mut bind: Option<SocketAddr> = match std::env::var("NORMA_BIND") {
        Ok(raw) if !raw.trim().is_empty() => Some(
            raw.trim()
                .parse::<SocketAddr>()
                .map_err(|e| err_arg(format!("invalid NORMA_BIND '{raw}': {e}")))?,
        ),
        _ => None,
    };
    let mut allowed_hosts = Vec::new();
    let mut auth_token = std::env::var("NORMA_AUTH_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut allow_non_loopback = false;
    let mut max_in_flight = 64usize;
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--uds" => uds = Some(PathBuf::from(cur.next_str("--uds")?)),
            "--uds-upstream" => uds_upstream = Some(PathBuf::from(cur.next_str("--uds-upstream")?)),
            "--bind" => bind = Some(cur.next_parse("--bind")?),
            "--allowed-host" => allowed_hosts.push(cur.next_str("--allowed-host")?),
            "--auth-token" => auth_token = Some(cur.next_str("--auth-token")?),
            "--allow-non-loopback" => allow_non_loopback = true,
            "--max-in-flight" => max_in_flight = cur.next_parse("--max-in-flight")?,
            _ => return Err(err_arg(format!("unknown argument for serve: {arg}"))),
        }
    }
    Ok(Command::Serve(ServeArgs {
        uds,
        uds_upstream,
        bind,
        allowed_hosts,
        auth_token,
        allow_non_loopback,
        max_in_flight,
    }))
}

pub(super) fn parse_mcp(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = McpArgs {
        harness: "mcp".into(),
        agent: "agent".into(),
        session: "default".into(),
    };
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--harness" => a.harness = cur.next_str("--harness")?,
            "--agent" => a.agent = cur.next_str("--agent")?,
            "--session" => a.session = cur.next_str("--session")?,
            _ => return Err(err_arg(format!("unknown argument for mcp: {arg}"))),
        }
    }
    Ok(Command::Mcp(a))
}

pub(super) fn parse_compile(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = CompileArgs {
        scope: ScopeArgs {
            space: "global".into(),
            workspace: None,
            repo: None,
            task: None,
            session: None,
        },
        symbols: Vec::new(),
        query: String::new(),
        max_tokens: 1_500,
        prefix_ratio: 0.4,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        check_file_anchors: false,
        workspace_dir: None,
        question_date: None,
        reference_timestamp_ms: None,
        format: CompileFormat::Text,
    };
    while let Some(arg) = cur.next_flag()? {
        if parse_scope(cur, &arg, &mut a.scope)? {
            continue;
        }
        match arg.as_str() {
            "--symbol" => a.symbols.push(cur.next_str("--symbol")?),
            "--query" => a.query = cur.next_str("--query")?,
            "--max-tokens" => a.max_tokens = cur.next_parse("--max-tokens")?,
            "--prefix-ratio" => a.prefix_ratio = cur.next_parse("--prefix-ratio")?,
            "--prev-frame" => a.prev_frame = Some(cur.next_str("--prev-frame")?),
            "--known-prefix-hash" => {
                a.known_prefix_hash = Some(cur.next_str("--known-prefix-hash")?);
            }
            "--include-quarantine" => a.include_quarantine = true,
            "--check-file-anchors" => a.check_file_anchors = true,
            "--workspace-dir" => {
                a.workspace_dir = Some(PathBuf::from(cur.next_str("--workspace-dir")?))
            }
            "--question-date" => a.question_date = Some(cur.next_str("--question-date")?),
            "--reference-timestamp-ms" => {
                a.reference_timestamp_ms = Some(cur.next_parse("--reference-timestamp-ms")?);
            }
            "--format" => {
                let raw = cur.next_str("--format")?;
                a.format = match raw.to_ascii_lowercase().as_str() {
                    "text" => CompileFormat::Text,
                    "json" => CompileFormat::Json,
                    _ => return Err(err_arg(format!("invalid --format '{raw}' (text|json)"))),
                };
            }
            _ => return Err(err_arg(format!("unknown argument for compile: {arg}"))),
        }
    }
    Ok(Command::Compile(a))
}

pub(super) fn parse_recall_or_explain(
    cur: &mut ArgStream,
    explain_cmd: bool,
) -> Result<Command, CliError> {
    let mut a = RecallArgs {
        query: String::new(),
        space: "global".into(),
        scope: None,
        workspace: None,
        repo: None,
        task: None,
        session: None,
        symbols: Vec::new(),
        limit: 12,
        include_quarantine: false,
        check_file_anchors: false,
        workspace_dir: None,
        explain: explain_cmd,
        question_date: None,
        reference_timestamp_ms: None,
        db: None,
        json: false,
    };
    let mut saw_query = false;
    while let Some(tok) = cur.next_any()? {
        if !tok.starts_with('-') && !saw_query {
            a.query = tok;
            saw_query = true;
            continue;
        }
        if !tok.starts_with('-') {
            return Err(err_arg(format!("unexpected positional argument: {tok}")));
        }
        match tok.as_str() {
            "--query" => a.query = cur.next_str("--query")?,
            "--space" => a.space = cur.next_str("--space")?,
            "--scope" => a.scope = Some(cur.next_str("--scope")?),
            "--workspace" => a.workspace = Some(cur.next_str("--workspace")?),
            "--repo" => a.repo = Some(cur.next_str("--repo")?),
            "--task" => a.task = Some(cur.next_str("--task")?),
            "--session" => a.session = Some(cur.next_str("--session")?),
            "--symbol" => a.symbols.push(cur.next_str("--symbol")?),
            "--limit" => a.limit = cur.next_parse("--limit")?,
            "--include-quarantine" => a.include_quarantine = true,
            "--check-file-anchors" => a.check_file_anchors = true,
            "--workspace-dir" => {
                a.workspace_dir = Some(PathBuf::from(cur.next_str("--workspace-dir")?))
            }
            "--explain" => a.explain = true,
            "--question-date" => a.question_date = Some(cur.next_str("--question-date")?),
            "--reference-timestamp-ms" => {
                a.reference_timestamp_ms = Some(cur.next_parse("--reference-timestamp-ms")?);
            }
            "--db" => a.db = Some(PathBuf::from(cur.next_str("--db")?)),
            "--json" => a.json = true,
            _ => return Err(err_arg(format!("unknown argument: {tok}"))),
        }
    }
    Ok(if explain_cmd {
        Command::Explain(a)
    } else {
        Command::Recall(a)
    })
}

pub(super) fn parse_assert(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = AssertArgs {
        scope: ScopeArgs {
            space: "global".into(),
            workspace: None,
            repo: None,
            task: None,
            session: None,
        },
        kind: CliAtomKind::State,
        subject: None,
        slot: None,
        cardinality: CliCardinality::Single,
        value: None,
        value_type: CliValueType::Literal,
        domain: None,
        match_terms: Vec::new(),
        steps: Vec::new(),
        postcondition: None,
        target: None,
        polarity: None,
        rule: None,
        redirect: None,
        hard_pin: false,
        witness: "model_assertion".into(),
        evidence_ref: String::new(),
        read_cut_seq: 0,
        supersedes_id: None,
        expected_rev: None,
        lease_seconds: None,
        anchor_file: None,
        anchor_digest: None,
        workspace_dir: None,
        update_atom_id: None,
        override_supersession: false,
        blob_ids: Vec::new(),
        json: false,
    };
    while let Some(arg) = cur.next_flag()? {
        if parse_scope(cur, &arg, &mut a.scope)? {
            continue;
        }
        match arg.as_str() {
            "--kind" => {
                let raw = cur.next_str("--kind")?;
                a.kind = match raw.to_ascii_lowercase().as_str() {
                    "state" => CliAtomKind::State,
                    "operator" => CliAtomKind::Operator,
                    "guard" => CliAtomKind::Guard,
                    _ => return Err(err_arg(format!("invalid --kind '{raw}'"))),
                };
            }
            "--subject" => a.subject = Some(cur.next_str("--subject")?),
            "--slot" => a.slot = Some(cur.next_str("--slot")?),
            "--cardinality" => {
                let raw = cur.next_str("--cardinality")?;
                a.cardinality = match raw.to_ascii_lowercase().as_str() {
                    "single" => CliCardinality::Single,
                    "set" => CliCardinality::Set,
                    _ => return Err(err_arg(format!("invalid --cardinality '{raw}'"))),
                };
            }
            "--value" => a.value = Some(cur.next_str("--value")?),
            "--value-type" => {
                let raw = cur.next_str("--value-type")?;
                a.value_type = match raw.to_ascii_lowercase().as_str() {
                    "literal" => CliValueType::Literal,
                    "int" => CliValueType::Int,
                    "bool" => CliValueType::Bool,
                    "sym" => CliValueType::Sym,
                    "blob_ref" | "blob-ref" => CliValueType::BlobRef,
                    _ => return Err(err_arg(format!("invalid --value-type '{raw}'"))),
                };
            }
            "--domain" => a.domain = Some(cur.next_str("--domain")?),
            "--match" | "--match-term" => a.match_terms.push(cur.next_str(&arg)?),
            "--step" => a.steps.push(cur.next_str("--step")?),
            "--postcondition" => a.postcondition = Some(cur.next_str("--postcondition")?),
            "--target" => a.target = Some(cur.next_str("--target")?),
            "--polarity" => {
                let raw = cur.next_str("--polarity")?;
                a.polarity = Some(match raw.to_ascii_lowercase().as_str() {
                    "require" => CliGuardPolarity::Require,
                    "forbid" => CliGuardPolarity::Forbid,
                    _ => return Err(err_arg(format!("invalid --polarity '{raw}'"))),
                });
            }
            "--rule" => a.rule = Some(cur.next_str("--rule")?),
            "--redirect" => a.redirect = Some(cur.next_str("--redirect")?),
            "--hard-pin" => a.hard_pin = true,
            "--witness" => a.witness = cur.next_str("--witness")?,
            "--evidence-ref" => a.evidence_ref = cur.next_str("--evidence-ref")?,
            "--read-cut-seq" => a.read_cut_seq = cur.next_parse("--read-cut-seq")?,
            "--supersedes-id" => a.supersedes_id = Some(cur.next_str("--supersedes-id")?),
            "--expected-rev" => a.expected_rev = Some(cur.next_parse("--expected-rev")?),
            "--lease-seconds" => a.lease_seconds = Some(cur.next_parse("--lease-seconds")?),
            "--anchor-file" => a.anchor_file = Some(cur.next_str("--anchor-file")?),
            "--anchor-digest" => a.anchor_digest = Some(cur.next_str("--anchor-digest")?),
            "--workspace-dir" => {
                a.workspace_dir = Some(PathBuf::from(cur.next_str("--workspace-dir")?))
            }
            "--update-atom-id" => a.update_atom_id = Some(cur.next_str("--update-atom-id")?),
            "--override-supersession" => a.override_supersession = true,
            "--blob" | "--blob-id" => a.blob_ids.push(cur.next_str(&arg)?),
            "--json" => a.json = true,
            _ => return Err(err_arg(format!("unknown argument for assert: {arg}"))),
        }
    }
    Ok(Command::Assert(Box::new(a)))
}

pub(super) fn parse_feedback_note(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut scope = ScopeArgs {
        space: "global".into(),
        workspace: None,
        repo: None,
        task: None,
        session: None,
    };
    let (mut subject, mut slot, mut value, mut evidence_ref, mut frame_id, mut json) =
        (None, None, None, String::new(), None, false);
    while let Some(arg) = cur.next_flag()? {
        if parse_scope(cur, &arg, &mut scope)? {
            continue;
        }
        match arg.as_str() {
            "--subject" => subject = Some(cur.next_str("--subject")?),
            "--slot" => slot = Some(cur.next_str("--slot")?),
            "--value" => value = Some(cur.next_str("--value")?),
            "--evidence-ref" => evidence_ref = cur.next_str("--evidence-ref")?,
            "--frame-id" => frame_id = Some(cur.next_str("--frame-id")?),
            "--json" => json = true,
            _ => {
                return Err(err_arg(format!(
                    "unknown argument for feedback-note: {arg}"
                )));
            }
        }
    }
    Ok(Command::FeedbackNote(FeedbackNoteArgs {
        scope,
        subject: subject.ok_or_else(|| err_arg("--subject is required for feedback-note"))?,
        slot: slot.ok_or_else(|| err_arg("--slot is required for feedback-note"))?,
        value: value.ok_or_else(|| err_arg("--value is required for feedback-note"))?,
        evidence_ref,
        frame_id,
        json,
    }))
}

pub(super) fn parse_deref(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = DerefArgs {
        space: None,
        atoms: Vec::new(),
        blobs: Vec::new(),
        byte_offset: 0,
        byte_limit: 65_536,
        include_provenance: false,
        include_quarantined: false,
        include_superseded: false,
    };
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--space" => a.space = Some(cur.next_str("--space")?),
            "--atom" => a.atoms.push(cur.next_str("--atom")?),
            "--blob" => a.blobs.push(cur.next_str("--blob")?),
            "--byte-offset" => a.byte_offset = cur.next_parse("--byte-offset")?,
            "--byte-limit" => a.byte_limit = cur.next_parse("--byte-limit")?,
            "--include-provenance" => a.include_provenance = true,
            "--include-quarantined" => a.include_quarantined = true,
            "--include-superseded" => a.include_superseded = true,
            _ => return Err(err_arg(format!("unknown argument for deref: {arg}"))),
        }
    }
    Ok(Command::Deref(a))
}

pub(super) fn parse_inspect(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = InspectArgs {
        space: None,
        atom: None,
        quarantined: false,
        contested: false,
        drifted: false,
        events: 0,
        verify_chain: false,
        verify_projection: false,
    };
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--space" => a.space = Some(cur.next_str("--space")?),
            "--atom" => a.atom = Some(cur.next_str("--atom")?),
            "--quarantined" => a.quarantined = true,
            "--contested" => a.contested = true,
            "--drifted" => a.drifted = true,
            "--events" => a.events = cur.next_parse("--events")?,
            "--verify-chain" => a.verify_chain = true,
            "--verify-projection" => a.verify_projection = true,
            _ => return Err(err_arg(format!("unknown argument for inspect: {arg}"))),
        }
    }
    Ok(Command::Inspect(a))
}

pub(super) fn parse_doctor(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = DoctorArgs {
        uds: std::env::var_os("NORMA_UDS_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        workspace: None,
        space: None,
        json: false,
    };
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--uds" => a.uds = Some(PathBuf::from(cur.next_str("--uds")?)),
            "--workspace" => a.workspace = Some(PathBuf::from(cur.next_str("--workspace")?)),
            "--space" => a.space = Some(cur.next_str("--space")?),
            "--json" => a.json = true,
            _ => return Err(err_arg(format!("unknown argument for doctor: {arg}"))),
        }
    }
    Ok(Command::Doctor(a))
}

pub(super) fn parse_bench(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = BenchArgs {
        records: 1_000,
        edges: 2_000,
        concurrency: 8,
        iterations: 200,
        threads: Vec::new(),
        json: false,
    };
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--records" => a.records = cur.next_parse("--records")?,
            "--edges" => a.edges = cur.next_parse("--edges")?,
            "--concurrency" => a.concurrency = cur.next_parse("--concurrency")?,
            "--iterations" => a.iterations = cur.next_parse("--iterations")?,
            "--threads" => {
                let raw = cur.next_str("--threads")?;
                for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let n = part
                        .parse::<usize>()
                        .map_err(|_| err_arg(format!("invalid --threads value '{part}'")))?;
                    a.threads.push(n);
                }
            }
            "--json" => a.json = true,
            _ => return Err(err_arg(format!("unknown argument for bench: {arg}"))),
        }
    }
    Ok(Command::Bench(a))
}

pub(super) fn parse_export(cur: &mut ArgStream) -> Result<Command, CliError> {
    let (mut out, mut format, mut space, mut include_superseded) =
        (None, ExportFormat::Jsonl, None, false);
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(cur.next_str("--out")?)),
            "--format" => {
                let raw = cur.next_str("--format")?;
                format = match raw.to_ascii_lowercase().as_str() {
                    "jsonl" => ExportFormat::Jsonl,
                    "nmg1-backup" | "nmg1_backup" | "segment-backup" => ExportFormat::Nmg1Backup,
                    "markdown-wiki" | "markdown_wiki" => ExportFormat::MarkdownWiki,
                    _ => {
                        return Err(err_arg(format!(
                            "invalid --format '{raw}' (expected jsonl|nmg1-backup|markdown-wiki)"
                        )));
                    }
                };
            }
            "--space" => space = Some(cur.next_str("--space")?),
            "--include-superseded" => include_superseded = true,
            _ => return Err(err_arg(format!("unknown argument for export: {arg}"))),
        }
    }
    Ok(Command::Export(ExportArgs {
        out: out.ok_or_else(|| err_arg("--out is required for export"))?,
        format,
        space,
        include_superseded,
    }))
}

pub(super) fn parse_import(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = ImportArgs {
        input: None,
        format: ImportFormat::Jsonl,
        verify_only: false,
        all: false,
        nowledge: false,
        agents: false,
        db: None,
        nowledge_url: None,
        nowledge_content_db: None,
        max_blob_bytes: None,
        dry_run: false,
        json: false,
    };
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--in" => a.input = Some(PathBuf::from(cur.next_str("--in")?)),
            "--format" => {
                let raw = cur.next_str("--format")?;
                a.format = match raw.to_ascii_lowercase().as_str() {
                    "jsonl" => ImportFormat::Jsonl,
                    _ => return Err(err_arg(format!("invalid --format '{raw}' (jsonl)"))),
                };
            }
            "--verify-only" => a.verify_only = true,
            "--all" => a.all = true,
            "--nowledge" => a.nowledge = true,
            "--agents" => a.agents = true,
            "--db" => a.db = Some(PathBuf::from(cur.next_str("--db")?)),
            "--nowledge-url" => a.nowledge_url = Some(cur.next_str("--nowledge-url")?),
            "--nowledge-content-db" => {
                a.nowledge_content_db = Some(PathBuf::from(cur.next_str("--nowledge-content-db")?));
            }
            "--max-blob-bytes" => a.max_blob_bytes = Some(cur.next_parse("--max-blob-bytes")?),
            "--dry-run" => a.dry_run = true,
            "--json" => a.json = true,
            _ => return Err(err_arg(format!("unknown argument for import: {arg}"))),
        }
    }
    Ok(Command::Import(a))
}

pub(super) fn parse_compact(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = CompactArgs {
        db: None,
        dry_run: false,
        keep_events: false,
        prune_diagnostic_logs: false,
        json: false,
    };
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--db" => a.db = Some(PathBuf::from(cur.next_str("--db")?)),
            "--dry-run" => a.dry_run = true,
            "--keep-events" => a.keep_events = true,
            "--prune-diagnostic-logs" => a.prune_diagnostic_logs = true,
            "--json" => a.json = true,
            _ => return Err(err_arg(format!("unknown argument for compact: {arg}"))),
        }
    }
    Ok(Command::Compact(a))
}

pub(super) fn parse_diagnose(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = DiagnoseArgs {
        scope: ScopeArgs {
            space: "global".into(),
            workspace: None,
            repo: None,
            task: None,
            session: None,
        },
        query: String::new(),
        budget: 1_500,
        db: None,
        json: false,
    };
    while let Some(arg) = cur.next_flag()? {
        if parse_scope(cur, &arg, &mut a.scope)? {
            continue;
        }
        match arg.as_str() {
            "--query" => a.query = cur.next_str("--query")?,
            "--budget" => a.budget = cur.next_parse("--budget")?,
            "--db" => a.db = Some(PathBuf::from(cur.next_str("--db")?)),
            "--json" => a.json = true,
            _ => return Err(err_arg(format!("unknown argument for diagnose: {arg}"))),
        }
    }
    if a.query.trim().is_empty() {
        return Err(err_arg("--query <QUERY> is required for diagnose"));
    }
    Ok(Command::Diagnose(a))
}

pub(super) fn parse_ingest_sessions(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut space = String::from("default");
    let mut format = String::from("jsonl");
    let mut input: Option<PathBuf> = None;
    let mut db: Option<PathBuf> = None;
    let mut json = false;
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--space" => space = cur.next_str("--space")?,
            "--format" => format = cur.next_str("--format")?,
            "--input" => input = Some(PathBuf::from(cur.next_str("--input")?)),
            "--db" => db = Some(PathBuf::from(cur.next_str("--db")?)),
            "--json" => json = true,
            _ => {
                return Err(err_arg(format!(
                    "unknown argument for ingest-sessions: {arg}"
                )));
            }
        }
    }
    let input_path =
        input.ok_or_else(|| err_arg("--input <path> is required for ingest-sessions"))?;
    Ok(Command::IngestSessions(IngestSessionsArgs {
        space,
        format,
        input: input_path,
        db,
        json,
    }))
}

pub(super) fn parse_transition(cur: &mut ArgStream) -> Result<Command, CliError> {
    let mut a = TransitionArgs {
        space: None,
        atom_id: None,
        expected_rev: None,
        action: String::new(),
        target_tier: None,
        source_event_seqs: Vec::new(),
        new_atom_id: None,
        retention_seq_delta: None,
        witness: None,
        evidence_ref: String::new(),
        reason: None,
        anchor_file: None,
        anchor_digest: None,
        workspace_dir: None,
        lease_seconds: None,
        session: None,
        json: false,
    };
    while let Some(arg) = cur.next_flag()? {
        match arg.as_str() {
            "--space" => a.space = Some(cur.next_str("--space")?),
            "--atom" | "--atom-id" => a.atom_id = Some(cur.next_str(&arg)?),
            "--expected-rev" => a.expected_rev = Some(cur.next_parse("--expected-rev")?),
            "--action" => a.action = cur.next_str("--action")?,
            "--target-tier" => a.target_tier = Some(cur.next_str("--target-tier")?),
            "--source-event-seq" | "--source-event-seqs" => {
                let raw = cur.next_str(&arg)?;
                for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let seq = part
                        .parse::<u64>()
                        .map_err(|_| err_arg(format!("invalid {arg} value '{part}'")))?;
                    a.source_event_seqs.push(seq);
                }
            }
            "--new-atom-id" => a.new_atom_id = Some(cur.next_str("--new-atom-id")?),
            "--retention-seq-delta" => {
                a.retention_seq_delta = Some(cur.next_parse("--retention-seq-delta")?);
            }
            "--witness" => a.witness = Some(cur.next_str("--witness")?),
            "--evidence-ref" => a.evidence_ref = cur.next_str("--evidence-ref")?,
            "--reason" => a.reason = Some(cur.next_str("--reason")?),
            "--anchor-file" => a.anchor_file = Some(cur.next_str("--anchor-file")?),
            "--anchor-digest" => a.anchor_digest = Some(cur.next_str("--anchor-digest")?),
            "--workspace-dir" => {
                a.workspace_dir = Some(PathBuf::from(cur.next_str("--workspace-dir")?));
            }
            "--lease-seconds" => a.lease_seconds = Some(cur.next_parse("--lease-seconds")?),
            "--session" => a.session = Some(cur.next_str("--session")?),
            "--json" => a.json = true,
            _ => return Err(err_arg(format!("unknown argument for transition: {arg}"))),
        }
    }
    if a.action.trim().is_empty() {
        return Err(err_arg("--action is required for transition"));
    }
    Ok(Command::Transition(Box::new(a)))
}
