use crate::types::{AtomKind, AtomValue, Cardinality, ScopeKey};

fn update_lp(h: &mut blake3::Hasher, bytes: &[u8]) {
    h.update(&(bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

fn update_strs(h: &mut blake3::Hasher, strs: &[&str]) {
    for s in strs {
        update_lp(h, s.as_bytes());
    }
}

fn update_tag_str(h: &mut blake3::Hasher, tag: u8, s: &str) {
    h.update(&[tag]);
    update_lp(h, s.as_bytes());
}

fn update_opt_str(h: &mut blake3::Hasher, opt: Option<&str>) {
    h.update(&[u8::from(opt.is_some())]);
    if let Some(s) = opt {
        update_lp(h, s.as_bytes());
    }
}

fn blake3_domain(domain: &[u8], f: impl FnOnce(&mut blake3::Hasher)) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(domain);
    f(&mut h);
    *h.finalize().as_bytes()
}

fn blake3_hex(domain: &[u8], f: impl FnOnce(&mut blake3::Hasher)) -> String {
    crate::hex::encode(&blake3_domain(domain, f))
}

pub fn compute_slot_key(space_id: &str, scope: &ScopeKey, kind: &AtomKind) -> Option<String> {
    let (tag, fields): (&[u8], &[&str]) = match kind {
        AtomKind::State {
            subject,
            slot,
            cardinality: Cardinality::Single,
            ..
        } => (b"state_single\0", &[subject, slot]),
        AtomKind::Guard { target, .. } => (b"guard\0", &[target]),
        _ => return None,
    };
    let sc = scope.canonical_str();
    Some(blake3_hex(b"norma:slot_key:v1\0", |h| {
        update_strs(h, &[space_id, &sc]);
        h.update(tag);
        update_strs(h, fields);
    }))
}

pub fn compute_body_hash(kind: &AtomKind) -> String {
    blake3_hex(b"norma:body_hash:v1\0", |h| hash_atom_kind(h, kind))
}

fn hash_atom_kind(h: &mut blake3::Hasher, kind: &AtomKind) {
    match kind {
        AtomKind::State {
            subject: s,
            slot,
            cardinality: c,
            value: v,
        } => {
            h.update(&[0x01]);
            update_strs(h, &[s, slot, c.as_str()]);
            hash_atom_value(h, v);
        }
        AtomKind::Operator {
            domain: d,
            match_terms: mt,
            steps,
            postcondition: post,
        } => {
            update_tag_str(h, 0x02, d);
            h.update(&(mt.len() as u64).to_le_bytes());
            mt.iter().for_each(|t| update_lp(h, t.as_bytes()));
            h.update(&(steps.len() as u64).to_le_bytes());
            for st in steps {
                update_lp(h, st.cmd.as_bytes());
                update_opt_str(h, st.expect.as_deref());
            }
            update_lp(h, post.as_bytes());
        }
        AtomKind::Guard {
            target: t,
            polarity: p,
            rule: r,
            redirect: red,
            hard_pin: hp,
        } => {
            h.update(&[0x03]);
            update_strs(h, &[t, p.as_str(), r]);
            update_opt_str(h, red.as_deref());
            h.update(&[u8::from(*hp)]);
        }
    }
}

fn hash_atom_value(h: &mut blake3::Hasher, value: &AtomValue) {
    match value {
        AtomValue::Int(n) => {
            h.update(&[0x10]);
            h.update(&n.to_le_bytes());
        }
        AtomValue::Bool(b) => _ = h.update(&[0x11, u8::from(*b)]),
        AtomValue::Sym(s) => update_tag_str(h, 0x12, s),
        AtomValue::Literal(s) => update_tag_str(h, 0x13, s),
        AtomValue::BlobRef(b) => update_tag_str(h, 0x15, b),
        AtomValue::Tuple(items) => {
            h.update(&[0x14]);
            h.update(&(items.len() as u64).to_le_bytes());
            items.iter().for_each(|i| hash_atom_value(h, i));
        }
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let da = blake3_domain(b"norma:ct_eq:v1\0", |h| update_lp(h, a));
    let db = blake3_domain(b"norma:ct_eq:v1\0", |h| update_lp(h, b));
    let diff = da
        .iter()
        .zip(&db)
        .fold(0u8, |acc, (&x, &y)| acc | std::hint::black_box(x ^ y));
    std::hint::black_box(diff) == 0 && a.len() == b.len()
}

pub fn compute_event_hash(
    prev: &[u8; 32],
    seq: u64,
    space: &str,
    atom: &str,
    ev: &str,
    payload: &str,
) -> [u8; 32] {
    blake3_domain(b"norma:event_hash:v1\0", |h| {
        h.update(prev);
        h.update(&seq.to_le_bytes());
        update_strs(h, &[space, atom, ev, payload]);
    })
}

pub fn compute_payload_digest_v2_bin(canonical_bytes: &[u8]) -> [u8; 32] {
    blake3_domain(b"norma:payload:v2\0", |h| {
        h.update(canonical_bytes);
    })
}

pub fn canonicalize_json_payload_bytes(payload_json: &str) -> Option<Vec<u8>> {
    let val = crate::json::parse_json(payload_json).ok()?;
    Some(crate::json::to_json_string(&val).into_bytes())
}

pub fn compute_event_hash_v2(
    prev: &[u8; 32],
    seq: u64,
    space: &str,
    atom: &str,
    event_tag: u8,
    payload_digest: &[u8; 32],
) -> [u8; 32] {
    blake3_domain(b"norma:event_hash:v2\0", |h| {
        h.update(prev);
        h.update(&seq.to_le_bytes());
        update_strs(h, &[space, atom]);
        h.update(&[event_tag]);
        h.update(payload_digest);
    })
}

pub fn compute_conflict_group(slot_key: &str, id_a: &str, id_b: &str) -> String {
    let (lo, hi) = if id_a <= id_b {
        (id_a, id_b)
    } else {
        (id_b, id_a)
    };
    let d = blake3_hex(b"norma:conflict_group:v1\0", |h| {
        update_strs(h, &[slot_key, lo, hi])
    });
    d.get(..16).unwrap_or(&d).to_string()
}
