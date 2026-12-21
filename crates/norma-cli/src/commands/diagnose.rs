use norma_store::NormaStore;
use norma_store::recall::{DiagnoseReport, DiagnoseRequest, diagnose_query};

use super::{emit_output, err_arg};
use crate::cli::DiagnoseArgs;
use crate::error::CliError;

pub(crate) fn build_diagnose_report(
    store: &NormaStore,
    a: &DiagnoseArgs,
) -> Result<DiagnoseReport, CliError> {
    let space = a.scope.space.trim();
    if space.is_empty() {
        return Err(err_arg("--space must not be empty"));
    }
    let q = a.query.trim();
    if q.is_empty() {
        return Err(err_arg("--query must not be empty for diagnose"));
    }
    if a.budget == 0 {
        return Err(err_arg("--budget must be >= 1"));
    }
    let mut req = DiagnoseRequest::new(space, q);
    req.target_scope = a.scope.to_scope_key();
    req.budget_tokens = a.budget;
    Ok(diagnose_query(store, &req)?)
}

pub(crate) fn print_diagnose_summary(rep: &DiagnoseReport) {
    println!(
        "DIAGNOSE space={} scope={} intent={} decision2={} zero_vec={} vector_calls={} llm_calls={} elapsed_us={}",
        rep.space_id,
        rep.scope,
        rep.intent,
        rep.decision_engine_enabled,
        rep.zero_embedding_enforced,
        rep.vector_calls,
        rep.llm_calls,
        rep.total_elapsed_us
    );
    println!(
        "BUDGET used={}/{} prefix={} handles={} delta={} prefix_unchanged={} exposed={}",
        rep.budget.tokens_used,
        rep.budget.budget_tokens,
        rep.budget.prefix_tokens,
        rep.budget.handles_tokens,
        rep.budget.delta_tokens,
        rep.budget.prefix_unchanged,
        rep.budget.delta_exposed_count
    );
    for st in &rep.waterfall {
        println!(
            "  [{}/7] {} [{}] {}us :: {}",
            st.stage_index, st.stage_name, st.status, st.elapsed_us, st.detail
        );
    }
    if !rep.decision_verdicts.is_empty() {
        println!("DECISION2_VERDICTS ({}):", rep.decision_verdicts.len());
        for v in &rep.decision_verdicts {
            let item = v
                .item_id
                .map_or_else(|| "query".to_owned(), |id| format!("item:{id}"));
            println!(
                "  {} ({}, {}) win={} prob={} expected={} entropy={} spread_conf={} margin={}",
                v.question_key,
                v.question_kind,
                item,
                v.winning_index,
                v.prob_milli,
                v.expected_score_milli,
                v.entropy_milli,
                v.spread_confidence_milli,
                v.margin_milli
            );
        }
    }
}

pub(crate) fn run_diagnose_cmd(store: &NormaStore, a: &DiagnoseArgs) -> Result<(), CliError> {
    let rep = build_diagnose_report(store, a)?;
    emit_output(a.json, &rep, print_diagnose_summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ParseOutcome;
    use crate::cli::{Cli, Command};
    use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
    use norma_store::{AssertRequest, StoreConfig, TempDirGuard};

    #[test]
    fn cli_diagnose_parses_and_builds_seven_stage_report() {
        let outcome = Cli::parse_outcome_from([
            "norma",
            "diagnose",
            "--space",
            "diag_cli",
            "--query",
            "What port does norma use?",
            "--budget",
            "500",
            "--json",
        ])
        .expect("parse diagnose");
        let ParseOutcome::Parsed(cli) = outcome else {
            panic!("expected parsed CLI");
        };
        let Command::Diagnose(args) = cli.command else {
            panic!("expected Diagnose command");
        };
        assert_eq!(args.scope.space, "diag_cli");
        assert_eq!(args.budget, 500);
        assert!(args.json);

        let dir = TempDirGuard::new("cli_diag").expect("tempdir");
        let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
        store
            .assert_atom(AssertRequest::new(
                "diag_cli",
                ScopeKey::global(),
                AtomKind::State {
                    subject: "svc:norma".into(),
                    slot: "port".into(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal("19420".into()),
                },
                WitnessKind::PrincipalDirective,
            ))
            .expect("assert");

        let rep = build_diagnose_report(&store, &args).expect("build_diagnose_report");
        assert_eq!(rep.waterfall.len(), 7);
        assert_eq!(rep.vector_calls, 0);
        assert_eq!(rep.llm_calls, 0);
        assert!(rep.budget.tokens_used <= 500);
    }
}
