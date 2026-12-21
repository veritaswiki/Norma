use norma_core::{
    Anchor, Atom, AtomKind, AtomValue, Cardinality, CompactStep, CreditStats, GuardPolarity,
    ScopeKey,
};

use crate::error::{EngineError, EngineResult};
use crate::ledger::codec::{
    BinaryReader, BinaryWriter, lifecycle_from_u8, lifecycle_to_u8, tier_from_u8, tier_to_u8,
};

const MAX_ATOM_VALUE_DEPTH: usize = 32;

pub(crate) fn write_scope(w: &mut BinaryWriter, s: &ScopeKey) -> EngineResult<()> {
    let mask = u8::from(s.workspace.is_some())
        | (u8::from(s.repo.is_some()) << 1)
        | (u8::from(s.task.is_some()) << 2)
        | (u8::from(s.session.is_some()) << 3);
    w.write_u8(mask);
    for v in [&s.workspace, &s.repo, &s.task, &s.session]
        .into_iter()
        .flatten()
    {
        w.write_str(v)?;
    }
    Ok(())
}

pub(crate) fn read_scope(r: &mut BinaryReader<'_>) -> EngineResult<ScopeKey> {
    let mask = r.read_u8()?;
    if (mask & !0x0F) != 0 {
        return Err(EngineError::Codec(format!("invalid scope mask {mask}")));
    }
    Ok(ScopeKey {
        workspace: if (mask & 1) != 0 {
            Some(r.read_str()?)
        } else {
            None
        },
        repo: if (mask & 2) != 0 {
            Some(r.read_str()?)
        } else {
            None
        },
        task: if (mask & 4) != 0 {
            Some(r.read_str()?)
        } else {
            None
        },
        session: if (mask & 8) != 0 {
            Some(r.read_str()?)
        } else {
            None
        },
    })
}

fn write_atom_value(w: &mut BinaryWriter, v: &AtomValue, depth: usize) -> EngineResult<()> {
    if depth > MAX_ATOM_VALUE_DEPTH {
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
            w.write_str(s)?;
        }
        AtomValue::Literal(s) => {
            w.write_u8(3);
            w.write_str(s)?;
        }
        AtomValue::Tuple(items) => {
            w.write_u8(4);
            w.write_len(items.len())?;
            for item in items {
                write_atom_value(w, item, depth + 1)?;
            }
        }
        AtomValue::BlobRef(s) => {
            w.write_u8(5);
            w.write_str(s)?;
        }
    }
    Ok(())
}

fn read_atom_value(r: &mut BinaryReader<'_>, depth: usize) -> EngineResult<AtomValue> {
    if depth > MAX_ATOM_VALUE_DEPTH {
        return Err(EngineError::Codec("atom value nesting too deep".into()));
    }
    match r.read_u8()? {
        0 => Ok(AtomValue::Int(r.read_i64()?)),
        1 => Ok(AtomValue::Bool(r.read_bool()?)),
        2 => Ok(AtomValue::Sym(r.read_str()?)),
        3 => Ok(AtomValue::Literal(r.read_str()?)),
        4 => {
            let count = r.read_len(1)?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(read_atom_value(r, depth + 1)?);
            }
            Ok(AtomValue::Tuple(items))
        }
        5 => Ok(AtomValue::BlobRef(r.read_str()?)),
        other => Err(EngineError::Codec(format!(
            "invalid atom value tag {other}"
        ))),
    }
}

pub(crate) fn write_atom_kind(w: &mut BinaryWriter, kind: &AtomKind) -> EngineResult<()> {
    match kind {
        AtomKind::State {
            subject,
            slot,
            cardinality,
            value,
        } => {
            w.write_u8(0);
            w.write_str(subject)?;
            w.write_str(slot)?;
            w.write_u8(u8::from(matches!(cardinality, Cardinality::Set)));
            write_atom_value(w, value, 0)?;
        }
        AtomKind::Operator {
            domain,
            match_terms,
            steps,
            postcondition,
        } => {
            w.write_u8(1);
            w.write_str(domain)?;
            w.write_str_vec(match_terms)?;
            w.write_len(steps.len())?;
            for st in steps {
                w.write_str(&st.cmd)?;
                w.write_opt_str(st.expect.as_deref())?;
            }
            w.write_str(postcondition)?;
        }
        AtomKind::Guard {
            target,
            polarity,
            rule,
            redirect,
            hard_pin,
        } => {
            w.write_u8(2);
            w.write_str(target)?;
            w.write_u8(u8::from(matches!(polarity, GuardPolarity::Forbid)));
            w.write_str(rule)?;
            w.write_opt_str(redirect.as_deref())?;
            w.write_bool(*hard_pin);
        }
    }
    Ok(())
}

