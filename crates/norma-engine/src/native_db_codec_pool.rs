use norma_core::fxhash::FxHashMap;
use norma_core::{
    AtomKind, AtomValue, Cardinality, CompactStep, CreditStats, GuardPolarity, ScopeKey,
};

use crate::epistemic::{EpistemicResult, EpistemicState, SupersessionEdge};
use crate::error::{EngineError, EngineResult};
use crate::frame_store::{read_frame_record, write_frame_record};
use crate::ledger::atom_codec::read_anchor;
use crate::ledger::codec::{BinaryReader, BinaryWriter, hex_encode};
use crate::native_db::space::SpaceState;

use super::{
    ATOM_F_BODY_DERIVED, ATOM_F_DEFAULT_CREDIT, ATOM_F_HAS_ANCHORS, ATOM_F_HAS_BLOBS,
    ATOM_F_HAS_CONFLICT, ATOM_F_HAS_ORIGIN_SESS, ATOM_F_HAS_SUPERSEDED, ATOM_F_REV_ONE,
    ATOM_F_SAME_SPACE, ATOM_F_SLOT_DERIVED, ATOM_F_SUBJ_DERIVED, ATOM_F_UPD_EQ_CREATED,
    ATOM_F_VERIFIED_EQ_ORIGIN,
};

pub(super) struct StrPool {
    map: FxHashMap<String, u32>,
    items: Vec<String>,
}

impl StrPool {
    pub(super) fn new() -> Self {
        Self {
            map: FxHashMap::default(),
            items: Vec::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn intern(&mut self, s: &str) -> EngineResult<u32> {
        if let Some(&id) = self.map.get(s) {
            return Ok(id);
        }
        let id = u32::try_from(self.items.len())
            .map_err(|_| EngineError::CapacityOverflow("str_pool"))?;
        let owned = s.to_owned();
        self.items.push(owned.clone());
        self.map.insert(owned, id);
        Ok(id)
    }

    pub(super) fn write_to(&self, w: &mut BinaryWriter) -> EngineResult<()> {
        w.write_len(self.items.len())?;
        for s in &self.items {
            w.write_str(s)?;
        }
        Ok(())
    }

    pub(super) fn read_borrowed<'a>(r: &mut BinaryReader<'a>) -> EngineResult<Vec<&'a str>> {
        let n = r.read_len(1)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let slen = r.read_len(0)?;
            let raw = r.read_exact_slice(slen)?;
            let s = std::str::from_utf8(raw).map_err(|_| EngineError::InvalidUtf8)?;
            out.push(s);
        }
        Ok(out)
    }
}

pub(super) fn pool_get(pool: &[&str], idx: u32) -> EngineResult<String> {
    pool.get(idx as usize)
        .map(|s| (*s).to_owned())
        .ok_or(EngineError::OutOfBounds {
            index: idx as usize,
            len: pool.len(),
        })
}

fn hex_decode_fixed<const N: usize>(s: &str) -> Option<[u8; N]> {
    let raw = s.as_bytes();
    if raw.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, dst) in out.iter_mut().enumerate() {
        let hi = hex_nibble_lower(*raw.get(i * 2)?)?;
        let lo = hex_nibble_lower(*raw.get(i * 2 + 1)?)?;
        *dst = (hi << 4) | lo;
    }
    Some(out)
}

pub(super) fn hex_decode_12(s: &str) -> Option<[u8; 12]> {
    hex_decode_fixed(s)
}

pub(super) fn hex_decode_32_opt(s: &str) -> Option<[u8; 32]> {
    hex_decode_fixed(s)
}

const fn hex_nibble_lower(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

pub(super) fn mint_atom_id_expected(
    id_counter: u64,
    space_id: &str,
    body_hash: &str,
    now_ms: i64,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"norma:nmg1:atom_id:v1\0");
    h.update(&id_counter.to_le_bytes());
    h.update(&now_ms.to_le_bytes());
    h.update(space_id.as_bytes());
    h.update(&[0u8]);
    h.update(body_hash.as_bytes());
    let d = h.finalize();
    hex_encode(d.as_bytes().get(..12).unwrap_or(d.as_bytes()))
}

