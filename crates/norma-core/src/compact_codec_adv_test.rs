use super::*;

#[test]
fn leb128_boundary_and_overflow_vectors() {
    for &v in &[
        0u64,
        1,
        127,
        128,
        16_383,
        16_384,
        u64::from(u32::MAX),
        u64::MAX,
    ] {
        let mut buf = Vec::new();
        write_u64_leb128(&mut buf, v);
        let mut pos = 0;
        assert_eq!(read_u64_leb128(&buf, &mut pos), Some(v));
        assert_eq!(pos, buf.len());
    }

    let overflow_10th = [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02];
    let mut pos = 0;
    assert_eq!(read_u64_leb128(&overflow_10th, &mut pos), None);
    assert_eq!(pos, 0);

    let cont_10th = [
        0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00,
    ];
    pos = 0;
    assert_eq!(read_u64_leb128(&cont_10th, &mut pos), None);

    let truncated = [0x80, 0x80, 0x80];
    pos = 0;
    assert_eq!(read_u64_leb128(&truncated, &mut pos), None);

    let mut over_u32 = Vec::new();
    write_u64_leb128(&mut over_u32, u64::from(u32::MAX) + 1);
    pos = 0;
    assert_eq!(read_u32_leb128(&over_u32, &mut pos), None);
    assert_eq!(pos, 0);
}

#[test]
fn zigzag_boundary_roundtrip() {
    for &v in &[
        0i64,
        -1,
        1,
        -2,
        2,
        i64::MIN,
        i64::MAX,
        i64::MIN + 1,
        i64::MAX - 1,
    ] {
        assert_eq!(zigzag_decode_i64(zigzag_encode_i64(v)), v);
    }
}

#[test]
fn lz77_overlapping_rle_long_literals_and_long_distance_roundtrip() {
    let rle_single = vec![b'A'; 4_096];
    let comp = compress_frame(&rle_single);
    assert!(comp.len() < 128);
    assert_eq!(
        decompress_frame(&comp).expect("rle single").as_ref(),
        rle_single.as_slice()
    );

    let mut rle_periodic = Vec::with_capacity(3_000);
    for _ in 0..1_000 {
        rle_periodic.extend_from_slice(b"XYZ");
    }
    let comp_p = compress_frame(&rle_periodic);
    assert_eq!(
        decompress_frame(&comp_p).expect("rle periodic").as_ref(),
        rle_periodic.as_slice()
    );

    let mut long_dist = Vec::with_capacity(6_000);
    long_dist.extend_from_slice(b"UNIQUE_ANCHOR_PATTERN_0123456789_ABCDEF");
    for i in 0..3_000usize {
        long_dist.push(((i.wrapping_mul(131)) ^ (i >> 3)) as u8);
    }
    long_dist.extend_from_slice(b"UNIQUE_ANCHOR_PATTERN_0123456789_ABCDEF");
    let comp_ld = compress_frame(&long_dist);
    assert_eq!(
        decompress_frame(&comp_ld).expect("long dist").as_ref(),
        long_dist.as_slice()
    );
}

#[test]
fn decompress_frame_rejects_malformed_and_oom_frames() {
    assert!(decompress_frame(b"NCZ1").is_err());
    assert!(decompress_frame(b"NCZ1\x02\x00").is_err());

    let mut oom = Vec::from(COMPACT_FRAME_MAGIC);
    oom.push(0x01);
    write_u64_leb128(&mut oom, (MAX_DECOMPRESS_BYTES as u64) + 1);
    assert!(decompress_frame(&oom).is_err());

    let mut raw_mismatch = Vec::from(COMPACT_FRAME_MAGIC);
    raw_mismatch.push(0x00);
    write_u64_leb128(&mut raw_mismatch, 5);
    raw_mismatch.extend_from_slice(b"abc");
    assert!(decompress_frame(&raw_mismatch).is_err());

    let mut bad_dist = Vec::from(COMPACT_FRAME_MAGIC);
    bad_dist.push(0x01);
    write_u64_leb128(&mut bad_dist, 10);
    bad_dist.push(0x00);
    bad_dist.push(b'x');
    bad_dist.push(0x80);
    bad_dist.push(0x05);
    assert!(decompress_frame(&bad_dist).is_err());

    let mut short_out = Vec::from(COMPACT_FRAME_MAGIC);
    short_out.push(0x01);
    write_u64_leb128(&mut short_out, 10);
    short_out.push(0x02);
    short_out.extend_from_slice(b"abc");
    assert!(decompress_frame(&short_out).is_err());

    let mut over_out = Vec::from(COMPACT_FRAME_MAGIC);
    over_out.push(0x01);
    write_u64_leb128(&mut over_out, 2);
    over_out.push(0x02);
    over_out.extend_from_slice(b"abc");
    assert!(decompress_frame(&over_out).is_err());
}

