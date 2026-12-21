use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::LazyLock;

use crate::fxhash::{FxHashMap, FxHashSet};

use crate::budget::{MAX_COMPILE_BYTES, TokenCounter, estimate_tokens};
use crate::canonical::WIRE_PREFIX_HEADER_PREFIX;
use crate::epistemic::utility_milli;
use crate::types::{
    Atom, AtomKind, EpistemicTier, LifecycleState, ScopeKey, visit_value_blob_refs,
};

use super::types::{CompileCoreParams, MAX_PREFIX_RATIO_MILLI, PreparedAtom};

struct StaticCounters {
    tags: [TokenCounter; 8],
    env: [TokenCounter; 3],
    hdr: [TokenCounter; 6],
    digits: [TokenCounter; 21],
}

static CORE_COUNTERS: LazyLock<StaticCounters> = LazyLock::new(|| StaticCounters {
    tags: [
        "[FROZEN_PREFIX]",
        "\n[/FROZEN_PREFIX]",
        "[LAZY_HANDLES]",
        "\n[/LAZY_HANDLES]",
        "[SCOPED_DELTA]",
        "\n[/SCOPED_DELTA]",
        "[SCOPED_DELTA]\n[/SCOPED_DELTA]",
        "\n",
    ]
    .map(TokenCounter::of),
    env: [
        "=== NORM/1 prefix_hash=b3:0000000000000000 epoch=4294967295 cut_seq=",
        " tok=",
        " ===\n[SCOPED_DELTA]\n[/SCOPED_DELTA]",
    ]
    .map(TokenCounter::of),
    hdr: [
        WIRE_PREFIX_HEADER_PREFIX,
        " epoch=",
        " cut_seq=",
        " tok=",
        "/",
        " ===",
    ]
    .map(TokenCounter::of),
    digits: std::array::from_fn(|d| {
        TokenCounter::of("00000000000000000000".get(..d).unwrap_or_default())
    }),
});

#[inline]
#[must_use]
pub fn wire_tag_counters() -> &'static [TokenCounter; 8] {
    &CORE_COUNTERS.tags
}

#[inline]
fn u64_c(n: u64) -> TokenCounter {
    let c = &CORE_COUNTERS.digits;
    c.get(n.checked_ilog10().map_or(1, |l| l as usize + 1))
        .copied()
        .unwrap_or(c[20])
}

#[inline]
pub fn base_envelope_tokens(head_seq: u64, budget: u32) -> u32 {
    let sc = &*CORE_COUNTERS;
    let bc = u64_c(u64::from(budget));
    let mut c = sc.env[0];
    for x in [u64_c(head_seq), sc.env[1], bc] {
        c.extend(&x);
    }
    c.push_byte(b'/');
    c.extend(&bc);
    c.extend(&sc.env[2]);
    c.tokens()
}

#[inline]
pub fn prefix_budget_tokens(head_seq: u64, budget: u32, ratio_milli: u32) -> u32 {
    let max_pre = budget.saturating_sub(base_envelope_tokens(head_seq, budget));
    u32::try_from((u64::from(budget) * u64::from(ratio_milli.min(MAX_PREFIX_RATIO_MILLI))) / 1_000)
        .unwrap_or(max_pre)
        .min(max_pre)
}

#[inline]
pub fn count_tagged_block(
    open: TokenCounter,
    close: TokenCounter,
    items: impl Iterator<Item = TokenCounter>,
) -> TokenCounter {
    let mut c = open;
    for ic in items {
        c.push_byte(b'\n');
        c.extend(&ic);
    }
    c.extend(&close);
    c
}

#[inline]
pub fn fixed_envelope_tokens(
    head_seq: u64,
    budget: u32,
    wire_prefix_c: TokenCounter,
    pref_blob_tok: u32,
    has_handles: bool,
) -> u32 {
    base_envelope_tokens(head_seq, budget)
        .saturating_add(wire_prefix_c.tokens())
        .saturating_add(pref_blob_tok)
        .saturating_add(u32::from(has_handles) * 12)
}

