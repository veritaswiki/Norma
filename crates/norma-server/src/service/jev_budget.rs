use super::{
    JEV_FORCE_ABSTAIN_POLAR_MAX_MILLI, JEV_FORCE_ANSWER_SAFE_MILLI,
    JEV_HIGH_CONF_EVICT_SCORE_MILLI, JEV_MAX_INJECTED_CLAUSES, JEV_PROMOTE_MIN_SCORE_MILLI,
    JEV_PROMPT_SNIPPET_MAX_TOKENS, format_windowed_clause, is_strict_polar_existence_query,
    split_session_clause_parts,
};
use crate::drilldown_s2_text::extract_query_content_terms;
use crate::jev_rerank::{AbstentionVerdict, JevRerankResult};
use norma_core::{MAX_COMPILE_BYTES, Redactor, estimate_tokens, extract_compact_evidence_snippet};
use norma_store::CompileResponse;
use std::collections::{BTreeMap, BTreeSet};
const NOTE_ANS: &str =
    "[!GROUNDING_NOTE verified_answerable=true answer_or_infer_directly_from_memory_facts]";
const NOTE_ABS: &str = "[!GROUNDING_NOTE verified_unanswerable=true no_matching_fact_in_memory]";

type TrackedLine = (String, Option<String>);
type PendingJev = (Option<(String, u64)>, u16, String, String);

fn any_cue(text: &str, cues: &str) -> bool {
    cues.split('|').any(|c| text.contains(c))
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn redact_owned(s: &str) -> String {
    Redactor::global().redact_cow(s).into_owned()
}

fn id_matches(atom_id: &str, tag: &str) -> bool {
    atom_id == tag || (tag.len() >= 6 && atom_id.starts_with(tag))
}

fn is_protected_dir(line: &str) -> bool {
    const PFX: &str = "[!|[QUERY_|[TEMPORAL_|[ACTIVE_FACT]|[DECISION2_|[ENUM_DEDUP_HINT]|[CLASS_HINT]|[CLASSIFICATION_|[SYNOPSIS |[KEY_ENTITIES]|[USER_PROFILE_STATE]|[VERIFIED_USER_BACKGROUND|[jev:";
    let t = line.trim_start();
    if PFX.split('|').any(|p| t.starts_with(p)) || t.contains("[auto-tile]") {
        return true;
    }
    let hdr = t.strip_prefix('[').and_then(|r| r.split_once(']'));
    hdr.is_some_and(|(h, _)| any_cue(h, "!FORBID|!REQUIRE"))
}

fn rebuild_delta(
    b: &[TrackedLine],
    i: &[String],
    x: Option<&str>,
    t: &[String],
    w: bool,
) -> String {
    let mut lines: Vec<&str> = b.iter().map(|(s, _)| s.as_str()).collect();
    lines.extend(i.iter().map(String::as_str));
    lines.extend(x);
    lines.extend(t.iter().map(String::as_str));
    let body = lines.join("\n");
    if body.is_empty() || !w {
        return body;
    }
    format!("[SCOPED_DELTA]\n{body}\n[/SCOPED_DELTA]")
}

fn track_base_lines(lines: Vec<String>, exposed: &[(String, u64)]) -> Vec<TrackedLine> {
    let (mut out, mut matched) = (Vec::with_capacity(lines.len()), false);
    for l in lines {
        let head = l.trim_start().strip_prefix('[');
        let eid = head
            .and_then(|r| r.split_once(' '))
            .map(|(t, _)| t)
            .filter(|t| !t.is_empty() && !t.starts_with('!') && !t.starts_with("jev:"))
            .and_then(|t| exposed.iter().find(|(a, _)| id_matches(a, t)))
            .map(|(a, _)| a.clone());
        matched |= eid.is_some();
        out.push((l, eid));
    }
    if !matched && out.iter().filter(|(l, _)| !is_protected_dir(l)).count() == exposed.len() {
        let non_dir = out.iter_mut().filter(|(l, _)| !is_protected_dir(l));
        for ((_, eid), (a, _)) in non_dir.zip(exposed) {
            *eid = Some(a.clone());
        }
    }
    out
}

fn pick_evict_idx(
    lines: &[TrackedLine],
    q_terms: &[String],
    prot: &BTreeSet<&str>,
) -> Option<usize> {
    let ok = |(l, e): &TrackedLine| {
        !is_protected_dir(l) && !e.as_deref().is_some_and(|id| prot.contains(id))
    };
    if q_terms.is_empty() {
        return lines.iter().rposition(ok);
    }
    let low: Vec<String> = lines.iter().map(|(l, _)| l.to_ascii_lowercase()).collect();
    let cnt: Vec<usize> = q_terms
        .iter()
        .map(|t| low.iter().filter(|l| l.contains(t.as_str())).count())
        .collect();
    let mut best: Option<(u8, usize, usize)> = None;
    for (i, (e, l)) in lines.iter().zip(&low).enumerate() {
        if !ok(e) {
            continue;
        }
        let (mut ov, mut uq) = (0usize, 0usize);
        for (t, &c) in q_terms.iter().zip(&cnt) {
            if l.contains(t.as_str()) {
                ov += 1;
                uq += usize::from(c <= 1);
            }
        }
        if ov == 0 || uq == 0 {
            let k = (u8::from(ov > 0), ov, usize::MAX - i);
            if best.is_none_or(|b| k < b) {
                best = Some(k);
            }
        }
    }
    best.map(|(_, _, r)| usize::MAX - r)
}

fn prune_handles(orig: &str, prom: &[&str]) -> String {
    if orig.is_empty() || prom.is_empty() {
        return orig.to_owned();
    }
    let (mut kept, mut dropped) = (Vec::new(), false);
    for l in orig.lines().map(str::trim_end) {
        if matches!(l.trim(), "" | "[LAZY_HANDLES]" | "[/LAZY_HANDLES]") {
            continue;
        }
        let rest = l.trim_start().strip_prefix("@atom:");
        let tag = rest.and_then(|r| r.split_whitespace().next());
        if tag.is_some_and(|t| prom.iter().any(|aid| id_matches(aid, t))) {
            dropped = true;
        } else {
            kept.push(l);
        }
    }
    if !dropped {
        return orig.to_owned();
    }
    if kept.is_empty() {
        return String::new();
    }
    format!("[LAZY_HANDLES]\n{}\n[/LAZY_HANDLES]", kept.join("\n"))
}

fn splice_sub(src: &str, start: usize, end: usize, repl: &str) -> String {
    let (b, a) = (src.get(..start).unwrap_or(""), src.get(end..).unwrap_or(""));
    if !repl.is_empty() {
        return format!("{b}{repl}{a}");
    }
    if let Some(a2) = a.strip_prefix('\n') {
        return format!("{b}{a2}");
    }
    format!("{}{a}", b.strip_suffix('\n').unwrap_or(b))
}

fn sync_norm_header_tokens(full: &mut String) -> u32 {
    let end = full.find('\n').unwrap_or(full.len());
    let h = full.get(..end).unwrap_or("");
    let Some((hp, r)) = h
        .starts_with("=== NORM/1 ")
        .then(|| h.split_once(" tok="))
        .flatten()
    else {
        return estimate_tokens(full);
    };
    let Some((num, hs)) = r.split_once('/') else {
        return estimate_tokens(full);
    };
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) || !hs.ends_with(" ===") {
        return estimate_tokens(full);
    }
    let (hp, hs) = (hp.to_owned(), hs.to_owned());
    let tail = full.get(end..).unwrap_or("").to_owned();
    let mut used = estimate_tokens(full);
    for i in 0..5 {
        let cand = format!("{hp} tok={used}/{hs}{tail}");
        let m = estimate_tokens(&cand);
        if m == used || i == 4 {
            *full = cand;
            return m;
        }
        used = m;
    }
    used
}

