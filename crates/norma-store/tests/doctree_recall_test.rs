use norma_core::{ScopeKey, WitnessKind, hex::encode as hex_encode};
use norma_ingest::{CitationClaimInput, DocFormat, DocNodeKind, verify_citations};
use norma_store::folding_store::{DocTreeIngestRequest, LosslessMicroAtomRequest};
use norma_store::recall::CompileRequest;
use norma_store::{NormaStore, StoreConfig, TempDirGuard};

fn build_minimal_multipage_pdf(pages: &[(&str, &str)]) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets: Vec<usize> = vec![0];
    let page_count = pages.len();
    let first_page_obj = 3usize;
    let first_stream_obj = first_page_obj + page_count;
    let font_obj = first_stream_obj + page_count;

    let mut push_obj = |id: usize, body: &[u8]| {
        while offsets.len() <= id {
            offsets.push(0);
        }
        offsets[id] = pdf.len();
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    push_obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", first_page_obj + i))
        .collect();
    push_obj(
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        )
        .as_bytes(),
    );

    for i in 0..page_count {
        let p_id = first_page_obj + i;
        let s_id = first_stream_obj + i;
        push_obj(
            p_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font_obj} 0 R >> >> /Contents {s_id} 0 R >>"
            )
            .as_bytes(),
        );
    }

    for (i, (heading, body)) in pages.iter().enumerate() {
        let s_id = first_stream_obj + i;
        let esc = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)")
        };
        let stream = format!(
            "BT /F1 18 Tf 72 720 Td ({}) Tj /F1 11 Tf 0 -24 Td ({}) Tj ET",
            esc(heading),
            esc(body)
        );
        push_obj(
            s_id,
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                stream.len(),
                stream
            )
            .as_bytes(),
        );
    }

    push_obj(
        font_obj,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    );

    let xref_pos = pdf.len();
    let total_objs = font_obj + 1;
    pdf.extend_from_slice(format!("xref\n0 {total_objs}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().take(total_objs).skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n")
            .as_bytes(),
    );
    pdf
}

