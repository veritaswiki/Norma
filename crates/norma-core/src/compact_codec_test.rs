use super::*;

#[test]
fn leb128_roundtrip_and_overflow_rejection() {
    let cases = [
        0u64,
        1,
        127,
        128,
        16_383,
        16_384,
        u64::from(u32::MAX),
        u64::MAX - 1,
        u64::MAX,
    ];
    for v in cases {
        let mut buf = Vec::new();
        write_u64_leb128(&mut buf, v);
        let mut pos = 0;
        assert_eq!(read_u64_leb128(&buf, &mut pos), Some(v));
        assert_eq!(pos, buf.len());
    }
    let mut buf32 = Vec::new();
    write_u32_leb128(&mut buf32, u32::MAX);
    let mut pos32 = 0;
    assert_eq!(read_u32_leb128(&buf32, &mut pos32), Some(u32::MAX));
    assert_eq!(pos32, buf32.len());

    let mut overflow_u32 = Vec::new();
    write_u64_leb128(&mut overflow_u32, u64::from(u32::MAX) + 1);
    let mut pos = 0;
    assert_eq!(read_u32_leb128(&overflow_u32, &mut pos), None);

    let too_long = [0x80u8; 11];
    let mut pos_long = 0;
    assert_eq!(read_u64_leb128(&too_long, &mut pos_long), None);

    let mut tenth_overflow = [0xFFu8; 10];
    tenth_overflow[9] = 0x02;
    let mut pos_ten = 0;
    assert_eq!(read_u64_leb128(&tenth_overflow, &mut pos_ten), None);
}

#[test]
fn zigzag_roundtrip() {
    let cases = [0i64, -1, 1, -2, 2, -123_456, 123_456, i64::MIN, i64::MAX];
    for v in cases {
        assert_eq!(zigzag_decode_i64(zigzag_encode_i64(v)), v);
    }
    assert_eq!(zigzag_encode_i64(0), 0);
    assert_eq!(zigzag_encode_i64(-1), 1);
    assert_eq!(zigzag_encode_i64(1), 2);
}

#[test]
fn lz77_achieves_ten_x_on_repetitive_corpus_and_roundtrips() {
    let mut corpus = Vec::new();
    for i in 0..400u32 {
        let line = format!(
            "{{\"session\":\"sess-{:02}\",\"event\":\"tool_receipt\",\"status\":\"verified_success\",\"workspace\":\"norma\",\"step\":{}}}\n",
            i % 8,
            i % 16
        );
        corpus.extend_from_slice(line.as_bytes());
    }
    let compressed = compress_frame(&corpus);
    assert!(is_compact_frame(&compressed));
    assert!(
        corpus.len() >= compressed.len() * 10,
        "expected >= 10x compression, got {} -> {}",
        corpus.len(),
        compressed.len()
    );
    let decoded = decompress_frame(&compressed);
    assert_eq!(decoded, Ok(Cow::Owned(corpus)));
}

#[test]
fn raw_data_starting_with_magic_and_legacy_fallback() {
    let tricky = b"NCZ1\x01\xff\xffnot-actually-a-frame";
    let framed = compress_frame(tricky);
    assert!(is_compact_frame(&framed));
    let Ok(out) = decompress_frame(&framed) else {
        panic!("tricky payload must roundtrip");
    };
    assert_eq!(out.as_ref(), tricky.as_slice());

    let legacy = b"plain legacy json payload without magic";
    assert!(!is_compact_frame(legacy));
    assert_eq!(
        decompress_frame(legacy),
        Ok(Cow::Borrowed(legacy.as_slice()))
    );

    let empty_framed = compress_frame(b"");
    let Ok(empty_out) = decompress_frame(&empty_framed) else {
        panic!("empty payload must roundtrip");
    };
    assert!(empty_out.is_empty());
}