#[inline]
pub fn measure_wire_envelope(
    prefix_hash: &str,
    epoch_num: u32,
    head_seq: u64,
    budget: u32,
    wire_prefix_c: TokenCounter,
    handles: impl Iterator<Item = TokenCounter>,
    deltas: impl Iterator<Item = TokenCounter>,
) -> (u32, usize) {
    let sc = &CORE_COUNTERS.tags;
    let (mut h_it, mut d_it) = (handles.peekable(), deltas.peekable());
    let hc = if h_it.peek().is_some() {
        count_tagged_block(sc[2], sc[3], h_it)
    } else {
        TokenCounter::new()
    };
    let dc = if d_it.peek().is_some() {
        count_tagged_block(sc[4], sc[5], d_it)
    } else {
        sc[6]
    };
    let mut body = sc[7];
    for c in [wire_prefix_c, hc] {
        if !c.is_empty() {
            body.extend(&c);
            body.push_byte(b'\n');
        }
    }
    body.extend(&dc);
    converge_wire_header(prefix_hash, epoch_num, head_seq, budget, body)
}

#[inline]
#[must_use]
pub fn shared_wire_prefix_bytes(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

#[inline]
pub fn converge_wire_header(
    prefix_hash: &str,
    epoch_num: u32,
    head_seq: u64,
    budget: u32,
    body: TokenCounter,
) -> (u32, usize) {
    let sc = &*CORE_COUNTERS;
    let (mut hp, mut hs) = (sc.hdr[0], sc.hdr[4]);
    hp.push_str(prefix_hash.get(..19).unwrap_or(prefix_hash));
    for c in [
        sc.hdr[1],
        u64_c(u64::from(epoch_num)),
        sc.hdr[2],
        u64_c(head_seq),
        sc.hdr[3],
    ] {
        hp.extend(&c);
    }
    hs.extend(&u64_c(u64::from(budget)));
    hs.extend(&sc.hdr[5]);
    let measure = |tok: u32| {
        let mut t = hp;
        for c in [u64_c(u64::from(tok)), hs, body] {
            t.extend(&c);
        }
        (t.tokens(), t.byte_len())
    };
    let (mut used, _) = measure(budget);
    for _ in 0..3 {
        let (m, b) = measure(used);
        if m == used {
            return (m, b);
        }
        used = m;
    }
    measure(used)
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub fn emit_wire_blocks<'a>(
    prefix_hash: &str,
    epoch_num: u32,
    head_seq: u64,
    tokens_used: u32,
    budget_tokens: u32,
    total_bytes: usize,
    wire_prefix: &str,
    handle_lines: impl Iterator<Item = &'a str> + Clone,
    delta_lines: impl Iterator<Item = &'a str> + Clone,
) -> (String, String, String) {
    let handles_block = format_block_from_iter("[LAZY_HANDLES]", handle_lines, "[/LAZY_HANDLES]");
    let delta_block = if delta_lines.clone().next().is_none() {
        "[SCOPED_DELTA]\n[/SCOPED_DELTA]".into()
    } else {
        format_block_from_iter("[SCOPED_DELTA]", delta_lines, "[/SCOPED_DELTA]")
    };
    let h = prefix_hash.get(..19).unwrap_or(prefix_hash);
    let mut full = String::with_capacity(total_bytes);
    let _ = write!(
        &mut full,
        "{WIRE_PREFIX_HEADER_PREFIX}{h} epoch={epoch_num} cut_seq={head_seq} tok={tokens_used}/{budget_tokens} ==="
    );
    for blk in [wire_prefix, handles_block.as_str(), delta_block.as_str()] {
        if !blk.is_empty() {
            full.push('\n');
            full.push_str(blk);
        }
    }
    debug_assert_eq!(estimate_tokens(&full), tokens_used);
    (handles_block, delta_block, full)
}

pub struct PrefixItem<'a, 'b, T> {
    pub item: T,
    pub atom: &'a Atom,
    pub clause: &'b str,
    pub clause_counter: TokenCounter,
    pub utility_milli: u64,
}

pub struct PackedPrefix<T> {
    pub chosen: Vec<T>,
    pub unpinned: Vec<T>,
    pub prefix_block: String,
    pub prefix_counter: TokenCounter,
    pub prefix_hash: String,
}

#[inline]
fn is_structured_profile_preference(atom: &Atom) -> bool {
    let AtomKind::State { subject, slot, .. } = &atom.kind else {
        return false;
    };
    let Some(first_b) = subject.as_bytes().first().copied() else {
        return false;
    };
    if !matches!(first_b, b'u' | b'U' | b'p' | b'P' | b'n' | b'N') {
        return false;
    }
    let Some(slot_b) = slot.as_bytes().first().copied() else {
        return false;
    };
    if !matches!(slot_b, b'p' | b'P') {
        return false;
    }
    const PREFS: [&str; 5] = [
        "user:",
        "profile:",
        "persona:",
        "pref:",
        "nowledge:preference:",
    ];
    PREFS.iter().any(|p| {
        subject
            .get(..p.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(p))
    }) && (slot
        .get(..11)
        .is_some_and(|h| h.eq_ignore_ascii_case("preference_"))
        || slot.eq_ignore_ascii_case("preference"))
}

#[inline]
#[must_use]
pub fn is_prefix_eligible_atom(atom: &Atom) -> bool {
    atom.status == LifecycleState::Active
        && atom.scope.session.is_none()
        && ((atom.is_hard_pin() && atom.tier >= EpistemicTier::E2Verified)
            || atom.tier == EpistemicTier::E3Axiom
            || (atom.tier >= EpistemicTier::E2Verified && is_structured_profile_preference(atom))
            || (atom.tier == EpistemicTier::E2Verified
                && atom.credit.citations >= 3
                && atom.scope.specificity() <= 2))
}

#[inline]
pub(super) fn is_stratum0_eligible(atom: &Atom, target_scope: &ScopeKey) -> bool {
    is_prefix_eligible_atom(atom) && atom.scope.subsumes(target_scope)
}

pub(super) fn collect_atom_blob_refs<'a>(atom: &'a Atom) -> Vec<&'a str> {
    let mut refs = Vec::new();
    let mut push = |id: &'a str| {
        let t = id.trim();
        if !t.is_empty() && !refs.contains(&t) {
            refs.push(t);
        }
    };
    atom.deref_blobs.iter().for_each(|b| push(b.as_str()));
    if let AtomKind::State { value, .. } = &atom.kind {
        visit_value_blob_refs(value, &mut push);
    }
    refs
}

