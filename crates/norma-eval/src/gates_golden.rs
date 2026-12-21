use std::collections::BTreeSet;
use std::fs;

use norma_core::compact_codec::{
    CAS_MANIFEST_MAGIC, COMPACT_FRAME_MAGIC, COMPACT_JSON_PREFIX, PACK_REF_MAGIC, compress_frame,
    decode_cas_manifest, decode_compact_json, decode_pack_ref, decompress_frame,
    encode_cas_manifest, encode_compact_json, encode_pack_ref, read_u64_leb128, write_u64_leb128,
    zigzag_decode_i64, zigzag_encode_i64,
};
use norma_core::json::{ToJson, to_json_string};
use norma_core::{
    AtomKind, AtomValue, Cardinality, ScopeKey, WIRE_FORMAT, WIRE_PREFIX_HEADER_PREFIX,
    WitnessKind, compute_body_hash, compute_conflict_group, compute_slot_key,
};
use norma_engine::segment::{Nmg1SegmentHeader, SEGMENT_MAGIC, SEGMENT_VERSION};
use norma_server::schemas::{
    TOOL_MEM_ASSERT, TOOL_MEM_BLOB_PUT, TOOL_MEM_COMPILE, TOOL_MEM_DEREF, TOOL_MEM_FEEDBACK,
    TOOL_MEM_STATUS, TOOL_MEM_TRANSITION, tool_definitions,
};
use norma_store::{AssertRequest, CompileRequest, NormaStore, StoreConfig, sidecar_field_path};

use crate::eval_json as json;
use crate::harness::{GateOutcome, GateResult, TempWorkDir, execute_gate};