#[test]
fn corruption_fails_closed() {
    assert!(decompress_frame(b"NCZ1").is_err());
    assert!(decompress_frame(b"NCZ1\x09\x00").is_err());
    assert!(decompress_frame(b"NCZ1\x00\x05abc").is_err());
    assert!(decompress_frame(b"NCZ1\x01\x10\x80\x00").is_err());
    let mut huge = Vec::from(COMPACT_FRAME_MAGIC);
    huge.push(FLAG_LZ77);
    write_u64_leb128(&mut huge, (MAX_DECOMPRESS_BYTES as u64) + 1);
    assert!(decompress_frame(&huge).is_err());
}

#[test]
fn fastcdc_is_deterministic_and_shift_resilient() {
    assert!(chunk_fastcdc(b"").is_empty());
    let mut data = Vec::with_capacity(64 * 1024);
    let mut s = 0x1234_5678_9ABC_DEF0u64;
    for _ in 0..(64 * 1024) {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
        data.push((s >> 56) as u8);
    }
    let c1 = chunk_fastcdc(&data);
    let c2 = chunk_fastcdc(&data);
    assert_eq!(c1, c2);
    let total: usize = c1.iter().map(|c| c.len).sum();
    assert_eq!(total, data.len());
    assert!(c1.len() >= 8);

    let mut shifted = Vec::with_capacity(data.len() + 137);
    shifted.extend_from_slice(&[0xABu8; 137]);
    shifted.extend_from_slice(&data);
    let c_shifted = chunk_fastcdc(&shifted);
    let hashes_orig: Vec<[u8; 32]> = c1.iter().map(|c| c.blake3).collect();
    let preserved = c_shifted
        .iter()
        .filter(|c| hashes_orig.contains(&c.blake3))
        .count();
    assert!(
        preserved >= c1.len() / 2,
        "expected shift resilience, preserved {} of {}",
        preserved,
        c1.len()
    );
}

#[test]
fn cas_manifest_roundtrip_and_validation() {
    assert_eq!(decode_cas_manifest(b"not-a-manifest"), Ok(None));
    let chunks = vec![([0x11u8; 32], 2048u32), ([0x22u8; 32], 4096u32)];
    let encoded = encode_cas_manifest(6144, &chunks);
    assert!(is_cas_manifest(&encoded));
    assert_eq!(
        decode_cas_manifest(&encoded),
        Ok(Some(CasManifest {
            raw_len: 6144,
            chunks: chunks.clone(),
        }))
    );
    let bad_sum = encode_cas_manifest(9999, &chunks);
    assert!(decode_cas_manifest(&bad_sum).is_err());
    let truncated = encoded.get(..encoded.len() - 1).unwrap_or(&[]);
    assert!(decode_cas_manifest(truncated).is_err());
}

#[test]
fn h_zlib_binary_ncz1_beats_base64_and_roundtrips_losslessly() {
    let mut raw = String::from("{\"ops\":[");
    for i in 0..32u32 {
        if i > 0 {
            raw.push(',');
        }
        raw.push_str(&format!(
            "{{\"op\":\"upsert_atom_ref\",\"atom_id\":\"atm_01J00000000000000000000{:03}\",\"space_id\":\"bench_w2a\",\"body_hash\":\"{:064x}\",\"revision\":1,\"status\":\"active\"}}",
            i,
            i + 1
        ));
    }
    raw.push_str("]}");

    let bin_ncz1 = compress_frame_high(raw.as_bytes());
    let b64_ncz1 = encode_compact_json(&raw);

    assert!(is_compact_frame(&bin_ncz1));
    assert!(b64_ncz1.starts_with(COMPACT_JSON_PREFIX));
    assert!(
        bin_ncz1.len() < raw.len() / 2,
        "expected >=2x binary NCZ1 compression, got {} -> {}",
        raw.len(),
        bin_ncz1.len()
    );
    assert!(
        bin_ncz1.len() * 100 <= b64_ncz1.len() * 78,
        "expected binary NCZ1 ({}) to eliminate Base64 +33% overhead vs ({})",
        bin_ncz1.len(),
        b64_ncz1.len()
    );

    let decoded = decompress_frame(&bin_ncz1).expect("binary NCZ1 roundtrip");
    assert_eq!(decoded.as_ref(), raw.as_bytes());
    let decoded_b64 = decode_compact_json(&b64_ncz1).expect("legacy b64 roundtrip");
    assert_eq!(decoded_b64.as_ref(), raw.as_str());
}