pub(super) fn mint_event_id_expected(
    seq: u64,
    space_id: &str,
    atom_id: &str,
    created_at_ms: i64,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"norma:nmg1:event_id:v1\0");
    h.update(&seq.to_le_bytes());
    h.update(&created_at_ms.to_le_bytes());
    h.update(space_id.as_bytes());
    h.update(&[0u8]);
    h.update(atom_id.as_bytes());
    let digest = h.finalize();
    let short = digest.as_bytes().get(..12).unwrap_or(digest.as_bytes());
    format!("ev_{seq}_{}", hex_encode(short))
}

pub(super) fn read_pooled_scope(r: &mut BinaryReader<'_>, pool: &[&str]) -> EngineResult<ScopeKey> {
    let mask = r.read_u8()?;
    if (mask & !0x0F) != 0 {
        return Err(EngineError::Codec(format!("invalid scope mask {mask}")));
    }
    let mut opt = |bit: u8| -> EngineResult<Option<String>> {
        ((mask & bit) != 0)
            .then(|| pool_get(pool, r.read_u32()?))
            .transpose()
    };
    Ok(ScopeKey {
        workspace: opt(1)?,
        repo: opt(2)?,
        task: opt(4)?,
        session: opt(8)?,
    })
}

pub(super) fn write_pooled_val(
    w: &mut BinaryWriter,
    v: &AtomValue,
    p: &mut StrPool,
    depth: usize,
) -> EngineResult<()> {
    if depth > 32 {
        return Err(EngineError::Codec("atom value nesting too deep".into()));
    }
    match v {
        AtomValue::Int(n) => {
            w.write_u8(0);
            w.write_i64(*n);
        }
        AtomValue::Bool(b) => {
            w.write_u8(1);
            w.write_bool(*b);
        }
        AtomValue::Sym(s) => {
            w.write_u8(2);
            w.write_u32(p.intern(s)?);
        }
        AtomValue::Literal(s) => {
            w.write_u8(3);
            w.write_u32(p.intern(s)?);
        }
        AtomValue::Tuple(items) => {
            w.write_u8(4);
            w.write_len(items.len())?;
            for item in items {
                write_pooled_val(w, item, p, depth + 1)?;
            }
        }
        AtomValue::BlobRef(s) => {
            w.write_u8(5);
            w.write_u32(p.intern(s)?);
        }
    }
    Ok(())
}

pub(super) fn read_pooled_val(
    r: &mut BinaryReader<'_>,
    pool: &[&str],
    depth: usize,
) -> EngineResult<AtomValue> {
    if depth > 32 {
        return Err(EngineError::Codec("atom value nesting too deep".into()));
    }
    match r.read_u8()? {
        0 => Ok(AtomValue::Int(r.read_i64()?)),
        1 => Ok(AtomValue::Bool(r.read_bool()?)),
        2 => Ok(AtomValue::Sym(pool_get(pool, r.read_u32()?)?)),
        3 => Ok(AtomValue::Literal(pool_get(pool, r.read_u32()?)?)),
        4 => {
            let n = r.read_len(1)?;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(read_pooled_val(r, pool, depth + 1)?);
            }
            Ok(AtomValue::Tuple(items))
        }
        5 => Ok(AtomValue::BlobRef(pool_get(pool, r.read_u32()?)?)),
        other => Err(EngineError::Codec(format!(
            "invalid atom value tag {other}"
        ))),
    }
}

