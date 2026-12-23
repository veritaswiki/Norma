#![forbid(unsafe_code)]

//! CLI entrypoint for `norma-eval` (`norma-eval [--all-gates|--ultra-strict|--all-20] [--gate G01] [--db PATH] [--baseline-json PATH] [--seed U64] [--json]`).
//!
//! Exits `0` iff all requested adversarial gates pass, and `1` otherwise.

use std::path::PathBuf;
use std::process::ExitCode;

use norma_core::json::{ToJson, to_json_pretty};
use norma_eval::{
    ALL_20_GATE_IDS, ALL_GATE_IDS, EvalScorecard, FIXED_SEED, PublicBenchConfig, PublicBenchSplit,
    ULTRA_STRICT_GATE_IDS, UltraStrictConfig, export_traces_jsonl, render_public_bench_markdown,
    render_truth_decay_markdown, run_gates_with_config, run_public_bench,
    run_truth_decay_benchmark,
};

fn parse_seed(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).map_err(|e| format!("invalid hex seed '{raw}': {e}"))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|e| format!("invalid u64 seed '{raw}': {e}"))
    }
}

struct EvalCli {
    all_gates: bool,
    ultra_strict: bool,
    all_20: bool,
    gates: Vec<String>,
    db: Option<PathBuf>,
    baseline_json: Vec<PathBuf>,
    seed: Option<u64>,
    json: bool,
    export_traces: Option<PathBuf>,
    truth_decay_bench: bool,
    public_bench: bool,
    public_bench_dir: Option<PathBuf>,
    public_bench_split: PublicBenchSplit,
    ablate_decision2: bool,
}

fn print_usage() {
    println!(
        "norma-eval {}\n\
         Deterministic regression and capability checks\n\n\
         USAGE:\n\
         \tnorma-eval [OPTIONS]\n\n\
         OPTIONS:\n\
         \t--all-gates              Run core adversarial gates (G01-G10)\n\
         \t--ultra-strict           Run G11-G23 and G25 (synthetic fixture unless --db is set)\n\
         \t--all-20                 Legacy flag: run all {} registered gates\n\
         \t--gate <GATE_ID>         Run specific gate(s) by ID\n\
         \t--db <PATH>              Optional Norma DB directory\n\
         \t--baseline-json <PATH>   Override historical constants (not a live comparison)\n\
         \t--seed <U64>             Deterministic PRNG seed (decimal or 0x hex)\n\
         \t--json                   Emit machine-readable JSON scorecard\n\
         \t--export-traces <PATH>   Export redacted per-gate JSONL traces\n\
         \t--truth-decay-bench      Run truth-decay benchmark\n\
         \t--public-bench           Score offline evidence proxies, not end-task accuracy\n\
         \t--public-bench-dir <DIR> Path to norma_public_bench_jsonl\n\
         \t--split <holdout|dev>    Public bench split (default: holdout)\n\
         \t--ablate-decision2       Compare Decision-2 OFF vs ON\n\
         \t-h, --help               Print help\n\
         \t-V, --version            Print version",
        env!("CARGO_PKG_VERSION"),
        ALL_20_GATE_IDS.len()
    );
}