#[test]
fn compress_frame_high_256kib_repetitive_is_fast_and_high_ratio() {
    let mut payload = Vec::with_capacity(256 * 1024);
    let mut idx = 0u32;
    while payload.len() < 256 * 1024 {
        let line = format!(
            "{{\"turn\":{:05},\"role\":\"user\",\"session\":\"sess-{:02}\",\"event\":\"memory_ingest\",\"status\":\"ok\",\"text\":\"Repeated structured context line for high compression benchmark.\"}}\n",
            idx,
            idx % 16
        );
        payload.extend_from_slice(line.as_bytes());
        idx += 1;
    }
    payload.truncate(256 * 1024);

    let _warm = compress_frame_high(&payload);
    let start = std::time::Instant::now();
    let compressed = compress_frame_high(&payload);
    let elapsed_ms = start.elapsed().as_millis();

    assert!(is_compact_frame(&compressed));
    assert!(
        payload.len() >= compressed.len() * 3,
        "expected >= 3x compression, got {} -> {}",
        payload.len(),
        compressed.len()
    );
    #[cfg(not(debug_assertions))]
    assert!(
        elapsed_ms < 10,
        "compress_frame_high on 256KiB repetitive text took {elapsed_ms}ms (limit < 10ms)"
    );
    #[cfg(debug_assertions)]
    let _ = elapsed_ms;
    let decoded = decompress_frame(&compressed).expect("256KiB roundtrip");
    assert_eq!(decoded.as_ref(), payload.as_slice());
}

#[test]
fn ncz2_magic_and_mixed_block_roundtrip_and_ratio() {
    let tricky = b"NCZ2\x00\x10\xffnot-actually-a-frame-just-raw-data-starting-with-ncz2-magic-and-long-enough-for-v2";
    let f_fast = compress_frame(tricky);
    let f_high = compress_frame_high(tricky);
    assert!(is_compact_frame(&f_fast));
    assert!(is_compact_frame(&f_high));
    assert_eq!(
        decompress_frame(&f_fast).expect("tricky fast").as_ref(),
        tricky.as_slice()
    );
    assert_eq!(
        decompress_frame(&f_high).expect("tricky high").as_ref(),
        tricky.as_slice()
    );

    let phrases = [
        "Hey, did you remember to book the mountain cabin in Colorado for next Thursday?",
        "Yes! I reserved Pine Ridge Lodge near Breckenridge for May 14 through May 18.",
        "Awesome, let's bring hiking boots, rain shells, and the portable espresso maker.",
        "I also checked the weather forecast and updated the shared calendar invite.",
        "Can we stop by the gear shop on Tuesday afternoon to pick up extra fuel canisters?",
        "Sure, I finish my standup meeting at 3:30 PM and can drive over right after.",
    ];
    let mut conv = Vec::with_capacity(512 * 1024);
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    for turn in 0..3200usize {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let p = phrases[(turn + ((rng >> 32) as usize)) % phrases.len()];
        let role = if turn % 2 == 0 { "user" } else { "assistant" };
        let line = format!(
            "{{\"id\":\"atm_{:08x}{:08x}\",\"sess\":\"sess_{:03}\",\"turn\":{},\"role\":\"{}\",\"ts\":{},\"text\":\"{} (ref #{})\"}}\n",
            (rng >> 32) as u32,
            turn as u32,
            turn / 24,
            turn,
            role,
            1_700_000_000_000i64 + (turn as i64) * 15_000,
            p,
            (rng >> 16) % 97
        );
        conv.extend_from_slice(line.as_bytes());
    }
    let c_high = compress_frame_high(&conv);
    let c_fast = compress_frame(&conv);
    assert!(c_high.starts_with(&COMPACT_FRAME_V2_MAGIC));
    assert!(c_fast.starts_with(&COMPACT_FRAME_V2_MAGIC));
    assert!(is_compact_frame(&c_high));
    assert!(is_encoded_blob(&c_high));
    println!(
        "[RATIO] conv raw={}B, ncz2_high={}B ({:.2}x), ncz2_fast={}B ({:.2}x)",
        conv.len(),
        c_high.len(),
        conv.len() as f64 / c_high.len() as f64,
        c_fast.len(),
        conv.len() as f64 / c_fast.len() as f64
    );
    assert!(conv.len() >= c_high.len() * 4);
    assert_eq!(
        decompress_frame(&c_high).expect("conv high").as_ref(),
        conv.as_slice()
    );
    assert_eq!(
        decompress_frame(&c_fast).expect("conv fast").as_ref(),
        conv.as_slice()
    );

    let mut mixed = Vec::with_capacity(220 * 1024);
    mixed.extend_from_slice(&vec![b'Z'; 40_000]);
    for i in 0..70_000usize {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
        mixed.push(((rng >> 56) as u8) ^ ((i & 1) as u8));
    }
    mixed.extend_from_slice(&conv[..110_000]);
    let cm_high = compress_frame_high(&mixed);
    let cm_fast = compress_frame(&mixed);
    assert_eq!(
        decompress_frame(&cm_high).expect("mixed high").as_ref(),
        mixed.as_slice()
    );
    assert_eq!(
        decompress_frame(&cm_fast).expect("mixed fast").as_ref(),
        mixed.as_slice()
    );

    let ncz1_single_huff = b"NCZ1\x03\x05\x00A";
    assert_eq!(
        decompress_frame(ncz1_single_huff)
            .expect("legacy ncz1 huff")
            .as_ref(),
        b"AAAAA"
    );
    let ncz1_raw = b"NCZ1\x00\x05hello";
    assert_eq!(
        decompress_frame(ncz1_raw)
            .expect("legacy ncz1 raw")
            .as_ref(),
        b"hello"
    );
}