pub(super) fn write_pooled_kind(
    w: &mut BinaryWriter,
    k: &AtomKind,
    p: &mut StrPool,
) -> EngineResult<()> {
    match k {
        AtomKind::State {
            subject,
            slot,
            cardinality,
            value,
        } => {
            w.write_u8(0);
            w.write_u32(p.intern(subject)?);
            w.write_u32(p.intern(slot)?);
            w.write_u8(u8::from(matches!(cardinality, Cardinality::Set)));
            write_pooled_val(w, value, p, 0)?;
        }
        AtomKind::Operator {
            domain,
            match_terms,
            steps,
            postcondition,
        } => {
            w.write_u8(1);
            w.write_u32(p.intern(domain)?);
            w.write_len(match_terms.len())?;
            for t in match_terms {
                w.write_u32(p.intern(t)?);
            }
            w.write_len(steps.len())?;
            for st in steps {
                w.write_u32(p.intern(&st.cmd)?);
                write_opt_pool(w, st.expect.as_deref(), p)?;
            }
            w.write_u32(p.intern(postcondition)?);
        }
        AtomKind::Guard {
            target,
            polarity,
            rule,
            redirect,
            hard_pin,
        } => {
            w.write_u8(2);
            w.write_u32(p.intern(target)?);
            w.write_u8(u8::from(matches!(polarity, GuardPolarity::Forbid)));
            w.write_u32(p.intern(rule)?);
            write_opt_pool(w, redirect.as_deref(), p)?;
            w.write_bool(*hard_pin);
        }
    }
    Ok(())
}

pub(super) fn read_pooled_kind(r: &mut BinaryReader<'_>, pool: &[&str]) -> EngineResult<AtomKind> {
    match r.read_u8()? {
        0 => {
            let subject = pool_get(pool, r.read_u32()?)?;
            let slot = pool_get(pool, r.read_u32()?)?;
            let cardinality = match r.read_u8()? {
                0 => Cardinality::Single,
                1 => Cardinality::Set,
                o => return Err(EngineError::Codec(format!("invalid cardinality {o}"))),
            };
            let value = read_pooled_val(r, pool, 0)?;
            Ok(AtomKind::State {
                subject,
                slot,
                cardinality,
                value,
            })
        }
        1 => {
            let domain = pool_get(pool, r.read_u32()?)?;
            let match_terms = read_pool_vec(r, pool)?;
            let sc = r.read_len(1)?;
            let steps = read_col_with(sc, || {
                Ok(CompactStep {
                    cmd: pool_get(pool, r.read_u32()?)?,
                    expect: read_opt_pool(r, pool)?,
                })
            })?;
            let postcondition = pool_get(pool, r.read_u32()?)?;
            Ok(AtomKind::Operator {
                domain,
                match_terms,
                steps,
                postcondition,
            })
        }
        2 => {
            let target = pool_get(pool, r.read_u32()?)?;
            let polarity = match r.read_u8()? {
                0 => GuardPolarity::Require,
                1 => GuardPolarity::Forbid,
                o => return Err(EngineError::Codec(format!("invalid polarity {o}"))),
            };
            let rule = pool_get(pool, r.read_u32()?)?;
            let redirect = read_opt_pool(r, pool)?;
            let hard_pin = r.read_bool()?;
            Ok(AtomKind::Guard {
                target,
                polarity,
                rule,
                redirect,
                hard_pin,
            })
        }
        other => Err(EngineError::Codec(format!("invalid atom kind tag {other}"))),
    }
}

pub(super) fn read_pool_vec(r: &mut BinaryReader<'_>, pool: &[&str]) -> EngineResult<Vec<String>> {
    let n = r.read_len(1)?;
    read_col_with(n, || pool_get(pool, r.read_u32()?))
}

pub(super) fn read_credit(r: &mut BinaryReader<'_>) -> EngineResult<CreditStats> {
    Ok(CreditStats {
        alpha_milli: r.read_u32()?,
        beta_milli: r.read_u32()?,
        exposures: r.read_u32()?,
        citations: r.read_u32()?,
        ghost_exposures: r.read_u32()?,
        last_outcome_seq: r.read_u64()?,
    })
}