fn verify_core_golden_vectors() -> Result<usize, String> {
    let mut checks = 0usize;
    if WIRE_FORMAT != "NORM/1" || WIRE_PREFIX_HEADER_PREFIX != "=== NORM/1 prefix_hash=" {
        return Err("NORM/1 wire format constants drifted".to_string());
    }
    checks += 1;

    if COMPACT_FRAME_MAGIC != *b"NCZ1"
        || CAS_MANIFEST_MAGIC != *b"NCC1"
        || PACK_REF_MAGIC != *b"NCP1"
        || COMPACT_JSON_PREFIX != "NCZ1:"
    {
        return Err("compact_codec magic constants drifted".to_string());
    }
    checks += 1;

    let leb_golden: [(u64, &[u8]); 5] = [
        (0, &[0x00]),
        (127, &[0x7F]),
        (128, &[0x80, 0x01]),
        (300, &[0xAC, 0x02]),
        (
            u64::MAX,
            &[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01],
        ),
    ];
    for (val, expected) in leb_golden {
        let mut enc = Vec::new();
        write_u64_leb128(&mut enc, val);
        if enc.as_slice() != expected {
            return Err(format!("LEB128 golden drift for {val}"));
        }
        let mut pos = 0usize;
        if read_u64_leb128(&enc, &mut pos) != Some(val) || pos != enc.len() {
            return Err(format!("LEB128 decode drift for {val}"));
        }
        checks += 1;
    }

    let zz_golden: [(i64, u64); 5] = [
        (0, 0),
        (-1, 1),
        (1, 2),
        (i64::MAX, u64::MAX - 1),
        (i64::MIN, u64::MAX),
    ];
    for (signed, encoded) in zz_golden {
        if zigzag_encode_i64(signed) != encoded || zigzag_decode_i64(encoded) != signed {
            return Err(format!("ZigZag golden drift for {signed}"));
        }
        checks += 1;
    }

    let payload = b"norma-golden-vector-deterministic-frame-v5";
    let f1 = compress_frame(payload);
    let f2 = compress_frame(payload);
    if f1 != f2
        || decompress_frame(&f1)
            .map_err(|e| format!("decompress: {e}"))?
            .as_ref()
            != payload.as_slice()
    {
        return Err("NCZ1 frame non-deterministic or roundtrip mismatch".to_string());
    }
    checks += 1;

    let pr1 = encode_pack_ref([0x11u8; 32], 4096, 512);
    let pr2 = encode_pack_ref([0x11u8; 32], 4096, 512);
    if pr1 != pr2 || pr1.len() != 44 {
        return Err("NCP1 pack_ref golden drift".to_string());
    }
    let decoded_pr = decode_pack_ref(&pr1)
        .map_err(|e| format!("decode_pack_ref: {e}"))?
        .ok_or_else(|| "decode_pack_ref returned None".to_string())?;
    if decoded_pr.pack_hash != [0x11u8; 32] || decoded_pr.offset != 4096 || decoded_pr.len != 512 {
        return Err("NCP1 decoded fields drifted".to_string());
    }
    checks += 1;

    let cm = encode_cas_manifest(1024, &[([0x22u8; 32], 512), ([0x33u8; 32], 512)]);
    let decoded_cm = decode_cas_manifest(&cm)
        .map_err(|e| format!("decode_cas_manifest: {e}"))?
        .ok_or_else(|| "decode_cas_manifest returned None".to_string())?;
    if decoded_cm.raw_len != 1024 || decoded_cm.chunks.len() != 2 {
        return Err("NCC1 manifest golden drift".to_string());
    }
    checks += 1;

    let cj = encode_compact_json(r#"{"space":"norma","v":5}"#);
    if decode_compact_json(&cj)
        .map_err(|e| format!("decode_compact_json: {e}"))?
        .as_ref()
        != r#"{"space":"norma","v":5}"#
    {
        return Err("compact JSON golden drift".to_string());
    }
    checks += 1;

    let kind = AtomKind::State {
        subject: "svc:norma".to_string(),
        slot: "bind_addr".to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal("127.0.0.1:19420".to_string()),
    };
    let scope = ScopeKey::global();
    let bh1 = compute_body_hash(&kind);
    let bh2 = compute_body_hash(&kind);
    let sk1 = compute_slot_key("golden-sp", &scope, &kind);
    let sk2 = compute_slot_key("golden-sp", &scope, &kind);
    let sk_str = sk1
        .as_deref()
        .ok_or_else(|| "slot key missing".to_string())?;
    let cg1 = compute_conflict_group(sk_str, "atom_a", "atom_b");
    let cg2 = compute_conflict_group(sk_str, "atom_a", "atom_b");
    if bh1 != bh2 || sk1 != sk2 || cg1 != cg2 || bh1.is_empty() || cg1.is_empty() {
        return Err("canonical hash golden determinism failed".to_string());
    }
    checks += 1;

    Ok(checks)
}

fn verify_store_and_field_v3_ssot() -> Result<(String, u32), String> {
    let dir = TempWorkDir::new("g23-golden")?;
    let data_dir = dir.path().join("store");
    let db_path = data_dir.join(norma_store::config::NMG1_SEGMENT_FILE);
    let field_path = sidecar_field_path(&db_path);

    let (prefix_hash_1, full_text_1) = {
        let store = NormaStore::open(StoreConfig::new(&data_dir))
            .map_err(|e| format!("open store: {e}"))?;
        let req = AssertRequest::new(
            "g23-ssot",
            ScopeKey::global(),
            AtomKind::State {
                subject: "svc:norma".to_string(),
                slot: "wire_version".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("NORM/1-V3-SSOT".to_string()),
            },
            WitnessKind::PrincipalDirective,
        );
        store
            .assert_atom(req)
            .map_err(|e| format!("assert golden atom: {e}"))?;

        let mut creq1 = CompileRequest::new("g23-ssot");
        creq1.query = "wire_version".to_string();
        let c1 = store
            .compile(creq1)
            .map_err(|e| format!("compile 1: {e}"))?;

        let mut creq2 = CompileRequest::new("g23-ssot");
        creq2.query = "wire_version".to_string();
        let c2 = store
            .compile(creq2)
            .map_err(|e| format!("compile 2: {e}"))?;

        if c1.prefix_hash != c2.prefix_hash || c1.full_text != c2.full_text {
            return Err("compile output drifted across identical calls".to_string());
        }
        (c1.prefix_hash, c1.full_text)
    };

    let field_bytes = fs::read(&field_path)
        .map_err(|e| format!("read segment '{}': {e}", field_path.display()))?;
    let magic = field_bytes
        .get(0..4)
        .ok_or_else(|| "missing segment magic".to_string())?;
    let header = Nmg1SegmentHeader::decode(&field_bytes)
        .map_err(|e| format!("segment SSOT violation: magic={magic:?} decode_err={e}"))?;
    let field_version = u32::from(header.version);
    if magic != SEGMENT_MAGIC || header.version != SEGMENT_VERSION {
        return Err(format!(
            "segment SSOT violation: magic={magic:?} version={field_version}"
        ));
    }

    let reopened =
        NormaStore::open(StoreConfig::new(&data_dir)).map_err(|e| format!("reopen store: {e}"))?;
    let mut creq3 = CompileRequest::new("g23-ssot");
    creq3.query = "wire_version".to_string();
    let c3 = reopened
        .compile(creq3)
        .map_err(|e| format!("compile after reopen: {e}"))?;
    if c3.prefix_hash != prefix_hash_1 || c3.full_text != full_text_1 {
        return Err("NORM/1 compiled output drifted across V3 .field reopen".to_string());
    }

    Ok((prefix_hash_1, field_version))
}

fn verify_mcp_schema_ssot() -> Result<(usize, String), String> {
    let defs_a = tool_definitions();
    let defs_b = tool_definitions();
    let json_a = to_json_string(&defs_a.to_json());
    let json_b = to_json_string(&defs_b.to_json());
    if json_a != json_b {
        return Err("MCP tool_definitions serialization is non-deterministic".to_string());
    }

    let expected: BTreeSet<&str> = [
        TOOL_MEM_COMPILE,
        TOOL_MEM_DEREF,
        TOOL_MEM_ASSERT,
        TOOL_MEM_BLOB_PUT,
        TOOL_MEM_TRANSITION,
        TOOL_MEM_FEEDBACK,
        TOOL_MEM_STATUS,
    ]
    .into_iter()
    .collect();

    let mut actual: BTreeSet<String> = BTreeSet::new();
    for def in &defs_a {
        let name = def
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "tool definition missing name".to_string())?;
        if !actual.insert(name.to_string()) {
            return Err(format!("duplicate MCP tool definition '{name}'"));
        }
        let additional = def
            .get("inputSchema")
            .and_then(|s| s.get("additionalProperties"))
            .and_then(|v| v.as_bool());
        if additional != Some(false) {
            return Err(format!(
                "tool '{name}' must enforce additionalProperties=false"
            ));
        }
    }

    let actual_refs: BTreeSet<&str> = actual.iter().map(String::as_str).collect();
    if actual_refs != expected {
        return Err(format!(
            "MCP tool set drift: actual={actual_refs:?} expected={expected:?}"
        ));
    }

    let digest = blake3::hash(json_a.as_bytes()).to_hex().to_string();
    Ok((defs_a.len(), digest))
}

pub fn run_g23() -> GateResult {
    execute_gate("G23", "Zero-Drift Golden Vectors & API/Format SSOT", || {
        let core_checks = verify_core_golden_vectors()?;
        let (prefix_hash, field_version) = verify_store_and_field_v3_ssot()?;
        let (tool_count, schema_digest) = verify_mcp_schema_ssot()?;

        let metrics = json!({
            "core_golden_checks": core_checks,
            "field_image_version": field_version,
            "prefix_hash": prefix_hash,
            "mcp_tool_count": tool_count,
            "mcp_schema_blake3": schema_digest
        });
        Ok(GateOutcome::pass(
            metrics,
            format!(
                "{core_checks} golden vector checks passed, .field V{field_version} SSOT verified, {tool_count} MCP schemas locked"
            ),
        ))
    })
}