#[test]
fn cas_manifest_rejects_oversized_truncated_and_mismatched() {
    assert_eq!(
        decode_cas_manifest(b"plain bytes").expect("non-manifest"),
        None
    );

    let mut over_max = Vec::from(CAS_MANIFEST_MAGIC);
    write_u64_leb128(&mut over_max, (MAX_DECOMPRESS_BYTES as u64) + 1);
    write_u64_leb128(&mut over_max, 0);
    assert!(decode_cas_manifest(&over_max).is_err());

    let mut count_bomb = Vec::from(CAS_MANIFEST_MAGIC);
    write_u64_leb128(&mut count_bomb, 100);
    write_u64_leb128(&mut count_bomb, 999_999);
    assert!(decode_cas_manifest(&count_bomb).is_err());

    let valid = encode_cas_manifest(10, &[([0x55u8; 32], 10)]);
    let mut trailing = valid.clone();
    trailing.push(0x00);
    assert!(decode_cas_manifest(&trailing).is_err());

    let sum_mismatch = encode_cas_manifest(11, &[([0x55u8; 32], 10)]);
    assert!(decode_cas_manifest(&sum_mismatch).is_err());

    assert!(decode_cas_manifest(&valid[..valid.len() - 5]).is_err());
}

#[test]
fn fastcdc_boundaries_and_lossless_coverage() {
    assert!(chunk_fastcdc(&[]).is_empty());

    let small = vec![0x42u8; FASTCDC_MIN_CHUNK - 1];
    let c_small = chunk_fastcdc(&small);
    assert_eq!(c_small.len(), 1);
    assert_eq!(c_small[0].len, small.len());

    let mut large = vec![0u8; FASTCDC_MAX_CHUNK * 3 + 517];
    for (idx, b) in large.iter_mut().enumerate() {
        *b = ((idx.wrapping_mul(37)) ^ (idx >> 5)) as u8;
    }
    let c1 = chunk_fastcdc(&large);
    let c2 = chunk_fastcdc(&large);
    assert_eq!(c1, c2);
    let mut covered = 0usize;
    for (idx, ch) in c1.iter().enumerate() {
        assert_eq!(ch.offset, covered);
        assert!(ch.len >= 1 && ch.len <= FASTCDC_MAX_CHUNK);
        if idx + 1 < c1.len() {
            assert!(ch.len >= FASTCDC_MIN_CHUNK);
        }
        covered += ch.len;
    }
    assert_eq!(covered, large.len());
}