pub(super) fn read_u32_col(r: &mut BinaryReader<'_>, count: usize) -> EngineResult<Vec<u32>> {
    read_col_with(count, || r.read_u32())
}

pub(super) fn read_u64_col(r: &mut BinaryReader<'_>, count: usize) -> EngineResult<Vec<u64>> {
    read_col_with(count, || r.read_u64())
}

pub(super) fn read_str_col(r: &mut BinaryReader<'_>, count: usize) -> EngineResult<Vec<String>> {
    read_col_with(count, || r.read_str())
}

pub(super) fn read_i64_col(r: &mut BinaryReader<'_>, count: usize) -> EngineResult<Vec<i64>> {
    read_col_with(count, || r.read_i64())
}

fn write_opt_pool(w: &mut BinaryWriter, s: Option<&str>, p: &mut StrPool) -> EngineResult<()> {
    match s {
        Some(v) => {
            w.write_u8(1);
            w.write_u32(p.intern(v)?);
        }
        None => w.write_u8(0),
    }
    Ok(())
}

fn read_opt_pool(r: &mut BinaryReader<'_>, pool: &[&str]) -> EngineResult<Option<String>> {
    r.read_bool()?
        .then(|| pool_get(pool, r.read_u32()?))
        .transpose()
}

pub(super) fn write_aux_v5(
    body: &mut BinaryWriter,
    space: &SpaceState,
    base_ts: i64,
    str_pool: &mut StrPool,
) -> EngineResult<()> {
    let edges = space.epistemic.supersession_edges();
    body.write_len(edges.len())?;
    for e in edges.values() {
        body.write_u32(str_pool.intern(&e.old_atom_id)?);
        body.write_u32(str_pool.intern(&e.new_atom_id)?);
        body.write_u32(str_pool.intern(&e.relation)?);
        body.write_u64(e.event_seq);
        body.write_i64(e.created_at_ms.saturating_sub(base_ts));
    }
    let tbs = space.epistemic.tombstone_body_hashes();
    body.write_len(tbs.len())?;
    for ((sp, scope_c, slot_k, bhash), (tid, sup_by)) in tbs {
        body.write_u32(str_pool.intern(sp)?);
        body.write_u32(str_pool.intern(scope_c)?);
        write_opt_pool(body, slot_k.as_deref(), str_pool)?;
        if let Some(raw32) = hex_decode_32_opt(bhash) {
            body.write_u8(1);
            body.write_fixed32(&raw32);
        } else {
            body.write_u8(0);
            body.write_str(bhash)?;
        }
        body.write_u32(str_pool.intern(tid)?);
        write_opt_pool(body, sup_by.as_deref(), str_pool)?;
    }
    let idems = space.epistemic.idempotency_keys();
    body.write_len(idems.len())?;
    for (k, v) in idems {
        body.write_str(k)?;
        body.write_bytes(v)?;
    }
    let frames = space.epistemic.frames().frames_for_space(&space.space_id);
    body.write_len(frames.len())?;
    for f in frames {
        write_frame_record(body, f)?;
    }
    body.write_len(space.custom_edges.len())?;
    for (src, rel, dst, w) in &space.custom_edges {
        body.write_u32(*src);
        body.write_u32(str_pool.intern(rel)?);
        body.write_u32(*dst);
        body.write_u16_le(*w);
    }
    Ok(())
}