pub const KV_PREFIX_BLOCK_TOKENS: u32 = 16;
pub const NORMA_WIRE_SCHEMA_LINE: &str = "schema=NORM/1 layout=prefix_then_delta";

#[inline]
pub fn format_block_from_iter<'a>(
    open_tag: &str,
    lines: impl Iterator<Item = &'a str> + Clone,
    close_tag: &str,
) -> String {
    if lines.clone().next().is_none() {
        return String::new();
    }
    let cap =
        open_tag.len() + close_tag.len() + 1 + lines.clone().map(|l| 1 + l.len()).sum::<usize>();
    let mut out = String::with_capacity(cap);
    out.push_str(open_tag);
    for l in lines {
        out.push('\n');
        out.push_str(l);
    }
    out.push('\n');
    out.push_str(close_tag);
    out
}

#[must_use]
pub fn format_aligned_frozen_prefix<'a>(
    space_id: &str,
    epoch_base_seq: u64,
    clauses: impl Iterator<Item = &'a str> + Clone,
    max_tokens: u32,
) -> Option<(String, TokenCounter, String)> {
    let anchor = format!("space_anchor={space_id} base_seq={epoch_base_seq}");
    let mut body = String::with_capacity(128);
    body.push_str("[FROZEN_PREFIX]\n");
    body.push_str(NORMA_WIRE_SCHEMA_LINE);
    body.push('\n');
    body.push_str(&anchor);
    for line in clauses {
        if !line.is_empty() {
            body.push('\n');
            body.push_str(line);
        }
    }
    let close = "\n[/FROZEN_PREFIX]";
    let mut blk = String::with_capacity(body.len() + close.len() + 256);
    blk.push_str(&body);
    blk.push_str(close);
    let mut ctr = TokenCounter::of(&blk);
    if ctr.tokens() > max_tokens || ctr.byte_len() > MAX_COMPILE_BYTES / 2 {
        return None;
    }
    let aligned_target = if ctr.tokens() <= KV_PREFIX_BLOCK_TOKENS {
        KV_PREFIX_BLOCK_TOKENS
    } else {
        ctr.tokens()
    };
    if aligned_target > ctr.tokens() && aligned_target <= max_tokens {
        let mut pad_line = String::from("\nkv_align=");
        for _ in 0..256 {
            let mut trial = String::with_capacity(body.len() + pad_line.len() + close.len() + 4);
            trial.push_str(&body);
            trial.push_str(&pad_line);
            trial.push_str(close);
            let t_ctr = TokenCounter::of(&trial);
            if t_ctr.tokens() > max_tokens || t_ctr.byte_len() > MAX_COMPILE_BYTES / 2 {
                break;
            }
            blk = trial;
            ctr = t_ctr;
            if ctr.tokens() >= aligned_target {
                break;
            }
            pad_line.push_str("0000");
        }
    }
    let hash = format!("b3:{}", blake3::hash(blk.as_bytes()).to_hex());
    Some((blk, ctr, hash))
}