#[test]
fn ncz2_adversarial_malformed_and_truncated_frames_fail_closed() {
    assert!(decompress_frame(b"NCZ2").is_err());
    assert!(decompress_frame(b"NCZ2\x00").is_err());
    assert!(decompress_frame(b"NCZ2\x01\x00").is_err());

    let mut oom = Vec::from(COMPACT_FRAME_V2_MAGIC);
    oom.push(0x00);
    write_u64_leb128(&mut oom, (MAX_DECOMPRESS_BYTES as u64) + 1);
    assert!(decompress_frame(&oom).is_err());

    let mut bad_btype = Vec::from(COMPACT_FRAME_V2_MAGIC);
    bad_btype.push(0x00);
    write_u64_leb128(&mut bad_btype, 4);
    bad_btype.push(0b0000_0111);
    assert!(decompress_frame(&bad_btype).is_err());

    let mut bad_stored_pad = Vec::from(COMPACT_FRAME_V2_MAGIC);
    bad_stored_pad.push(0x00);
    write_u64_leb128(&mut bad_stored_pad, 2);
    bad_stored_pad.push(0b1111_1001);
    bad_stored_pad.extend_from_slice(&2u16.to_le_bytes());
    bad_stored_pad.extend_from_slice(b"hi");
    assert!(decompress_frame(&bad_stored_pad).is_err());

    let mut sample = Vec::new();
    for i in 0..200u32 {
        sample
            .extend_from_slice(format!("entry_{:03}:alpha_beta_gamma_delta\n", i % 17).as_bytes());
    }
    let valid = compress_frame_high(&sample);
    assert!(valid.starts_with(&COMPACT_FRAME_V2_MAGIC));

    for cut in 4..valid.len() {
        assert!(
            decompress_frame(&valid[..cut]).is_err(),
            "truncated ncz2 prefix len {cut} must fail"
        );
    }

    let mut trailing = valid.clone();
    trailing.push(0x00);
    assert!(decompress_frame(&trailing).is_err());

    let mut trailing_nonzero = valid.clone();
    trailing_nonzero.push(0xFF);
    assert!(decompress_frame(&trailing_nonzero).is_err());

    let mut bad_header = valid.clone();
    bad_header[5] ^= 0x01;
    assert!(decompress_frame(&bad_header).is_err());
}

#[test]
fn ncz2_deterministic_sizes_entropies_and_fibonacci_depth_roundtrip() {
    let sizes = [
        0usize, 1, 2, 3, 4, 15, 63, 64, 65, 127, 256, 511, 512, 1024, 4096, 32_768, 65_535, 65_536,
        70_000,
    ];
    let mut rng = 0x517C_C1B7_2722_0A95u64;
    for &sz in &sizes {
        let zeros = vec![0u8; sz];
        let z_hi = compress_frame_high(&zeros);
        let z_fa = compress_frame(&zeros);
        assert_eq!(
            decompress_frame(&z_hi).expect("zeros high").as_ref(),
            zeros.as_slice()
        );
        assert_eq!(
            decompress_frame(&z_fa).expect("zeros fast").as_ref(),
            zeros.as_slice()
        );

        let periodic: Vec<u8> = (0..sz).map(|i| b"ABC"[i % 3]).collect();
        let p_hi = compress_frame_high(&periodic);
        let p_fa = compress_frame(&periodic);
        assert_eq!(
            decompress_frame(&p_hi).expect("per high").as_ref(),
            periodic.as_slice()
        );
        assert_eq!(
            decompress_frame(&p_fa).expect("per fast").as_ref(),
            periodic.as_slice()
        );

        let mut random = Vec::with_capacity(sz);
        for _ in 0..sz {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            random.push((rng >> 56) as u8);
        }
        let r_hi = compress_frame_high(&random);
        let r_fa = compress_frame(&random);
        assert!(r_hi.len() <= sz + 32);
        assert!(r_fa.len() <= sz + 32);
        assert_eq!(
            decompress_frame(&r_hi).expect("rand high").as_ref(),
            random.as_slice()
        );
        assert_eq!(
            decompress_frame(&r_fa).expect("rand fast").as_ref(),
            random.as_slice()
        );
    }

    let mut fib_skew = Vec::new();
    let mut a = 1usize;
    let mut b = 1usize;
    for sym in 0u8..22u8 {
        let count = a.min(18_000);
        fib_skew.extend(std::iter::repeat_n(sym, count));
        let next = a.saturating_add(b);
        a = b;
        b = next;
    }
    for i in 0..fib_skew.len() {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
        let j = (rng as usize) % fib_skew.len();
        fib_skew.swap(i, j);
    }
    let f_hi = compress_frame_high(&fib_skew);
    let f_fa = compress_frame(&fib_skew);
    assert_eq!(
        decompress_frame(&f_hi).expect("fib skew high").as_ref(),
        fib_skew.as_slice()
    );
    assert_eq!(
        decompress_frame(&f_fa).expect("fib skew fast").as_ref(),
        fib_skew.as_slice()
    );
}
