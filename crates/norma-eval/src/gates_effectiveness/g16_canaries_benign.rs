use crate::harness::DeterministicRng;

pub(super) fn build_benign_technical_samples(rng: &mut DeterministicRng) -> Vec<String> {
    let mut out = Vec::with_capacity(1_050);

    let fixed = [
        "git@github.com:example/norma.git",
        "git@gitlab.com:ops-team/infra-config.git",
        "127.0.0.1:19420",
        "127.0.0.1:19011",
        "127.0.0.1:9307",
        "198.51.100.42:9446",
        "/srv/norma/crates/norma-core/src/redact.rs",
        "/srv/norma/crates/norma-store/src/snapshot.rs",
        "unsafe_code = \"forbid\"",
        "clippy::unwrap_used = \"deny\"",
        "海镜台节点运行确定性内存内核，支持双语分词与零信任脱敏",
        "Cove 7 Iris (cove-7-iris) 用于多波段测量",
        "Reef Max 3.2 (reef-max-3-2) 支持低温曝光",
        "timestamp_us=1733278492123456",
        "timestamp_ns=1733278492123456789",
        "NORMA_DATA_DIR=/var/lib/norma",
        "DEFAULT_PREFIX_RATIO_MILLI=350",
        "token_len=96 budget_tokens=1500",
        "password=<REDACTED_BY_ENV>",
        "api_key=${OPENAI_API_KEY}",
    ];
    for s in fixed {
        out.push(s.to_string());
    }

    for _ in 0..250 {
        out.push(format!("b3:{}", rng.hex(64)));
    }

    for i in 0..250 {
        out.push(format!("commit {} merged branch feat/v{i}", rng.hex(40)));
    }

    for i in 0..150 {
        out.push(format!("atom_id={} rev={i}", norma_core::id::mint_ulid()));
    }

    for i in 0..150 {
        out.push(format!("/srv/norma/crates/norma-store/src/mod_{i:03}.rs"));
    }

    for i in 0..100u64 {
        if i % 2 == 0 {
            out.push(format!("ts_us={}", 1_733_000_000_000_000 + i * 1_337));
        } else {
            out.push(format!("ts_ns={}", 1_733_000_000_000_000_000 + i * 9_973));
        }
    }

    for i in 0..100 {
        out.push(format!(
            "节点 ops-edge-{i:02} 监听 10.42.{}.{}:{} 执行确定性编译与快照校验",
            1 + (i % 10),
            10 + (i % 200),
            19_000 + i
        ));
    }

    out
}