fn extract_cited_nodes(compiled_text: &str) -> Vec<(u32, u32, u32, String)> {
    let mut out = Vec::new();
    for line in compiled_text.lines() {
        let Some(tag_pos) = line.find("[DT:") else {
            continue;
        };
        let rest = &line[tag_pos + 4..];
        let Some(hash_pos) = rest.find('#') else {
            continue;
        };
        let after_hash = &rest[hash_pos + 1..];
        let id_digits: String = after_hash
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let Ok(node_id) = id_digits.parse::<u32>() else {
            continue;
        };
        if node_id == 0 {
            continue;
        }
        let Some(span_pos) = rest.find("span=") else {
            continue;
        };
        let span_tail = &rest[span_pos + 5..];
        let span_tok = span_tail.split_whitespace().next().unwrap_or("");
        let Some((bs_s, be_s)) = span_tok.split_once("..") else {
            continue;
        };
        let (Ok(bs), Ok(be)) = (bs_s.parse::<u32>(), be_s.parse::<u32>()) else {
            continue;
        };
        let Some(h_pos) = rest.find(" h=") else {
            continue;
        };
        let h_tok = rest[h_pos + 3..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_owned();
        if !out.iter().any(|(id, _, _, _)| *id == node_id) {
            out.push((node_id, bs, be, h_tok));
        }
    }
    out
}

fn build_messy_bilingual_long_doc() -> String {
    let noise_en = "Operational baseline notes: all production clusters emit structured telemetry, periodic checksum audits, rolling canary probes, and multi-tenant isolation metrics across standard staging and production environments without fixed templates. ";
    let noise_zh = "日常运行说明：各区域集群均持续上报指标、执行周期校验、灰度探针与多租户隔离巡检，文档由多轮讨论拼接而成且无固定模板。";
    let pad = format!("{noise_zh}{noise_en}{noise_zh}{noise_en}\n");

    let mut doc = String::with_capacity(32_000);
    doc.push_str("内部系统架构与运维备忘录（杂乱合集 · 0 固定模板）\n\n");

    let chapters: &[(&str, &str, &str, &str, &str)] = &[
        (
            "第一章 边缘网关与限流策略",
            "1.1 令牌桶突发配额",
            "边缘网关对匿名客户端启用双层令牌桶，突发配额严格锁定 1850 req/s，熔断冷却窗口为 37s，超限统一返回 HTTP 429 并写入 edge_throttle_v3 审计流。",
            "1.2 TLS 会话票据轮换",
            "边缘节点每 6 小时自动轮换 TLS 1.3 Session Ticket 密钥，禁止跨区共享明文票据种子。",
        ),
        (
            "第二章 分布式存储与冷热分层",
            "2.1 热层 NVMe 压缩阈值",
            "热层 NVMe 分区在磁盘使用率触及 78% 时触发后台 Zstd-6 压缩，单分片体积上限为 640 MiB，写放大系数需控制在 1.42 以内。",
            "2.2 冷层对象归档生命周期",
            "超过 90 天无访问的冷块自动迁移至只读归档桶，解冻 SLA 承诺不超过 12 分钟。",
        ),
        (
            "Part 3 Multi-Region Failover & DR",
            "3.1 Osaka Standby Cutover Budget",
            "Osaka cold-standby region enforces deterministic cutover with RTO <= 42s and RPO <= 4s, backed by quorum witness node osaka-wit-09 and reserved egress cap $6,850/month.",
            "3.2 Split-Brain Fencing Token",
            "Every leader lease carries a strictly monotonic 64-bit fencing epoch; stale writers with lower epochs are rejected at the storage barrier.",
        ),
        (
            "第四章 计费账本与配额清算",
            "4.1 预付费信用扣减规则",
            "企业租户预付费账本采用双式记账，单日透支保护红线为 ¥14,200，触发后仅允许只读查询并向 billing_alert_p0 通道发送告警。",
            "4.2 发票对账幂等键",
            "月度发票导出使用 ledger_cycle_id + tenant_uid 复合幂等键，重复重试 100% 返回同一校验摘要。",
        ),
        (
            "Part 5 Retrieval Kernel & Token Budgeting",
            "5.1 Skeleton-First Context Packing",
            "Under tight <= 1200 token budgets, DocTree recall localizes chapter skeletons before expanding at most 2 high-overlap leaves per section, preventing flat sibling flooding across unrelated chapters.",
            "5.2 Prefix Cache Stability",
            "Stable prefix blocks are pinned by epoch_base_seq so repeated queries in the same session preserve KV cache hit rate >= 96.4%.",
        ),
        (
            "第六章 密钥托管与脱敏红线",
            "6.1 运行态凭据零落盘",
            "所有上游 API 凭据仅驻留受限内存页，严禁打印至 stderr 或写入 SQLite/NativeDb，红线扫描器覆盖 19 类静态密钥前缀与熵值特征。",
            "6.2 审计日志脱敏掩码",
            "外发审计流对手机号与内网 IP 强制执行不可逆哈希截断，保留前 6 位十六进制指纹用于排障关联。",
        ),
        (
            "Part 7 Telemetry Pipeline & Sampling",
            "7.1 Tail-Based Error Retention",
            "Trace collector applies 100% tail-based retention for any span exceeding 480ms latency or carrying status code >= 500, while normal 2xx traffic is sampled at 2.5%.",
            "7.2 Ring Buffer Drop Policy",
            "When downstream ingest saturates, producer ring buffers drop lowest-priority debug spans first and increment metric drop_debug_total.",
        ),
        (
            "第八章 灰度发布与自动回滚",
            "8.1 金丝雀指标门禁",
            "灰度批次按 5% -> 25% -> 100% 递进，若 5xx 错误率超过 0.35% 或 P99 延迟较基线劣化超过 18ms，发布编排器在 15 秒内自动触发零人工回滚。",
            "8.2 数据库 Schema 兼容期",
            "所有表结构变更须遵循 expand-contract 两阶段兼容，旧版本读路径保留至少 14 天双读窗口。",
        ),
        (
            "第九章 离线批处理与背压控制",
            "9.1 夜间压缩作业并发上限",
            "夜间离线压缩任务锁定最大并发 6 worker，单进程 RSS 硬上限 3.2 GiB，避免与在线查询争抢页缓存。",
            "9.2 死信队列重试退避",
            "消费失败消息进入指数退避队列，最大重试 7 次后转入 dlq_manual_review 并保留原始载荷哈希。",
        ),
        (
            "【附录：硬件巡检与固件基线】",
            "10.1 NVMe SMART 健康阈值",
            "任意节点 NVMe 介质磨损率达到 82% 或 media_errors > 3 时立即标记 cordon_hw_replace 并摘除写入流量。",
            "10.2 内核参数基线",
            "宿主机统一锁定 vm.swappiness=1 与 net.core.somaxconn=4096，禁止未经变更单私自调优。",
        ),
    ];

    for (sec, sub1, body1, sub2, body2) in chapters {
        doc.push_str(sec);
        doc.push('\n');
        doc.push_str(&pad);
        doc.push_str(&pad);
        doc.push('\n');
        doc.push_str(sub1);
        doc.push('\n');
        doc.push_str(&pad);
        doc.push_str(&pad);
        doc.push_str(body1);
        doc.push('\n');
        doc.push_str(&pad);
        doc.push('\n');
        doc.push_str(sub2);
        doc.push('\n');
        doc.push_str(&pad);
        doc.push_str(body2);
        doc.push('\n');
        doc.push_str(&pad);
        doc.push('\n');
    }
    doc
}

fn make_compile_req(space_id: &str, session_id: &str, query: &str, budget: u32) -> CompileRequest {
    let mut req = CompileRequest::new(space_id);
    req.session_id = session_id.to_owned();
    req.query = query.to_owned();
    req.budget_tokens = budget;
    req
}

#[test]
fn doctree_pdf_markdown_code_ingest_and_skeleton_first_recall() {
    let dir = TempDirGuard::new("norma-doctree-formats").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");

    let pdf_bytes = build_minimal_multipage_pdf(&[
        (
            "Chapter 1 Quantum Storage Overview",
            "Quantum storage keeps slab alignment at 64 bytes with zero-copy mmap readers.",
        ),
        (
            "Chapter 2 Quorum Failover Policy",
            "Quorum failover switches to standby region within 33 seconds under $5100 budget.",
        ),
    ]);
    let pdf_resp = store
        .ingest_doctree_document(DocTreeIngestRequest {
            space_id: "sp_pdf".into(),
            doc_id: Some("doc:pdf_spec".into()),
            title: "storage_failover.pdf".into(),
            format: Some(DocFormat::Pdf),
            bytes: pdf_bytes,
            scope: ScopeKey::global(),
            witness_kind: WitnessKind::ToolReceipt,
            actor_harness: "test".into(),
            actor_agent: "doctree".into(),
            session_id: "s_pdf".into(),
            now_ms: Some(1_760_000_000_000),
        })
        .expect("ingest pdf doctree");
    assert!(!pdf_resp.root_atom_id.is_empty());
    assert!(!pdf_resp.leaf_atom_ids.is_empty());
    assert!(pdf_resp.edge_count >= 2);
    let pdf_comp = store
        .compile(make_compile_req(
            "sp_pdf",
            "s_pdf",
            "Quorum failover standby region 33 seconds $5100 budget",
            1_200,
        ))
        .expect("compile pdf recall");
    assert!(pdf_comp.tokens_used <= 1_200);
    assert!(
        pdf_comp.full_text.contains("33 seconds") || pdf_comp.full_text.contains("$5100"),
        "expected pdf leaf evidence in compiled context: {}",
        pdf_comp.full_text
    );

    let md = concat!(
        "# Norma Kernel Design\n\n",
        "## Storage Engine\n\n",
        "### WAL Durability\n\n",
        "WAL commits flush with fsync every 16ms and verify blake3 frame checksums.\n\n",
        "## Network Protocol\n\n",
        "### Streamable HTTP Sidecar\n\n",
        "Sidecar binds strictly to 127.0.0.1:19420 with 128 max concurrent streams.\n",
    );
    let md_resp = store
        .ingest_doctree_document(DocTreeIngestRequest {
            space_id: "sp_md".into(),
            doc_id: Some("doc:md_spec".into()),
            title: "kernel_design.md".into(),
            format: Some(DocFormat::Markdown),
            bytes: md.as_bytes().to_vec(),
            scope: ScopeKey::global(),
            witness_kind: WitnessKind::ToolReceipt,
            actor_harness: "test".into(),
            actor_agent: "doctree".into(),
            session_id: "s_md".into(),
            now_ms: Some(1_760_000_000_000),
        })
        .expect("ingest md doctree");
    assert!(md_resp.skeleton_atom_ids.len() >= 4);
    assert!(md_resp.leaf_atom_ids.len() >= 2);
    assert!(md_resp.edge_count >= 6);
    let md_comp = store
        .compile(make_compile_req(
            "sp_md",
            "s_md",
            "Streamable HTTP Sidecar max concurrent streams 19420",
            1_200,
        ))
        .expect("compile md recall");
    assert!(md_comp.tokens_used <= 1_200);
    assert!(md_comp.full_text.contains("[DT:sub#"));
    assert!(md_comp.full_text.contains("[DT:leaf#"));
    assert!(md_comp.full_text.contains("128 max concurrent streams"));

    let rust_code = concat!(
        "pub mod scheduler {\n",
        "    pub struct FairQueue {\n",
        "        pub max_depth: usize,\n",
        "    }\n",
        "    impl FairQueue {\n",
        "        pub fn enqueue_bounded(&mut self, prio: u8) -> bool {\n",
        "            let limit = self.max_depth.min(2048);\n",
        "            prio > 0 && limit > 0\n",
        "        }\n",
        "    }\n",
        "}\n",
        "pub mod billing {\n",
        "    pub fn compute_overage_cents(tokens: u64) -> u64 {\n",
        "        tokens.saturating_mul(7)\n",
        "    }\n",
        "}\n",
    );
    let code_resp = store
        .ingest_doctree_document(DocTreeIngestRequest {
            space_id: "sp_code".into(),
            doc_id: Some("doc:code_rs".into()),
            title: "scheduler.rs".into(),
            format: Some(DocFormat::CodeRust),
            bytes: rust_code.as_bytes().to_vec(),
            scope: ScopeKey::global(),
            witness_kind: WitnessKind::ToolReceipt,
            actor_harness: "test".into(),
            actor_agent: "doctree".into(),
            session_id: "s_code".into(),
            now_ms: Some(1_760_000_000_000),
        })
        .expect("ingest rust doctree");
    assert!(!code_resp.leaf_atom_ids.is_empty());
    assert!(code_resp.edge_count >= 2);
    let code_comp = store
        .compile(make_compile_req(
            "sp_code",
            "s_code",
            "enqueue_bounded FairQueue max_depth 2048",
            1_200,
        ))
        .expect("compile rust recall");
    assert!(code_comp.tokens_used <= 1_200);
    assert!(code_comp.full_text.contains("enqueue_bounded"));
    assert!(code_comp.full_text.contains("2048"));
}

#[test]
fn doctree_bilingual_messy_long_doc_beats_flat_baseline_under_1200_tokens() {
    let dir = TempDirGuard::new("norma-doctree-bench").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    let long_doc = build_messy_bilingual_long_doc();
    assert!(long_doc.len() > 15_000, "expected long doc > 15KB");

    let dt_resp = store
        .ingest_doctree_document(DocTreeIngestRequest {
            space_id: "sp_doctree".into(),
            doc_id: Some("doc:bilingual_ops".into()),
            title: "bilingual_ops_memo.txt".into(),
            format: Some(DocFormat::PlainText),
            bytes: long_doc.as_bytes().to_vec(),
            scope: ScopeKey::global(),
            witness_kind: WitnessKind::ToolReceipt,
            actor_harness: "bench".into(),
            actor_agent: "doctree".into(),
            session_id: "s_dt".into(),
            now_ms: Some(1_760_000_000_000),
        })
        .expect("ingest doctree");

    let sec_cnt = dt_resp
        .doc
        .nodes
        .iter()
        .filter(|n| n.kind == DocNodeKind::Section)
        .count();
    let sub_cnt = dt_resp
        .doc
        .nodes
        .iter()
        .filter(|n| n.kind == DocNodeKind::SubSection)
        .count();
    assert!(sec_cnt >= 10, "expected >=10 sections, got {sec_cnt}");
    assert!(sub_cnt >= 20, "expected >=20 subsections, got {sub_cnt}");

    store
        .assert_lossless_micro_atoms(LosslessMicroAtomRequest {
            space_id: "sp_flat".into(),
            subject: "doc:bilingual_ops".into(),
            slot_prefix: "chunk".into(),
            scope: ScopeKey::global(),
            content: long_doc.clone(),
            witness_kind: WitnessKind::ToolReceipt,
            actor_harness: "bench".into(),
            actor_agent: "flat".into(),
            session_id: "s_flat".into(),
            now_ms: Some(1_760_000_000_000),
        })
        .expect("ingest flat baseline");

    let queries: &[(&str, &str, &str, &str)] = &[
        (
            "边缘网关令牌桶突发配额和熔断冷却窗口是多少？",
            "第一章 边缘网关与限流策略",
            "1.1 令牌桶突发配额",
            "1850",
        ),
        (
            "热层 NVMe 触发 Zstd-6 压缩的磁盘阈值与写放大上限？",
            "第二章 分布式存储与冷热分层",
            "2.1 热层 NVMe 压缩阈值",
            "78%",
        ),
        (
            "Osaka cold-standby RTO RPO and monthly egress cap?",
            "Part 3 Multi-Region Failover & DR",
            "3.1 Osaka Standby Cutover Budget",
            "$6,850",
        ),
        (
            "企业租户预付费账本单日透支保护红线是多少？",
            "第四章 计费账本与配额清算",
            "4.1 预付费信用扣减规则",
            "14,200",
        ),
        (
            "How does DocTree pack skeletons and leaves under 1200 token budget?",
            "Part 5 Retrieval Kernel & Token Budgeting",
            "5.1 Skeleton-First Context Packing",
            "1200",
        ),
        (
            "运行态凭据红线扫描器覆盖几类静态密钥前缀？",
            "第六章 密钥托管与脱敏红线",
            "6.1 运行态凭据零落盘",
            "19",
        ),
        (
            "Trace collector tail-based retention latency threshold and 2xx sampling rate?",
            "Part 7 Telemetry Pipeline & Sampling",
            "7.1 Tail-Based Error Retention",
            "480ms",
        ),
        (
            "金丝雀灰度发布自动触发回滚的 5xx 阈值与 P99 劣化上限？",
            "第八章 灰度发布与自动回滚",
            "8.1 金丝雀指标门禁",
            "0.35%",
        ),
        (
            "夜间离线压缩作业最大并发 worker 与 RSS 硬上限是多少？",
            "第九章 离线批处理与背压控制",
            "9.1 夜间压缩作业并发上限",
            "3.2 GiB",
        ),
        (
            "NVMe SMART 介质磨损率达到多少触发 cordon_hw_replace？",
            "附录：硬件巡检与固件基线",
            "10.1 NVMe SMART 健康阈值",
            "82%",
        ),
    ];

    let mut dt_chapter_hits = 0usize;
    let mut dt_verified_hits = 0usize;
    let mut flat_chapter_hits = 0usize;
    let mut flat_verified_hits = 0usize;

    for (q, expected_sec, expected_sub, expected_fact) in queries {
        let dt_comp = store
            .compile(make_compile_req("sp_doctree", "s_dt", q, 1_200))
            .expect("compile doctree");
        assert!(
            dt_comp.tokens_used <= 1_200,
            "DocTree compile exceeded 1200 tokens: {}",
            dt_comp.tokens_used
        );

        let dt_has_chapter = dt_comp.full_text.contains(expected_sec)
            && dt_comp.full_text.contains(expected_sub)
            && dt_comp.full_text.contains(expected_fact);
        if dt_has_chapter {
            dt_chapter_hits += 1;
        }

        let cited = extract_cited_nodes(&dt_comp.full_text);
        let target_node = dt_resp
            .doc
            .nodes
            .iter()
            .find(|n| n.heading.contains(expected_sub))
            .expect("target node in parsed doc");
        if let Some(&(nid, bs, be, ref h16)) = cited
            .iter()
            .find(|(id, _, _, _)| *id == target_node.node_id)
        {
            let full_hash = hex_encode(&target_node.node_hash);
            assert!(full_hash.starts_with(h16.as_str()));
            let slice = store
                .get_blob_slice(
                    &dt_resp.blob_id,
                    bs as usize,
                    (be.saturating_sub(bs)) as usize,
                )
                .expect("deref cited span");
            let deref_spans = vec![(
                slice.byte_offset as u32,
                (slice.byte_offset + slice.byte_len) as u32,
            )];
            let claim = CitationClaimInput {
                claim_text: format!("{expected_sub} {expected_fact}"),
                cited_node_id: nid,
                cited_span_hash: Some(full_hash),
                cited_byte_range: Some((bs, be)),
                cited_page: None,
            };
            let rep = verify_citations(&dt_resp.doc, &deref_spans, true, &[claim]);
            if rep.all_verified {
                dt_verified_hits += 1;
            }
        }

        let flat_comp = store
            .compile(make_compile_req("sp_flat", "s_flat", q, 1_200))
            .expect("compile flat");
        assert!(flat_comp.tokens_used <= 1_200);
        if flat_comp.full_text.contains(expected_sec)
            && flat_comp.full_text.contains(expected_sub)
            && flat_comp.full_text.contains(expected_fact)
        {
            flat_chapter_hits += 1;
        }
        if !extract_cited_nodes(&flat_comp.full_text).is_empty() {
            flat_verified_hits += 1;
        }
    }

    eprintln!(
        "DOCTREE_BENCH(<=1200tok): chapter_loc={dt_chapter_hits}/{} vs flat={flat_chapter_hits}/{}; strict_citation_verify={dt_verified_hits}/{} vs flat={flat_verified_hits}/{}",
        queries.len(),
        queries.len(),
        queries.len(),
        queries.len(),
    );

    assert!(
        dt_chapter_hits >= 9,
        "DocTree chapter localization accuracy too low: {dt_chapter_hits}/{} (flat={flat_chapter_hits}/{})",
        queries.len(),
        queries.len(),
    );
    assert!(
        dt_chapter_hits > flat_chapter_hits,
        "DocTree chapter localization ({dt_chapter_hits}) must beat flat baseline ({flat_chapter_hits})"
    );
    assert!(
        dt_verified_hits >= 9,
        "DocTree strict citation verifiability too low: {dt_verified_hits}/{}",
        queries.len()
    );
    assert!(
        dt_verified_hits > flat_verified_hits,
        "DocTree strict citation verifiability ({dt_verified_hits}) must beat flat baseline ({flat_verified_hits})"
    );
}

#[test]
fn assert_batch_auto_chunks_losslessly_and_mounts_doctree_with_zero_tail_loss() {
    use norma_core::{AtomKind, AtomValue, Cardinality, MAX_ATOM_TOKENS};
    use norma_store::bulk::{BulkAtomInput, BulkIngestItem};

    let dir = TempDirGuard::new("norma-adaptive-batch").expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");

    let mut unstructured = String::new();
    for i in 0..45 {
        unstructured.push_str(&format!(
            "Observation {i}: telemetry pipeline verified deterministic shard checksum across sector_{i}. "
        ));
    }
    unstructured.push_str("FINAL_TAIL_LABEL: CLASS_ORBITAL_9941");

    let structured = build_messy_bilingual_long_doc();

    let mut item_plain = BulkAtomInput::new(
        "sp_adapt_plain",
        ScopeKey::global(),
        AtomKind::State {
            subject: "session:long:user".into(),
            slot: "turn_1_1".into(),
            cardinality: Cardinality::Set,
            value: AtomValue::Literal(unstructured),
        },
        WitnessKind::ToolReceipt,
    );
    item_plain.session_id = "s_plain".into();

    let mut item_doc = BulkAtomInput::new(
        "sp_adapt_doc",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:ops_memo".into(),
            slot: "full_text".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(structured),
        },
        WitnessKind::ToolReceipt,
    );
    item_doc.session_id = "s_doc".into();

    let rep = store
        .assert_batch(vec![
            BulkIngestItem::Atom(Box::new(item_plain)),
            BulkIngestItem::Atom(Box::new(item_doc)),
        ])
        .expect("adaptive assert_batch must never fail token ceiling");
    assert!(rep.atoms_inserted >= 8);
    assert!(rep.blobs_inserted >= 2);

    let mut plain_req =
        norma_store::RecallRequest::new("sp_adapt_plain", "FINAL_TAIL_LABEL CLASS_ORBITAL_9941");
    plain_req.limit = 64;
    let plain_hits = store.recall(&plain_req).expect("recall plain atoms");
    assert!(!plain_hits.hits.is_empty());
    assert!(
        plain_hits
            .hits
            .iter()
            .all(|h| h.atom.token_len <= MAX_ATOM_TOKENS),
        "all adaptive chunks must stay <= MAX_ATOM_TOKENS"
    );
    let tail_preserved = plain_hits.hits.iter().any(|h| match &h.atom.kind {
        AtomKind::State {
            value: AtomValue::Literal(v),
            ..
        } => v.contains("FINAL_TAIL_LABEL: CLASS_ORBITAL_9941"),
        _ => false,
    });
    assert!(
        tail_preserved,
        "tail label must be preserved losslessly across adaptive chunks"
    );

    let plain_comp = store
        .compile(make_compile_req(
            "sp_adapt_plain",
            "q_tail",
            "What is FINAL_TAIL_LABEL?",
            800,
        ))
        .expect("compile tail label");
    assert!(
        plain_comp.full_text.contains("CLASS_ORBITAL_9941"),
        "tail label must be recallable: {}",
        plain_comp.full_text
    );

    let mut doc_req =
        norma_store::RecallRequest::new("sp_adapt_doc", "doctree_root NVMe SMART 82%");
    doc_req.limit = 64;
    let doc_hits = store.recall(&doc_req).expect("recall doctree atoms");
    assert!(
        doc_hits
            .hits
            .iter()
            .any(|h| matches!(&h.atom.kind, AtomKind::State { slot, .. } if slot.starts_with("dt_") || slot == "doctree_root")),
        "structured long document in assert_batch must auto-mount DocTree"
    );
    let doc_comp = store
        .compile(make_compile_req(
            "sp_adapt_doc",
            "q_nvme",
            "NVMe SMART 介质磨损率达到多少触发 cordon_hw_replace？",
            1_200,
        ))
        .expect("compile auto-mounted doctree tail chapter");
    assert!(
        doc_comp.full_text.contains("82%"),
        "tail chapter fact must survive auto-mounted DocTree: {}",
        doc_comp.full_text
    );
}