#[must_use]
pub fn format_kv_phase_locked_output(
    system_schema: &str,
    prefix_block: &str,
    handles_block: &str,
    delta_block: &str,
    dynamic_query: &str,
) -> String {
    let mut out = String::new();
    for part in [
        system_schema,
        prefix_block,
        handles_block,
        delta_block,
        dynamic_query,
    ] {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(trimmed);
    }
    out
}

pub fn pack_prefix_pool<'a, 'b, T>(
    mut pool: Vec<PrefixItem<'a, 'b, T>>,
    prefix_budget: u32,
    blob_tok: impl Fn(&str) -> Option<u32>,
    for_each_blob: impl Fn(&T, &'a Atom, &mut dyn FnMut(&'a str)),
) -> PackedPrefix<T> {
    let cmp_head = |a: &Atom, b: &Atom| {
        b.is_hard_pin()
            .cmp(&a.is_hard_pin())
            .then_with(|| b.tier.cmp(&a.tier))
    };
    pool.sort_by(|a, b| {
        let (at, bt) = (
            a.clause_counter.tokens().max(1),
            b.clause_counter.tokens().max(1),
        );
        cmp_head(a.atom, b.atom)
            .then_with(|| {
                (u128::from(b.utility_milli) * u128::from(at))
                    .cmp(&(u128::from(a.utility_milli) * u128::from(bt)))
            })
            .then_with(|| a.atom.atom_id.cmp(&b.atom.atom_id))
    });
    let close_c = TokenCounter::of("\n[/FROZEN_PREFIX]");
    let (mut running, mut accepted) = (TokenCounter::of("[FROZEN_PREFIX]"), TokenCounter::new());
    let (mut chosen, mut unpinned) = (Vec::new(), Vec::new());
    let (mut blobs, mut b_tok) = (FxHashSet::default(), 0_u32);
    for it in pool {
        let mut trial = running;
        trial.push_byte(b'\n');
        trial.extend(&it.clause_counter);
        let mut with_close = trial;
        with_close.extend(&close_c);
        let (mut add_b, mut add_t) = (Vec::new(), 0_u32);
        for_each_blob(&it.item, it.atom, &mut |b| {
            if let Some(bt) = blob_tok(b)
                && !blobs.contains(b)
                && !add_b.contains(&b)
            {
                add_b.push(b);
                add_t = add_t.saturating_add(bt);
            }
        });
        if with_close
            .tokens()
            .saturating_add(b_tok)
            .saturating_add(add_t)
            <= prefix_budget
            && with_close.byte_len() <= MAX_COMPILE_BYTES / 2
        {
            (running, accepted) = (trial, with_close);
            b_tok = b_tok.saturating_add(add_t);
            blobs.extend(add_b);
            chosen.push(it);
        } else {
            unpinned.push(it.item);
        }
    }
    chosen.sort_by(|a, b| {
        cmp_head(a.atom, b.atom)
            .then_with(|| a.atom.scope.specificity().cmp(&b.atom.scope.specificity()))
            .then_with(|| a.atom.atom_id.cmp(&b.atom.atom_id))
    });
    let blk = format_block_from_iter(
        "[FROZEN_PREFIX]",
        chosen.iter().map(|c| c.clause),
        "[/FROZEN_PREFIX]",
    );
    let hash = format!("b3:{}", blake3::hash(blk.as_bytes()).to_hex());
    PackedPrefix {
        chosen: chosen.into_iter().map(|c| c.item).collect(),
        unpinned,
        prefix_block: blk,
        prefix_counter: accepted,
        prefix_hash: hash,
    }
}