fn build_cand_full(resp: &CompileResponse, cand_h: &str, cand_d: &str) -> (String, u32) {
    let (op, oh, od) = (&resp.prefix_block, &resp.handles_block, &resp.delta_block);
    let mut work = resp.full_text.clone();
    let p_end = (!op.is_empty())
        .then(|| work.find(op.as_str()))
        .flatten()
        .map_or(0, |p| p + op.len());
    let mut ds = p_end;
    if !oh.is_empty()
        && let Some(rel) = work.get(p_end..).and_then(|s| s.find(oh.as_str()))
    {
        let hs = p_end + rel;
        if cand_h != oh {
            work = splice_sub(&work, hs, hs + oh.len(), cand_h);
        }
        ds = (hs + cand_h.len()).min(work.len());
    }
    let nd = if od.is_empty() {
        "[SCOPED_DELTA]\n[/SCOPED_DELTA]"
    } else {
        od
    };
    if let Some(rel) = work.get(ds..).and_then(|s| s.rfind(nd)) {
        work = splice_sub(&work, ds + rel, ds + rel + nd.len(), cand_d);
    } else {
        if !work.is_empty() && !work.ends_with('\n') {
            work.push('\n');
        }
        work.push_str(cand_d);
    }
    let tok = sync_norm_header_tokens(&mut work);
    (work, tok)
}