pub(super) fn read_aux_section(
    r: &mut BinaryReader<'_>,
    pool: &[&str],
    base_ts: i64,
    ep: &mut EpistemicState,
    compact_tb: bool,
) -> EpistemicResult<Vec<(u32, String, u32, u16)>> {
    let edge_count = r.read_len(3)?;
    for _ in 0..edge_count {
        ep.add_supersession_edge_state(SupersessionEdge {
            old_atom_id: pool_get(pool, r.read_u32()?)?,
            new_atom_id: pool_get(pool, r.read_u32()?)?,
            relation: pool_get(pool, r.read_u32()?)?,
            event_seq: r.read_u64()?,
            created_at_ms: base_ts.saturating_add(r.read_i64()?),
        });
    }
    let tb_count = r.read_len(4)?;
    for _ in 0..tb_count {
        let space_id = pool_get(pool, r.read_u32()?)?;
        let scope_canonical = pool_get(pool, r.read_u32()?)?;
        let slot_key = if compact_tb {
            read_opt_pool(r, pool)?
        } else {
            r.read_opt_str()?
        };
        let body_hash = if compact_tb && r.read_u8()? == 1 {
            hex_encode(r.read_exact_slice(32)?)
        } else {
            r.read_str()?
        };
        let tombstone_id = pool_get(pool, r.read_u32()?)?;
        let superseded_by = if compact_tb {
            read_opt_pool(r, pool)?
        } else {
            r.read_opt_str()?
        };
        ep.tombstone_body_hashes.insert(
            (space_id, scope_canonical, slot_key, body_hash),
            (tombstone_id, superseded_by),
        );
    }
    let idem_count = r.read_len(2)?;
    for _ in 0..idem_count {
        ep.idempotency_keys.insert(r.read_str()?, r.read_bytes()?);
    }
    let frame_count = r.read_len(4)?;
    for _ in 0..frame_count {
        ep.frames.insert(read_frame_record(r)?)?;
    }
    let custom_count = r.read_len(4)?;
    let mut custom_edges = Vec::with_capacity(custom_count);
    for _ in 0..custom_count {
        custom_edges.push((
            r.read_u32()?,
            pool_get(pool, r.read_u32()?)?,
            r.read_u32()?,
            r.read_u16_le()?,
        ));
    }
    Ok(custom_edges)
}

pub(super) fn take_copy<T: Copy>(v: &[T], idx: &mut usize) -> EngineResult<T> {
    let val = *v.get(*idx).ok_or(EngineError::OutOfBounds {
        index: *idx,
        len: v.len(),
    })?;
    *idx += 1;
    Ok(val)
}

pub(super) fn take_clone<T: Clone>(v: &[T], idx: &mut usize) -> EngineResult<T> {
    let val = v.get(*idx).cloned().ok_or(EngineError::OutOfBounds {
        index: *idx,
        len: v.len(),
    })?;
    *idx += 1;
    Ok(val)
}

pub(super) fn take_pool(pool: &[&str], col: &[u32], idx: &mut usize) -> EngineResult<String> {
    let pid = take_copy(col, idx)?;
    pool_get(pool, pid)
}

pub(super) fn take_utf8_slice(bytes: &[u8], pos: &mut usize, len: usize) -> EngineResult<String> {
    let end = pos
        .checked_add(len)
        .ok_or(EngineError::CapacityOverflow("v5 text offset"))?;
    let slice = bytes.get(*pos..end).ok_or(EngineError::TruncatedInput {
        expected: end,
        actual: bytes.len(),
    })?;
    *pos = end;
    std::str::from_utf8(slice)
        .map(ToOwned::to_owned)
        .map_err(|_| EngineError::InvalidUtf8)
}