#[test]
fn generational_scratch_deterministic_short_and_reused_parity() {
    use super::compact_codec_deflate::{DeflateScratch, compress_deflate_with};
    use super::{FAST_DEFLATE_CFG, HIGH_DEFLATE_CFG};

    let long_short =
        b"norma-starmap-short-string-deflate-regression-payload-0123456789abcdef-".repeat(8);
    let samples: [&[u8]; 4] = [
        b"short-64-byte-payload-alpha-beta-gamma-delta-epsilon-zeta-eta-0123456789",
        b"repeat-repeat-repeat-repeat-repeat-repeat-repeat-repeat-repeat-repeat-repeat-repeat-128",
        &[b'x'; 256],
        long_short.get(..512).unwrap_or(&long_short),
    ];
    let mut reused = DeflateScratch::new();
    for cfg in [FAST_DEFLATE_CFG, HIGH_DEFLATE_CFG] {
        for &sample in &samples {
            let mut fresh = DeflateScratch::new();
            let expected = compress_deflate_with(sample, &mut fresh, cfg)
                .expect("fresh compress must succeed");
            for _ in 0..8 {
                let actual = compress_deflate_with(sample, &mut reused, cfg)
                    .expect("reused compress must succeed");
                assert_eq!(actual, expected);
                let decoded = decompress_frame(&actual).expect("roundtrip must decode");
                assert_eq!(decoded, sample);
            }
        }
        reused.cur_gen = u32::MAX - 1;
        for &sample in &samples {
            let mut fresh = DeflateScratch::new();
            let expected = compress_deflate_with(sample, &mut fresh, cfg)
                .expect("fresh compress must succeed");
            let actual = compress_deflate_with(sample, &mut reused, cfg)
                .expect("wraparound compress must succeed");
            assert_eq!(actual, expected);
            let decoded = decompress_frame(&actual).expect("wraparound roundtrip must decode");
            assert_eq!(decoded, sample);
        }
    }
}