fn strip_incomplete_redacted_tail(s: &str) -> &str {
    let t = s.trim_end();
    if let Some(pos) = t.rfind('[')
        && let Some(tail) = t.get(pos..)
        && !tail.contains(']')
        && (tail.starts_with("[REDACTED") || "[REDACTED:".starts_with(tail))
    {
        return t.get(..pos).unwrap_or("").trim_end();
    }
    t
}

fn compact_jev_line(raw: &str, score: u16, q: &str, max_tok: u32, max_b: usize) -> Option<String> {
    let (hdr, rb) = split_session_clause_parts(raw);
    let clean = collapse_ws(&rb);
    let min_c = clean.chars().count().min(8);
    if min_c == 0 {
        return None;
    }
    let bp = format!("[jev:{score}] ");
    let wh = if hdr.is_empty() {
        bp.clone()
    } else {
        format!("{bp}{hdr} ")
    };
    let use_hdr = max_tok > estimate_tokens(&wh) + 6 && max_b > wh.len() + min_c;
    let pfx = if use_hdr { wh } else { bp };
    let pt = estimate_tokens(&pfx);
    if max_tok <= pt + 2 || max_b <= pfx.len() + min_c {
        return None;
    }
    let ext = extract_compact_evidence_snippet(&clean, q, max_tok.saturating_sub(pt + 1));
    let body = if ext.trim().is_empty() {
        clean
    } else {
        collapse_ws(&ext)
    };
    let mut bnd: Vec<usize> = body.char_indices().map(|(i, _)| i).collect();
    bnd.push(body.len());
    let ok = bnd.partition_point(|&e| {
        let sub = strip_incomplete_redacted_tail(body.get(..e).unwrap_or(""));
        let p = format!("{pfx}{sub}");
        p.len() <= max_b && estimate_tokens(&p) <= max_tok
    });
    let end = bnd.get(ok.saturating_sub(1)).copied().unwrap_or(0);
    let sub = strip_incomplete_redacted_tail(body.get(..end).unwrap_or(""));
    if ok == 0 || sub.chars().count() < min_c {
        return None;
    }
    let out = redact_owned(&format!("{pfx}{sub}"));
    (out.len() <= max_b && estimate_tokens(&out) <= max_tok).then_some(out)
}

fn collect_additions<'a>(
    query: &str,
    resp: &CompileResponse,
    verdict: &'a JevRerankResult,
    clauses: &BTreeMap<String, (u64, String)>,
) -> (Vec<PendingJev>, BTreeSet<&'a str>) {
    let mut adds = Vec::new();
    let (mut prot, mut s_id, mut s_txt) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let top = verdict
        .ranked
        .first()
        .map_or(0, |r| r.jev_score_milli.unwrap_or(0));
    for it in &verdict.ranked {
        let score = it.jev_score_milli.unwrap_or(0);
        if score < JEV_PROMOTE_MIN_SCORE_MILLI {
            continue;
        }
        let in_d = resp.delta_exposed.iter().any(|(a, _)| a == &it.id);
        if in_d {
            prot.insert(it.id.as_str());
        }
        let in_p = resp.pinned_prefix.iter().any(|(a, _)| a == &it.id);
        if in_d || in_p || adds.len() >= JEV_MAX_INJECTED_CLAUSES || !s_id.insert(it.id.as_str()) {
            continue;
        }
        let Some((rev, cl)) = clauses.get(&it.id) else {
            continue;
        };
        let raw = redact_owned(cl);
        let fmt = format_windowed_clause(&raw, query, JEV_PROMPT_SNIPPET_MAX_TOKENS);
        let no_blk = resp.delta_block.is_empty() && resp.prefix_block.is_empty();
        let dup = resp.delta_block.contains(&fmt)
            || resp.prefix_block.contains(&fmt)
            || (no_blk && resp.full_text.contains(&fmt));
        if fmt.is_empty() || dup || !s_txt.insert(fmt.clone()) {
            continue;
        }
        let line = redact_owned(&format!("[jev:{score}] {fmt}"));
        if !resp.delta_block.contains(&line) {
            adds.push((Some((it.id.clone(), *rev)), score, raw, line));
        }
    }
    if !resp.delta_block.contains("[!GROUNDING_NOTE")
        && let Some(p) = verdict.answerable_probability_milli
    {
        let polar = is_strict_polar_existence_query(query);
        let ans = verdict.abstention_verdict == AbstentionVerdict::ForceAnswer
            && p >= JEV_FORCE_ANSWER_SAFE_MILLI
            && (top >= JEV_PROMOTE_MIN_SCORE_MILLI || !resp.delta_exposed.is_empty());
        let abs = verdict.abstention_verdict == AbstentionVerdict::ForceAbstain
            && p <= JEV_FORCE_ABSTAIN_POLAR_MAX_MILLI
            && top < 560
            && resp.delta_exposed.len() <= 3
            && polar;
        if ans {
            adds.push((None, p, NOTE_ANS.to_owned(), NOTE_ANS.to_owned()));
        } else if abs {
            adds.push((None, 1_000, NOTE_ABS.to_owned(), NOTE_ABS.to_owned()));
        }
    }
    (adds, prot)
}