fn take_arg_value(
    flag: &str,
    inline: Option<&str>,
    iter: &mut impl Iterator<Item = String>,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_owned());
    }
    iter.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_cli() -> Result<Option<EvalCli>, String> {
    let mut cli = EvalCli {
        all_gates: false,
        ultra_strict: false,
        all_20: false,
        gates: Vec::new(),
        db: None,
        baseline_json: Vec::new(),
        seed: None,
        json: false,
        export_traces: None,
        truth_decay_bench: false,
        public_bench: false,
        public_bench_dir: None,
        public_bench_split: PublicBenchSplit::Holdout,
        ablate_decision2: false,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (arg.as_str(), None),
        };
        match flag {
            "-h" | "--help" => {
                print_usage();
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("norma-eval {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--all-gates" => cli.all_gates = true,
            "--ultra-strict" => cli.ultra_strict = true,
            "--all-20" => cli.all_20 = true,
            "--json" => cli.json = true,
            "--truth-decay-bench" => cli.truth_decay_bench = true,
            "--public-bench" => cli.public_bench = true,
            "--ablate-decision2" => cli.ablate_decision2 = true,
            "--public-bench-dir" => {
                cli.public_bench_dir = Some(PathBuf::from(take_arg_value(
                    "--public-bench-dir",
                    inline,
                    &mut iter,
                )?));
            }
            "--split" => {
                let raw = take_arg_value("--split", inline, &mut iter)?;
                cli.public_bench_split = PublicBenchSplit::parse(&raw)?;
            }
            "--gate" => {
                cli.gates.push(take_arg_value("--gate", inline, &mut iter)?);
            }
            "--db" => {
                cli.db = Some(PathBuf::from(take_arg_value("--db", inline, &mut iter)?));
            }
            "--baseline-json" => {
                cli.baseline_json.push(PathBuf::from(take_arg_value(
                    "--baseline-json",
                    inline,
                    &mut iter,
                )?));
            }
            "--seed" => {
                let raw = take_arg_value("--seed", inline, &mut iter)?;
                cli.seed = Some(parse_seed(&raw)?);
            }
            "--export-traces" => {
                cli.export_traces = Some(PathBuf::from(take_arg_value(
                    "--export-traces",
                    inline,
                    &mut iter,
                )?));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
    }
    Ok(Some(cli))
}

fn print_human_scorecard(card: &EvalScorecard) {
    println!(
        "norma-eval scorecard: {}/{} passed (correctness={}/{}, timing={}/{}, seed={}, total={} ms, bin={})",
        card.passed_count,
        card.total_count,
        card.correctness.passed_count,
        card.correctness.total_count,
        card.timing.passed_count,
        card.timing.total_count,
        card.seed,
        card.total_duration_ms,
        card.norma_binary
    );
    println!(
        "  env: {} | target={} ({}) | {}/{} | cpus={} | optional_lexicon_pack_loaded={}",
        card.environment.rustc,
        card.environment.target,
        card.environment.profile,
        card.environment.os,
        card.environment.arch,
        card.environment.logical_cpus,
        card.environment.optional_lexicon_pack_loaded
    );
    for g in &card.gates {
        let badge = if g.passed { "PASS" } else { "FAIL" };
        println!(
            "  [{badge}] {} ({:>5} ms) {} — {}",
            g.id, g.duration_ms, g.name, g.detail
        );
    }
}

fn main() -> ExitCode {
    let cli = match parse_cli() {
        Ok(Some(c)) => c,
        Ok(None) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("norma-eval argument error: {err}");
            return ExitCode::from(2);
        }
    };

    if cli.public_bench {
        let cfg = PublicBenchConfig {
            bench_dir: cli.public_bench_dir,
            split: cli.public_bench_split,
            ablate_decision2: cli.ablate_decision2,
            ..PublicBenchConfig::default()
        };
        let report = match run_public_bench(&cfg) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("norma-eval public-bench error: {err}");
                return ExitCode::from(1);
            }
        };
        let rendered = to_json_pretty(&report.to_json());
        if cli.json {
            println!("{rendered}");
        } else {
            let md = render_public_bench_markdown(&report);
            println!("{md}\n```json\n{rendered}\n```");
        }
        return if report.passed {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    if cli.truth_decay_bench {
        let seed = cli.seed.unwrap_or(FIXED_SEED);
        let report = match run_truth_decay_benchmark(seed) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("norma-eval truth-decay-bench error: {err}");
                return ExitCode::from(1);
            }
        };
        let rendered = to_json_pretty(&report.to_json());
        if cli.json {
            println!("{rendered}");
        } else {
            let md = render_truth_decay_markdown(&report);
            println!("{md}\n```json\n{rendered}\n```");
        }
        return if report.all_passed {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    let requested: Vec<String> = if cli.all_20 {
        ALL_20_GATE_IDS.iter().map(|s| (*s).to_string()).collect()
    } else if cli.ultra_strict && cli.all_gates {
        ALL_20_GATE_IDS.iter().map(|s| (*s).to_string()).collect()
    } else if cli.ultra_strict {
        ULTRA_STRICT_GATE_IDS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else if cli.all_gates || cli.gates.is_empty() {
        ALL_GATE_IDS.iter().map(|s| (*s).to_string()).collect()
    } else {
        cli.gates
    };

    let config = UltraStrictConfig {
        db_path: cli.db,
        baseline_json: cli.baseline_json,
        seed: cli.seed.unwrap_or(FIXED_SEED),
    };

    let scorecard = match run_gates_with_config(&requested, &config) {
        Ok(card) => card,
        Err(err) => {
            eprintln!("norma-eval error: {err}");
            return ExitCode::from(1);
        }
    };

    if let Some(ref trace_path) = cli.export_traces
        && let Err(err) = export_traces_jsonl(&scorecard, trace_path)
    {
        eprintln!(
            "failed to export traces to '{}': {err}",
            trace_path.display()
        );
        return ExitCode::from(1);
    }

    if cli.json {
        println!("{}", to_json_pretty(&scorecard.to_json()));
    } else {
        print_human_scorecard(&scorecard);
    }

    if scorecard.all_passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