pub(crate) fn read_atom_kind(r: &mut BinaryReader<'_>) -> EngineResult<AtomKind> {
    match r.read_u8()? {
        0 => {
            let subject = r.read_str()?;
            let slot = r.read_str()?;
            let cardinality = match r.read_u8()? {
                0 => Cardinality::Single,
                1 => Cardinality::Set,
                other => return Err(EngineError::Codec(format!("invalid cardinality {other}"))),
            };
            let value = read_atom_value(r, 0)?;
            Ok(AtomKind::State {
                subject,
                slot,
                cardinality,
                value,
            })
        }
        1 => {
            let domain = r.read_str()?;
            let match_terms = r.read_str_vec()?;
            let step_count = r.read_len(2)?;
            let mut steps = Vec::with_capacity(step_count);
            for _ in 0..step_count {
                steps.push(CompactStep {
                    cmd: r.read_str()?,
                    expect: r.read_opt_str()?,
                });
            }
            let postcondition = r.read_str()?;
            Ok(AtomKind::Operator {
                domain,
                match_terms,
                steps,
                postcondition,
            })
        }
        2 => {
            let target = r.read_str()?;
            let polarity = match r.read_u8()? {
                0 => GuardPolarity::Require,
                1 => GuardPolarity::Forbid,
                other => return Err(EngineError::Codec(format!("invalid polarity {other}"))),
            };
            let rule = r.read_str()?;
            let redirect = r.read_opt_str()?;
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

pub(crate) fn write_anchor(w: &mut BinaryWriter, a: &Anchor) -> EngineResult<()> {
    match a {
        Anchor::FileDigest { path, blake3_hex } => {
            w.write_u8(0);
            w.write_str(path)?;
            w.write_str(blake3_hex)?;
        }
        Anchor::VcsRevision { repo, oid } => {
            w.write_u8(1);
            w.write_str(repo)?;
            w.write_str(oid)?;
        }
        Anchor::ProbeHash {
            probe_key,
            expected_blake3_hex,
        } => {
            w.write_u8(2);
            w.write_str(probe_key)?;
            w.write_str(expected_blake3_hex)?;
        }
        Anchor::SchemaRev { target, rev } => {
            w.write_u8(3);
            w.write_str(target)?;
            w.write_u64(*rev);
        }
        Anchor::LeaseUntilMs { unix_ms } => {
            w.write_u8(4);
            w.write_i64(*unix_ms);
        }
    }
    Ok(())
}

pub(crate) fn read_anchor(r: &mut BinaryReader<'_>) -> EngineResult<Anchor> {
    match r.read_u8()? {
        0 => Ok(Anchor::FileDigest {
            path: r.read_str()?,
            blake3_hex: r.read_str()?,
        }),
        1 => Ok(Anchor::VcsRevision {
            repo: r.read_str()?,
            oid: r.read_str()?,
        }),
        2 => Ok(Anchor::ProbeHash {
            probe_key: r.read_str()?,
            expected_blake3_hex: r.read_str()?,
        }),
        3 => Ok(Anchor::SchemaRev {
            target: r.read_str()?,
            rev: r.read_u64()?,
        }),
        4 => Ok(Anchor::LeaseUntilMs {
            unix_ms: r.read_i64()?,
        }),
        other => Err(EngineError::Codec(format!("invalid anchor tag {other}"))),
    }
}

pub(crate) fn write_atom(w: &mut BinaryWriter, a: &Atom) -> EngineResult<()> {
    w.write_str(&a.atom_id)?;
    w.write_str(&a.space_id)?;
    w.write_u64(a.revision);
    write_scope(w, &a.scope)?;
    write_atom_kind(w, &a.kind)?;
    w.write_opt_str(a.slot_key.as_deref())?;
    w.write_str_vec(&a.subjects)?;
    w.write_str(&a.body_hash)?;
    w.write_u8(tier_to_u8(a.tier));
    w.write_u8(lifecycle_to_u8(a.status));
    w.write_u64(a.origin_seq);
    w.write_opt_u64(a.verified_seq);
    w.write_opt_str(a.superseded_by.as_deref())?;
    w.write_opt_str(a.conflict_group.as_deref())?;
    w.write_len(a.anchors.len())?;
    for anchor in &a.anchors {
        write_anchor(w, anchor)?;
    }
    w.write_u32(a.credit.alpha_milli);
    w.write_u32(a.credit.beta_milli);
    w.write_u32(a.credit.exposures);
    w.write_u32(a.credit.citations);
    w.write_u32(a.credit.ghost_exposures);
    w.write_u64(a.credit.last_outcome_seq);
    w.write_u16_le(a.token_len);
    w.write_str_vec(&a.deref_blobs)?;
    w.write_i64(a.created_at_ms);
    w.write_i64(a.updated_at_ms);
    Ok(())
}

pub(crate) fn read_atom(r: &mut BinaryReader<'_>) -> EngineResult<Atom> {
    let atom_id = r.read_str()?;
    let space_id = r.read_str()?;
    let revision = r.read_u64()?;
    let scope = read_scope(r)?;
    let kind = read_atom_kind(r)?;
    let slot_key = r.read_opt_str()?;
    let subjects = r.read_str_vec()?;
    let body_hash = r.read_str()?;
    let tier = tier_from_u8(r.read_u8()?)?;
    let status = lifecycle_from_u8(r.read_u8()?)?;
    let origin_seq = r.read_u64()?;
    let verified_seq = r.read_opt_u64()?;
    let superseded_by = r.read_opt_str()?;
    let conflict_group = r.read_opt_str()?;
    let anchor_count = r.read_len(1)?;
    let mut anchors = Vec::with_capacity(anchor_count);
    for _ in 0..anchor_count {
        anchors.push(read_anchor(r)?);
    }
    let credit = CreditStats {
        alpha_milli: r.read_u32()?,
        beta_milli: r.read_u32()?,
        exposures: r.read_u32()?,
        citations: r.read_u32()?,
        ghost_exposures: r.read_u32()?,
        last_outcome_seq: r.read_u64()?,
    };
    let token_len = r.read_u16_le()?;
    let deref_blobs = r.read_str_vec()?;
    let created_at_ms = r.read_i64()?;
    let updated_at_ms = r.read_i64()?;
    Ok(Atom {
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
        updated_at_ms,
    })
}