pub(super) struct V5AtomCols<'a> {
    pub(super) flags: Vec<u16>,
    pub(super) scope_masks: &'a [u8],
    pub(super) kind_tags: &'a [u8],
    pub(super) tier_status: &'a [u8],
    pub(super) tok_bytes: (&'a [u8], &'a [u8]),
    pub(super) slot_hdr: (u8, Option<&'a [u8]>),
    pub(super) card_hdr: (u8, Option<&'a [u8]>),
    pub(super) extra_spaces: Vec<u32>,
    pub(super) revisions: Vec<u64>,
    pub(super) scope_cols: [Vec<u32>; 4],
    pub(super) state_subjects: Vec<u32>,
    pub(super) state_slot_pools: Vec<u32>,
    pub(super) lit_dup_ids: Vec<u32>,
    pub(super) other_vals: Vec<AtomValue>,
    pub(super) op_guards: Vec<AtomKind>,
    pub(super) extra_bhashes: Vec<String>,
    pub(super) extra_skeys: Vec<Option<String>>,
    pub(super) extra_subjs: Vec<Vec<String>>,
    pub(super) origin_deltas: Vec<i64>,
    pub(super) ver_seqs: Vec<Option<u64>>,
    pub(super) sup_cg: (Vec<u32>, Vec<u32>),
    pub(super) ancs_col: Vec<Vec<norma_core::Anchor>>,
    pub(super) creds_col: Vec<CreditStats>,
    pub(super) blobs_col: Vec<Vec<String>>,
    pub(super) time_deltas: (Vec<i64>, Vec<i64>),
    pub(super) aid_hdr: (u8, Option<&'a [u8]>),
    pub(super) aid_ctr_deltas: Vec<i64>,
    pub(super) aid_hex_bytes: &'a [u8],
    pub(super) aid_pool_ids: Vec<u32>,
    pub(super) origin_sess_col: Vec<u32>,
}

fn read_flag_slice<'a>(
    r: &mut BinaryReader<'a>,
    n: usize,
) -> EpistemicResult<(u8, Option<&'a [u8]>)> {
    if n == 0 {
        return Ok((0, None));
    }
    let hdr = r.read_u8()?;
    let slice = (hdr == 2).then(|| r.read_exact_slice(n)).transpose()?;
    Ok((hdr, slice))
}

fn read_col_with<T>(count: usize, mut f: impl FnMut() -> EngineResult<T>) -> EngineResult<Vec<T>> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(f()?);
    }
    Ok(out)
}