pub(super) struct ResolvedPrefix<'a> {
    pub(super) epoch_num: u32,
    pub(super) epoch_base_seq: u64,
    pub(super) prefix_hash: String,
    pub(super) wire_prefix_block: String,
    pub(super) wire_prefix_counter: TokenCounter,
    pub(super) pinned_prefix: Vec<(String, u64)>,
    pub(super) pinned_id_set: FxHashSet<&'a str>,
    pub(super) prefix_blob_ids: BTreeSet<&'a str>,
    pub(super) pinned_atoms_for_shadow: Vec<&'a Atom>,
}

pub(super) fn resolve_prefix<'a>(
    params: &CompileCoreParams<'a>,
    prefix_budget_tokens: u32,
    open_c: TokenCounter,
    close_c: TokenCounter,
    blob_map: &FxHashMap<&'a str, (Cow<'a, str>, TokenCounter)>,
    eligible_by_id: &FxHashMap<&'a str, PreparedAtom<'a>>,
) -> ResolvedPrefix<'a> {
    if let Some(pp) = params.precompiled_prefix {
        let (ep_num, ep_base) = params
            .prev_frame
            .map_or((1, params.head_seq), |pf| (pf.epoch_num, pf.epoch_base_seq));
        let prefix_blob_ids = pp
            .blob_ids
            .iter()
            .map(AsRef::as_ref)
            .filter(|b| blob_map.contains_key(b))
            .collect();
        let mut pinned_id_set =
            FxHashSet::with_capacity_and_hasher(pp.pinned_prefix.len(), Default::default());
        for (id, _) in pp.pinned_prefix {
            pinned_id_set.insert(id.as_str());
        }
        return ResolvedPrefix {
            epoch_num: ep_num,
            epoch_base_seq: ep_base,
            prefix_hash: pp.prefix_hash.to_owned(),
            wire_prefix_block: pp.prefix_block.to_owned(),
            wire_prefix_counter: pp.prefix_counter,
            pinned_prefix: pp.pinned_prefix.to_vec(),
            pinned_id_set,
            prefix_blob_ids,
            pinned_atoms_for_shadow: Vec::new(),
        };
    }

    let (ep_num, ep_base, hash, blk, ctr, pinned_prefix, pinned_id_set, raw_b, shadow) = {
        let mut reused = None;
        if let Some(prev) = params.prev_frame {
            let prev_ids: FxHashSet<&str> = prev
                .pinned_prefix
                .iter()
                .map(|(id, _)| id.as_str())
                .collect();
            let valid = prev.pinned_prefix.iter().all(|(id, rev)| {
                eligible_by_id.get(id.as_str()).is_some_and(|pa| {
                    pa.atom.revision == *rev && pa.atom.status == LifecycleState::Active
                })
            });
            let new_hp = eligible_by_id.values().any(|pa| {
                let a = pa.atom;
                a.tier >= EpistemicTier::E2Verified
                    && a.is_hard_pin()
                    && a.verified_seq.unwrap_or(a.origin_seq).max(a.origin_seq)
                        > prev.epoch_base_seq
                    && !prev_ids.contains(a.atom_id.as_str())
            });
            if valid && !new_hp && !(prev.pinned_prefix.is_empty() && !eligible_by_id.is_empty()) {
                let mut locked = Vec::with_capacity(prev.pinned_prefix.len());
                let mut ctr = if prev.pinned_prefix.is_empty() {
                    TokenCounter::new()
                } else {
                    open_c
                };
                let (mut rb, mut rb_tok) = (FxHashSet::default(), 0_u32);
                for (id, _) in &prev.pinned_prefix {
                    if let Some(pa) = eligible_by_id.get(id.as_str()) {
                        ctr.push_byte(b'\n');
                        ctr.extend(&pa.clause_counter);
                        for b in collect_atom_blob_refs(pa.atom) {
                            if let Some((_, bc)) = blob_map.get(b)
                                && rb.insert(b)
                            {
                                rb_tok = rb_tok.saturating_add(bc.tokens().max(1));
                            }
                        }
                        locked.push(pa);
                    }
                }
                if locked.is_empty() {
                    ctr = TokenCounter::new();
                } else {
                    ctr.extend(&close_c);
                }
                if ctr.tokens().saturating_add(rb_tok) <= prefix_budget_tokens
                    && ctr.byte_len() <= MAX_COMPILE_BYTES / 2
                {
                    let blk = format_block_from_iter(
                        "[FROZEN_PREFIX]",
                        locked.iter().map(|p| p.clause.as_ref()),
                        "[/FROZEN_PREFIX]",
                    );
                    let hash = format!("b3:{}", blake3::hash(blk.as_bytes()).to_hex());
                    reused = Some((locked, blk, ctr, hash, prev.epoch_num, prev.epoch_base_seq));
                }
            }
        }
        let (pinned, blk, ctr, hash, ep, base) = reused.unwrap_or_else(|| {
            let pool: Vec<_> = eligible_by_id
                .values()
                .map(|pa| PrefixItem {
                    item: pa,
                    atom: pa.atom,
                    clause: pa.clause.as_ref(),
                    clause_counter: pa.clause_counter,
                    utility_milli: utility_milli(&pa.atom.credit, pa.atom.tier),
                })
                .collect();
            let pk = pack_prefix_pool(
                pool,
                prefix_budget_tokens,
                |b| blob_map.get(b).map(|(_, bc)| bc.tokens().max(1)),
                |_, a, emit| collect_atom_blob_refs(a).into_iter().for_each(emit),
            );
            let next_ep = params
                .prev_frame
                .map_or(1, |f| f.epoch_num.saturating_add(1));
            (
                pk.chosen,
                pk.prefix_block,
                pk.prefix_counter,
                pk.prefix_hash,
                next_ep,
                params.head_seq,
            )
        });
        let raw_b: Vec<&'a str> = pinned
            .iter()
            .flat_map(|pa| collect_atom_blob_refs(pa.atom))
            .collect();
        (
            ep,
            base,
            hash,
            blk,
            ctr,
            pinned
                .iter()
                .map(|pa| (pa.atom.atom_id.clone(), pa.atom.revision))
                .collect(),
            pinned.iter().map(|pa| pa.atom.atom_id.as_str()).collect(),
            raw_b,
            pinned.iter().map(|pa| pa.atom).collect(),
        )
    };
    let prefix_blob_ids = raw_b
        .into_iter()
        .filter(|b| blob_map.contains_key(b))
        .collect();
    ResolvedPrefix {
        epoch_num: ep_num,
        epoch_base_seq: ep_base,
        prefix_hash: hash,
        wire_prefix_block: blk,
        wire_prefix_counter: ctr,
        pinned_prefix,
        pinned_id_set,
        prefix_blob_ids,
        pinned_atoms_for_shadow: shadow,
    }
}
