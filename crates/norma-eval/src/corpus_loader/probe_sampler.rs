use norma_core::{AtomKind, ScopeKey};
use regex::Regex;

use super::probes_g11_g13::extract_context_cue_from_kind;
use super::probes_g12::{extract_cjk_phrase_slice, extract_mixed_cjk_ascii};
use super::reservoir::{CohortReservoirs, RowPrios};
use super::types::{BilingualProbe, ExactProbe};

pub(super) struct ProbeRegexes {
    ip_port: Regex,
    path: Regex,
    host: Regex,
    config: Regex,
}

impl ProbeRegexes {
    pub(super) fn compile() -> Result<Self, String> {
        let ip_port = Regex::new(
            r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d):\d{2,5}\b",
        )
        .map_err(|e| format!("compile re_ip_port: {e}"))?;
        let path = Regex::new(r"/(?:home|etc|var|usr|opt|srv|tmp)/[A-Za-z0-9._/@-]{6,72}")
            .map_err(|e| format!("compile re_path: {e}"))?;
        let host = Regex::new(
            r"\b(?:ops-[a-z0-9-]+|vps-[a-z0-9-]+|node-[a-z0-9.-]+|brinelab|store-server|sing-box)\b",
        )
        .map_err(|e| format!("compile re_host: {e}"))?;
        let config = Regex::new(
            r"\b(?:norma-(?:core|store|server|cli|eval)|gemini-4-[a-z]+|claude-opus-[0-9-]+|team-doc|infra-lab|0700|0600|unsafe_code|unwrap_used)\b",
        )
        .map_err(|e| format!("compile re_config: {e}"))?;
        Ok(Self {
            ip_port,
            path,
            host,
            config,
        })
    }
}

pub(super) struct RowSampleContext<'a> {
    pub(super) atom_id: &'a str,
    pub(super) space_id: &'a str,
    pub(super) scope: &'a ScopeKey,
    pub(super) kind: &'a AtomKind,
    pub(super) text: &'a str,
}

pub(super) fn sample_row_into_reservoirs(
    res: &mut CohortReservoirs,
    re: &ProbeRegexes,
    p: &RowPrios,
    ctx: &RowSampleContext<'_>,
) {
    if p.want_ip
        && let Some(m) = re.ip_port.find(ctx.text)
    {
        let lit = m.as_str().to_string();
        let cue = extract_context_cue_from_kind(ctx.kind, &lit);
        let query = if cue.is_empty() {
            lit.clone()
        } else {
            format!("{cue} {lit}")
        };
        res.ip.insert(
            p.ip,
            (ctx.space_id.to_owned(), lit.clone()),
            ExactProbe {
                cohort: "ip_port",
                space_id: ctx.space_id.to_owned(),
                scope: ctx.scope.clone(),
                query,
                expected_literal: lit,
                source_atom_id: ctx.atom_id.to_owned(),
                from_real_corpus: true,
            },
        );
    }

    if p.want_path
        && let Some(m) = re.path.find(ctx.text)
    {
        let lit = m
            .as_str()
            .trim_end_matches(['.', ',', ';', ')', '"', '\''])
            .to_string();
        if lit.len() >= 10 {
            res.path.insert(
                p.path,
                (ctx.space_id.to_owned(), lit.clone()),
                ExactProbe {
                    cohort: "filesystem_path",
                    space_id: ctx.space_id.to_owned(),
                    scope: ctx.scope.clone(),
                    query: lit.clone(),
                    expected_literal: lit,
                    source_atom_id: ctx.atom_id.to_owned(),
                    from_real_corpus: true,
                },
            );
        }
    }

    if p.want_host
        && let Some(m) = re.host.find(ctx.text)
    {
        let lit = m.as_str().to_string();
        let cue = extract_context_cue_from_kind(ctx.kind, &lit);
        let query = if cue.is_empty() {
            lit.clone()
        } else {
            format!("{lit} {cue}")
        };
        res.host.insert(
            p.host,
            (ctx.space_id.to_owned(), lit.clone(), cue),
            ExactProbe {
                cohort: "hostname_service",
                space_id: ctx.space_id.to_owned(),
                scope: ctx.scope.clone(),
                query,
                expected_literal: lit,
                source_atom_id: ctx.atom_id.to_owned(),
                from_real_corpus: true,
            },
        );
    }

    if p.want_cfg
        && let Some(m) = re.config.find(ctx.text)
    {
        let lit = m.as_str().to_string();
        let cue = extract_context_cue_from_kind(ctx.kind, &lit);
        let query = if cue.is_empty() {
            lit.clone()
        } else {
            format!("{lit} {cue}")
        };
        res.cfg.insert(
            p.cfg,
            (ctx.space_id.to_owned(), lit.clone(), cue),
            ExactProbe {
                cohort: "config_invariant",
                space_id: ctx.space_id.to_owned(),
                scope: ctx.scope.clone(),
                query,
                expected_literal: lit,
                source_atom_id: ctx.atom_id.to_owned(),
                from_real_corpus: true,
            },
        );
    }

    if p.want_cjk
        && let Some(sub) = extract_cjk_phrase_slice(ctx.text, 3, 5)
    {
        res.cjk.insert(
            p.cjk,
            (ctx.space_id.to_owned(), sub.clone()),
            BilingualProbe {
                cohort: "pure_cjk",
                space_id: ctx.space_id.to_owned(),
                scope: ctx.scope.clone(),
                query: sub.clone(),
                expected_substrings: vec![sub],
                expected_atom_id: None,
                expect_channel: None,
                from_real_corpus: true,
            },
        );
    }

    if p.want_mixed
        && let Some((mixed_q, exp_ascii, exp_cjk)) = extract_mixed_cjk_ascii(ctx.text)
    {
        res.mixed.insert(
            p.mixed,
            (ctx.space_id.to_owned(), mixed_q.clone()),
            BilingualProbe {
                cohort: "mixed_cjk_ascii",
                space_id: ctx.space_id.to_owned(),
                scope: ctx.scope.clone(),
                query: mixed_q,
                expected_substrings: vec![exp_ascii, exp_cjk],
                expected_atom_id: None,
                expect_channel: None,
                from_real_corpus: true,
            },
        );
    }
}