impl<'a> V5AtomCols<'a> {
    pub(super) fn read(r: &mut BinaryReader<'a>, pool: &[&str], n: usize) -> EpistemicResult<Self> {
        let all_aid_derived = r.read_u8()?;
        let aid_modes = (all_aid_derived != 1)
            .then(|| r.read_exact_slice(n))
            .transpose()?;
        let flags_lo = r.read_exact_slice(n)?;
        let flags_hi = r.read_exact_slice(n)?;
        let flags: Vec<u16> = flags_lo
            .iter()
            .zip(flags_hi.iter())
            .map(|(&lo, &hi)| u16::from_le_bytes([lo, hi]))
            .collect();
        let scope_masks = r.read_exact_slice(n)?;
        let kind_tags = r.read_exact_slice(n)?;
        let tier_status = r.read_exact_slice(n)?;
        let tok_bytes = (r.read_exact_slice(n)?, r.read_exact_slice(n)?);

        let state_count = kind_tags.iter().filter(|&&t| t <= 2).count();
        let slot_hdr = read_flag_slice(r, state_count)?;
        let card_hdr = read_flag_slice(r, state_count)?;

        let cnt_f = |mask: u16, eq_zero: bool| -> usize {
            flags
                .iter()
                .filter(|&&f| ((f & mask) == 0) == eq_zero)
                .count()
        };
        let extra_spaces = read_u32_col(r, cnt_f(ATOM_F_SAME_SPACE, true))?;
        let revisions = read_u64_col(r, cnt_f(ATOM_F_REV_ONE, true))?;
        let mut scope_cols: [Vec<u32>; 4] = Default::default();
        for (bit, dst) in scope_cols.iter_mut().enumerate() {
            *dst = read_u32_col(
                r,
                scope_masks
                    .iter()
                    .filter(|&&m| (m & (1 << bit)) != 0)
                    .count(),
            )?;
        }

        let state_subjects = read_u32_col(r, state_count)?;
        let slot_pool_cnt = match slot_hdr.0 {
            0 => state_count,
            1 => 0,
            _ => slot_hdr
                .1
                .map_or(0, |s| s.iter().filter(|&&m| m == 0).count()),
        };
        let state_slot_pools = read_u32_col(r, slot_pool_cnt)?;
        let lit_dup_ids = read_u32_col(r, kind_tags.iter().filter(|&&t| t == 1).count())?;

        let other_vals = read_col_with(kind_tags.iter().filter(|&&t| t == 2).count(), || {
            read_pooled_val(r, pool, 0)
        })?;
        let op_guards = read_col_with(kind_tags.iter().filter(|&&t| t >= 3).count(), || {
            read_pooled_kind(r, pool)
        })?;
        let extra_bhashes = read_col_with(cnt_f(ATOM_F_BODY_DERIVED, true), || {
            Ok(if r.read_u8()? == 1 {
                hex_encode(r.read_exact_slice(32)?)
            } else {
                r.read_str()?
            })
        })?;
        let extra_skeys = read_col_with(cnt_f(ATOM_F_SLOT_DERIVED, true), || r.read_opt_str())?;
        let extra_subjs =
            read_col_with(cnt_f(ATOM_F_SUBJ_DERIVED, true), || read_pool_vec(r, pool))?;
        let origin_deltas = read_i64_col(r, n)?;
        let ver_seqs = read_col_with(cnt_f(ATOM_F_VERIFIED_EQ_ORIGIN, true), || r.read_opt_u64())?;
        let sup_cg = (
            read_u32_col(r, cnt_f(ATOM_F_HAS_SUPERSEDED, false))?,
            read_u32_col(r, cnt_f(ATOM_F_HAS_CONFLICT, false))?,
        );
        let ancs_col = read_col_with(cnt_f(ATOM_F_HAS_ANCHORS, false), || {
            let ac = r.read_len(1)?;
            read_col_with(ac, || read_anchor(r))
        })?;
        let creds_col = read_col_with(cnt_f(ATOM_F_DEFAULT_CREDIT, true), || read_credit(r))?;
        let blobs_col = read_col_with(cnt_f(ATOM_F_HAS_BLOBS, false), || read_pool_vec(r, pool))?;
        let time_deltas = (
            read_i64_col(r, n)?,
            read_i64_col(r, cnt_f(ATOM_F_UPD_EQ_CREATED, true))?,
        );

        let (aid_der_cnt, aid_hex_cnt, aid_str_cnt) = if all_aid_derived == 1 {
            (n, 0usize, 0usize)
        } else {
            aid_modes
                .unwrap_or(&[])
                .iter()
                .try_fold((0usize, 0usize, 0usize), |a, &m| match m {
                    0 => Ok((a.0 + 1, a.1, a.2)),
                    1 => Ok((a.0, a.1 + 1, a.2)),
                    2 => Ok((a.0, a.1, a.2 + 1)),
                    o => Err(EngineError::Codec(format!("invalid v5 atom_id mode {o}"))),
                })?
        };
        let aid_ctr_deltas = read_i64_col(r, aid_der_cnt)?;
        let aid_hex_bytes = r.read_exact_slice(aid_hex_cnt.saturating_mul(12))?;
        let aid_pool_ids = read_u32_col(r, aid_str_cnt)?;
        let origin_sess_col = read_u32_col(r, cnt_f(ATOM_F_HAS_ORIGIN_SESS, false))?;

        Ok(Self {
            flags,
            scope_masks,
            kind_tags,
            tier_status,
            tok_bytes,
            slot_hdr,
            card_hdr,
            extra_spaces,
            revisions,
            scope_cols,
            state_subjects,
            state_slot_pools,
            lit_dup_ids,
            other_vals,
            op_guards,
            extra_bhashes,
            extra_skeys,
            extra_subjs,
            origin_deltas,
            ver_seqs,
            sup_cg,
            ancs_col,
            creds_col,
            blobs_col,
            time_deltas,
            aid_hdr: (all_aid_derived, aid_modes),
            aid_ctr_deltas,
            aid_hex_bytes,
            aid_pool_ids,
            origin_sess_col,
        })
    }
}