pub(super) fn apply_jev_verdict_to_response(
    query: &str,
    budget_tokens: u32,
    resp: &mut CompileResponse,
    verdict: &JevRerankResult,
    clauses_by_id: &BTreeMap<String, (u64, String)>,
) {
    if budget_tokens == 0 {
        return;
    }
    let (adds, prot) = collect_additions(query, resp, verdict, clauses_by_id);
    if adds.is_empty() {
        return;
    }
    let od = &resp.delta_block;
    let wrap = od.is_empty() || (od.contains("[SCOPED_DELTA]") && od.contains("[/SCOPED_DELTA]"));
    let mut all = Vec::new();
    for l in od.lines().map(str::trim_end) {
        if !matches!(l.trim(), "" | "[SCOPED_DELTA]" | "[/SCOPED_DELTA]") {
            all.push(l.to_owned());
        }
    }
    let is_body = |l: &String| !l.trim_start().starts_with("[!");
    let sp = all.iter().rposition(is_body).map_or(0, |i| i + 1);
    let tail = all.split_off(sp);
    let mut base = track_base_lines(all, &resp.delta_exposed);
    let q_terms = extract_query_content_terms(query);
    let (mut ev_cnt, mut ev_ids, mut comm) = (0usize, BTreeSet::new(), None);
    let (mut ins_l, mut ins_p): (Vec<String>, Vec<(String, u64)>) = (Vec::new(), Vec::new());

    for (exposed, score, raw, mut cur) in adds {
        let can_ev = exposed.is_some() && score >= JEV_HIGH_CONF_EVICT_SCORE_MILLI;
        let (mut tb, mut tev, mut teids, mut tries) = (base.clone(), ev_cnt, Vec::new(), 0u8);
        let mut tprom: Vec<&str> = ins_p.iter().map(|(i, _)| i.as_str()).collect();
        tprom.extend(exposed.as_ref().map(|(a, _)| a.as_str()));
        let th = prune_handles(&resp.handles_block, &tprom);

        loop {
            let cd = rebuild_delta(&tb, &ins_l, Some(cur.as_str()), &tail, wrap);
            let (cf, ct) = build_cand_full(resp, &th, &cd);
            if cf.len() <= MAX_COMPILE_BYTES && ct <= budget_tokens {
                (base, ev_cnt) = (tb, tev);
                ev_ids.extend(teids);
                ins_l.push(cur);
                ins_p.extend(exposed);
                comm = Some((th, cd, cf, ct));
                break;
            }
            if can_ev
                && tev < 2
                && let Some(i) = pick_evict_idx(&tb, &q_terms, &prot)
            {
                teids.extend(tb.remove(i).1);
                tev += 1;
                continue;
            }
            if tries < 2 && exposed.is_some() {
                let wo = rebuild_delta(&tb, &ins_l, None, &tail, wrap);
                let (wf, wt) = build_cand_full(resp, &th, &wo);
                let tt = if tries == 0 {
                    budget_tokens.saturating_sub(wt)
                } else {
                    estimate_tokens(&cur).saturating_sub(ct.saturating_sub(budget_tokens) + 2)
                };
                tries += 1;
                let mb = MAX_COMPILE_BYTES.saturating_sub(wf.len() + 1);
                if let Some(s) = compact_jev_line(&raw, score, query, tt, mb)
                    && s != cur
                {
                    cur = s;
                    continue;
                }
            }
            break;
        }
    }

    let Some((h, d, f, t)) = comm else {
        return;
    };
    resp.handles_block = h;
    resp.delta_block = d;
    resp.full_text = f;
    resp.tokens_used = t;
    resp.delta_exposed.retain(|(id, _)| {
        !ev_ids.contains(id)
            || base.iter().any(|(_, e)| e.as_deref() == Some(id.as_str()))
            || ins_p.iter().any(|(p, _)| p == id)
    });
    resp.overflow_handles
        .retain(|id| !ins_p.iter().any(|(p, _)| p == id));
    for pair in ins_p {
        let has = |v: &[(String, u64)]| v.iter().any(|(id, _)| id == &pair.0);
        if !has(&resp.delta_exposed) && !has(&resp.pinned_prefix) {
            resp.delta_exposed.push(pair);
        }
    }
}

#[cfg(test)]
#[path = "jev_budget_test.rs"]
mod jev_budget_test;
