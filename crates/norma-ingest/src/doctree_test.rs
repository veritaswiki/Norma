use super::*;

fn make_zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0x78);
    out.push(0x9C);
    if raw.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    } else {
        let chunks: Vec<&[u8]> = raw.chunks(65_535).collect();
        for (idx, chunk) in chunks.iter().enumerate() {
            let bfinal = u8::from(idx + 1 == chunks.len());
            out.push(bfinal);
            let len = chunk.len() as u16;
            let nlen = !len;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    let adler = adler32(raw);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn make_zlib_from_ncz2_huff(raw: &[u8]) -> Option<Vec<u8>> {
    let frame = norma_core::compress_frame_high(raw);
    if !frame.starts_with(b"NCZ2") {
        return None;
    }
    let mut pos = 5usize;
    let _ = norma_core::read_u64_leb128(&frame, &mut pos)?;
    let deflate = frame.get(pos..)?;
    if (deflate.first()? & 0b110) == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(2 + deflate.len() + 4);
    out.push(0x78);
    out.push(0x9C);
    out.extend_from_slice(deflate);
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    Some(out)
}

fn build_synthetic_pdf(objects: &[(u32, Vec<u8>)], root_id: u32, info_id: Option<u32>) -> Vec<u8> {
    let mut pdf = Vec::from(&b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n"[..]);
    let max_id = objects.iter().map(|(id, _)| *id).max().unwrap_or(1);
    let mut offsets = vec![0usize; (max_id as usize) + 1];
    for (id, body) in objects {
        offsets[*id as usize] = pdf.len();
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        if !body.ends_with(b"\n") {
            pdf.push(b'\n');
        }
        pdf.extend_from_slice(b"endobj\n");
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", max_id + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for id in 1..=max_id {
        let off = offsets[id as usize];
        if off > 0 {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            pdf.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    let info_part = info_id
        .map(|id| format!(" /Info {id} 0 R"))
        .unwrap_or_default();
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root_id} 0 R{info_part} >>\nstartxref\n{xref_offset}\n%%EOF\n",
            max_id + 1
        )
        .as_bytes(),
    );
    pdf
}

#[test]
fn zlib_bounded_roundtrip_and_adversarial_guards() {
    let payload =
        b"Norma DocTree Zlib FlateDecode test payload with repetition repetition repetition!";
    let stored_zlib = make_zlib_stored(payload);
    assert_eq!(
        decode_zlib_bounded(&stored_zlib, 4096).expect("stored zlib"),
        payload
    );

    let rep = vec![b'N'; 200];
    if let Some(huff_zlib) = make_zlib_from_ncz2_huff(&rep) {
        assert_eq!(
            decode_zlib_bounded(&huff_zlib, 4096).expect("huff zlib"),
            rep
        );
        assert!(matches!(
            decode_zlib_bounded(&huff_zlib, 50),
            Err(DocParseError::DecompressLimitExceeded { max: 50 })
        ));
    }

    assert!(matches!(
        decode_zlib_bounded(&stored_zlib, 10),
        Err(DocParseError::DecompressLimitExceeded { max: 10 })
    ));

    let mut bad_cmf = stored_zlib.clone();
    bad_cmf[0] = 0x79;
    assert!(decode_zlib_bounded(&bad_cmf, 4096).is_err());

    let mut bad_fcheck = stored_zlib.clone();
    bad_fcheck[1] ^= 0x01;
    assert!(decode_zlib_bounded(&bad_fcheck, 4096).is_err());

    let fdict = [0x78u8, 0xBB, 0x00, 0x00, 0x00, 0x01];
    assert!(decode_zlib_bounded(&fdict, 4096).is_err());

    let mut bad_adler = stored_zlib.clone();
    let last = bad_adler.len() - 1;
    bad_adler[last] ^= 0x01;
    assert!(decode_zlib_bounded(&bad_adler, 4096).is_err());

    let mut trailing = stored_zlib.clone();
    trailing.push(0x00);
    assert!(decode_zlib_bounded(&trailing, 4096).is_err());
}

#[test]
fn markdown_fenced_setext_tables_and_oversized_split() {
    let big_para = "Latency target is 250us for outline search. ".repeat(80);
    let md = format!(
        "# Norma Architecture\n\nOverview of `NormaStore` v2.5.1 with budget $60.\n\n```rust\n# This is a comment inside fenced code, NOT a heading!\nfn fake() {{}}\n```\n\nPricing Table\n-------------\n\n| Tier | Price | Latency |\n| --- | --- | --- |\n| Core | $60 | 12ms |\n\n### Deep Details\n\n{big_para}\n"
    );

    let doc = parse_document(None, "", DocFormat::Markdown, md.as_bytes()).expect("parse md");
    assert!(doc.doc_id.starts_with("doc:"));
    assert_eq!(doc.doc_id.len(), 16);
    assert_eq!(doc.title, "Norma Architecture");
    assert!(
        !doc.nodes
            .iter()
            .any(|n| n.heading.contains("NOT a heading"))
    );

    let pricing = doc
        .nodes
        .iter()
        .find(|n| n.heading == "Pricing Table")
        .expect("setext pricing node");
    assert_eq!(pricing.table_headers, vec!["Tier", "Price", "Latency"]);
    assert!(pricing.numeric_anchors.iter().any(|a| a == "$60"));
    assert!(pricing.numeric_anchors.iter().any(|a| a == "12ms"));

    let deep = doc
        .nodes
        .iter()
        .find(|n| n.heading == "Deep Details")
        .expect("deep details");
    let split_parts: Vec<&DocNode> = doc
        .nodes
        .iter()
        .filter(|n| n.parent_id == Some(deep.node_id) && n.kind == DocNodeKind::Paragraph)
        .collect();
    assert!(split_parts.len() >= 2, "expected oversized leaf split");
    for part in split_parts {
        assert!(part.body.chars().count() <= MAX_LEAF_BODY_CHARS);
    }

    assert!(matches!(
        parse_document(Some("bad id!"), "t", DocFormat::Markdown, b"# hi"),
        Err(DocParseError::InvalidDocId(_))
    ));
}

#[test]
fn html_latex_and_code_parsers_extract_structure_and_metadata() {
    let html = r#"<!DOCTYPE html>
<html>
<head><title>Portal Spec &amp; Audit</title><style>.x{color:red}</style><script>alert(1)</script></head>
<body>
<!-- ignored comment -->
<section>
  <h1>Zero Trust Gateway</h1>
  <p>Configured with GATEWAY_KEK and Pine Ridge Lodge at 99.5% uptime.</p>
  <table><tr><th>Metric</th><th>Target</th></tr><tr><td>P99</td><td>42ms</td></tr></table>
</section>
</body>
</html>"#;
    let hdoc = parse_document(Some("spec_html_1"), "", DocFormat::Html, html.as_bytes())
        .expect("parse html");
    assert_eq!(hdoc.title, "Portal Spec & Audit");
    let sec = hdoc
        .nodes
        .iter()
        .find(|n| n.heading == "Zero Trust Gateway")
        .expect("h1 node");
    assert_eq!(sec.table_headers, vec!["Metric", "Target"]);
    assert!(sec.entity_signatures.iter().any(|e| e == "GATEWAY_KEK"));
    assert!(
        sec.entity_signatures
            .iter()
            .any(|e| e == "Pine Ridge Lodge")
    );
    assert!(sec.numeric_anchors.iter().any(|a| a == "99.5%"));
    assert!(!sec.body.contains("alert(1)"));

    let tex = r#"
\title{Deterministic {Hypergraph} Kernel}
% \section{Commented Out Section}
\section{Introduction}
Norma achieves 100\% deterministic recall in v2.5.1.
\subsection{Storage Metrics}
\begin{tabular}{|l|r|}
\hline
\textbf{Plane} & \textbf{Limit} \\
\hline
Disk & 35 MiB \\
\end{tabular}
"#;
    let ldoc = parse_document(None, "", DocFormat::Latex, tex.as_bytes()).expect("parse latex");
    assert_eq!(ldoc.title, "Deterministic {Hypergraph} Kernel");
    assert!(
        !ldoc
            .nodes
            .iter()
            .any(|n| n.heading.contains("Commented Out"))
    );
    let sub = ldoc
        .nodes
        .iter()
        .find(|n| n.heading == "Storage Metrics")
        .expect("latex subsection");
    assert_eq!(sub.table_headers, vec!["Plane", "Limit"]);

    let rust_src = r#"
// pub fn fake_commented() {}
pub struct DocEngine {
    limit: usize,
}
impl DocEngine {
    pub fn run_query(&self) -> usize {
        self.limit
    }
}
"#;
    let rdoc = parse_document(None, "engine.rs", DocFormat::CodeRust, rust_src.as_bytes())
        .expect("parse rust");
    assert!(
        !rdoc
            .nodes
            .iter()
            .any(|n| n.heading.contains("fake_commented"))
    );
    assert!(
        rdoc.nodes
            .iter()
            .any(|n| n.heading.contains("struct DocEngine"))
    );
    assert!(
        rdoc.nodes
            .iter()
            .any(|n| n.heading.contains("fn run_query"))
    );

    let py_src =
        "class Indexer:\n    def build(self):\n        return 42\n\nasync def serve():\n    pass\n";
    let pdoc = parse_document(None, "idx.py", DocFormat::CodePython, py_src.as_bytes())
        .expect("parse python");
    assert!(pdoc.nodes.iter().any(|n| n.heading == "class Indexer"));
    assert!(pdoc.nodes.iter().any(|n| n.heading == "def build(self)"));
    assert!(pdoc.nodes.iter().any(|n| n.heading == "async def serve()"));

    let ts_src =
        "export interface NodeSpec { id: number; }\nexport function parseTree() { return 1; }\n";
    let tdoc = parse_document(
        None,
        "spec.ts",
        DocFormat::CodeTypeScript,
        ts_src.as_bytes(),
    )
    .expect("parse ts");
    assert!(
        tdoc.nodes
            .iter()
            .any(|n| n.heading.contains("interface NodeSpec"))
    );
    assert!(
        tdoc.nodes
            .iter()
            .any(|n| n.heading.contains("function parseTree"))
    );
}

#[test]
fn native_pdf_outlines_flate_tounicode_and_font_heuristics() {
    let cmap_bytes = b"/CIDInit /ProcSet findresource begin\nbeginbfchar\n<01> <004E>\n<02> <006F>\n<03> <0072>\n<04> <006D>\n<05> <0061>\nendbfchar\nend\n";
    let content_p1 = b"BT /F1 18 Tf 72 720 Td <0102030405> Tj 0 -24 Td /F2 11 Tf (Revenue reached $60M in 2026-12-13 at 99.5% SLA.) Tj ET";
    let z_content_p1 = make_zlib_stored(content_p1);
    let content_p2 =
        b"BT /F2 11 Tf 72 720 Td (Second page details on NormaStore::ingest_doc.) Tj ET";
    let z_content_p2 = make_zlib_stored(content_p2);

    let objs = vec![
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 8 0 R >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
        ),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /Resources 5 0 R /Contents 6 0 R >>".to_vec(),
        ),
        (
            4,
            b"<< /Type /Page /Parent 2 0 R /Resources 5 0 R /Contents 7 0 R >>".to_vec(),
        ),
        (5, b"<< /Font << /F1 10 0 R /F2 11 0 R >> >>".to_vec()),
        (
            6,
            [
                format!(
                    "<< /Length {} /Filter /FlateDecode >>\nstream\n",
                    z_content_p1.len()
                )
                .as_bytes(),
                &z_content_p1,
                b"\nendstream",
            ]
            .concat(),
        ),
        (
            7,
            [
                format!(
                    "<< /Length {} /Filter /FlateDecode >>\nstream\n",
                    z_content_p2.len()
                )
                .as_bytes(),
                &z_content_p2,
                b"\nendstream",
            ]
            .concat(),
        ),
        (
            8,
            b"<< /Type /Outlines /First 9 0 R /Last 12 0 R >>".to_vec(),
        ),
        (
            9,
            b"<< /Title (Executive Summary) /Parent 8 0 R /Next 12 0 R /Dest [3 0 R /Fit] >>"
                .to_vec(),
        ),
        (
            10,
            b"<< /Type /Font /Subtype /Type0 /ToUnicode 13 0 R >>".to_vec(),
        ),
        (
            11,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ),
        (
            12,
            b"<< /Title (Implementation Notes) /Parent 8 0 R /Prev 9 0 R /Dest [4 0 R /Fit] >>"
                .to_vec(),
        ),
        (
            13,
            [
                format!("<< /Length {} >>\nstream\n", cmap_bytes.len()).as_bytes(),
                cmap_bytes,
                b"\nendstream",
            ]
            .concat(),
        ),
    ];
    let pdf_bytes = build_synthetic_pdf(&objs, 1, None);
    let doc = parse_document(Some("pdf_1"), "Report", DocFormat::Pdf, &pdf_bytes)
        .expect("parse outlined flate pdf");
    assert_eq!(doc.page_count, 2);
    assert!(!doc.scan_requires_external_ocr);
    assert!(doc.scanned_pages.is_empty());
    assert!(doc.nodes.iter().any(|n| n.heading == "Executive Summary"));
    assert!(
        doc.nodes
            .iter()
            .any(|n| n.heading == "Implementation Notes")
    );
    let p1 = doc
        .nodes
        .iter()
        .find(|n| n.body.contains("Revenue reached $60M"))
        .expect("page 1 text");
    assert!(p1.body.contains("Norma"));
    assert_eq!(p1.span.page_start, 1);
    assert!(p1.numeric_anchors.iter().any(|a| a.contains("60")));

    let heur_objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (3, b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec()),
        (
            4,
            b"<< /Length 130 >>\nstream\nBT /F1 20 Tf 72 720 Td (System Overview) Tj 0 -20 Td /F1 11 Tf (Line one body text.) Tj 0 -14 Td (Line two body text.) Tj ET\nendstream".to_vec(),
        ),
    ];
    let heur_pdf = build_synthetic_pdf(&heur_objs, 1, None);
    let hdoc = parse_document(None, "Heuristic", DocFormat::Pdf, &heur_pdf)
        .expect("parse font heuristic pdf");
    assert!(hdoc.nodes.iter().any(|n| n.heading == "System Overview"));
}

#[test]
fn pdf_encrypted_cycles_and_scanned_bitmap_guards() {
    let enc_pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\nxref\n0 3\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \ntrailer\n<< /Size 3 /Root 1 0 R /Encrypt 99 0 R >>\nstartxref\n109\n%%EOF\n";
    assert!(matches!(
        parse_document(None, "enc.pdf", DocFormat::Pdf, enc_pdf),
        Err(DocParseError::EncryptedPdf)
    ));

    let cycle_pages = build_synthetic_pdf(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [2 0 R] /Count 1 >>".to_vec()),
        ],
        1,
        None,
    );
    assert!(matches!(
        parse_document(None, "cycle.pdf", DocFormat::Pdf, &cycle_pages),
        Err(DocParseError::MalformedPdf(_))
    ));

    let scan_objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Im1 4 0 R >> >> /Contents 5 0 R >>"
                .to_vec(),
        ),
        (
            4,
            b"<< /Type /XObject /Subtype /Image /Width 800 /Height 600 /Length 4 >>\nstream\nABCD\nendstream"
                .to_vec(),
        ),
        (5, b"<< /Length 12 >>\nstream\nq /Im1 Do Q\nendstream".to_vec()),
    ];
    let scan_pdf = build_synthetic_pdf(&scan_objs, 1, None);
    let scan_doc = parse_document(None, "scan.pdf", DocFormat::Pdf, &scan_pdf)
        .expect("scanned pdf returns metadata without fabricating text");
    assert!(scan_doc.scan_requires_external_ocr);
    assert_eq!(scan_doc.scanned_pages, vec![1]);
    let page_node = scan_doc
        .nodes
        .iter()
        .find(|n| n.kind == DocNodeKind::Page)
        .expect("page node");
    assert!(page_node.body.is_empty());
}

fn encode_ascii85(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::from(&b"<~"[..]);
    for chunk in raw.chunks(4) {
        if chunk.len() == 4 && chunk == [0, 0, 0, 0] {
            out.push(b'z');
            continue;
        }
        let mut buf = [0u8; 4];
        for (i, &b) in chunk.iter().enumerate() {
            buf[i] = b;
        }
        let mut val = u32::from_be_bytes(buf);
        let mut digits = [0u8; 5];
        for d in digits.iter_mut().rev() {
            *d = b'!' + (val % 85) as u8;
            val /= 85;
        }
        let take = if chunk.len() == 4 { 5 } else { chunk.len() + 1 };
        out.extend_from_slice(&digits[..take]);
    }
    out.extend_from_slice(b"~>");
    out
}

#[test]
fn pdf_xref_stream_objstm_and_filters() {
    let inner_page_obj = "<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>";
    let objstm_raw = format!("3 0\n{inner_page_obj}");
    let z_objstm = make_zlib_stored(objstm_raw.as_bytes());
    let ascii85_content = encode_ascii85(b"BT /F1 12 Tf 72 720 Td (Hello world) Tj ET");

    let mut pdf = Vec::from(&b"%PDF-1.5\n"[..]);
    let off1 = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let off2 = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    let off4 = pdf.len();
    pdf.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} /Filter /ASCII85Decode >>\nstream\n",
            ascii85_content.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&ascii85_content);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let off5 = pdf.len();
    let first_off = "3 0\n".len();
    pdf.extend_from_slice(
        format!(
            "5 0 obj\n<< /Type /ObjStm /N 1 /First {first_off} /Length {} /Filter /FlateDecode >>\nstream\n",
            z_objstm.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&z_objstm);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let mut raw_xref_rows = Vec::new();
    let push_row = |buf: &mut Vec<u8>, f0: u8, f1: u32, f2: u16| {
        buf.push(0u8);
        buf.push(f0);
        buf.extend_from_slice(&f1.to_be_bytes());
        buf.extend_from_slice(&f2.to_be_bytes());
    };
    push_row(&mut raw_xref_rows, 0, 0, 65535);
    push_row(&mut raw_xref_rows, 1, off1 as u32, 0);
    push_row(&mut raw_xref_rows, 1, off2 as u32, 0);
    push_row(&mut raw_xref_rows, 2, 5, 0);
    push_row(&mut raw_xref_rows, 1, off4 as u32, 0);
    push_row(&mut raw_xref_rows, 1, off5 as u32, 0);
    let z_xref = make_zlib_stored(&raw_xref_rows);

    let off_xref = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XRef /Size 7 /Root 1 0 R /W [1 4 2] /DecodeParms << /Predictor 12 /Columns 7 >> /Length {} /Filter /FlateDecode >>\nstream\n",
            z_xref.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&z_xref);
    pdf.extend_from_slice(
        format!("\nendstream\nendobj\nstartxref\n{off_xref}\n%%EOF\n").as_bytes(),
    );

    let doc = parse_document(None, "xref15.pdf", DocFormat::Pdf, &pdf)
        .expect("parse PDF 1.5 XRef + ObjStm + Predictor 12");
    assert_eq!(doc.page_count, 1);
    assert!(doc.nodes.iter().any(|n| n.body.contains("Hello world")));
}

#[test]
fn stateless_citation_verifier_enforces_strict_deref_and_grounding() {
    let md = "# Budget Spec\n\n## Quota Limits\n\nMax DB size is 35.00 MiB and `norma_core::doctree` handles 32,768 nodes at $60 budget.\n";
    let doc = parse_document(
        Some("doc_cit"),
        "Budget",
        DocFormat::Markdown,
        md.as_bytes(),
    )
    .expect("parse md");
    let quota_node = doc
        .nodes
        .iter()
        .find(|n| n.heading == "Quota Limits")
        .expect("quota node");
    let valid_hash = norma_core::hex::encode(&quota_node.node_hash);

    let valid_claim = CitationClaimInput {
        claim_text: String::from(
            "Quota Limits specify max DB size 35.00 MiB with 32,768 nodes and $60 budget via norma_core::doctree.",
        ),
        cited_node_id: quota_node.node_id,
        cited_span_hash: Some(valid_hash.clone()),
        cited_byte_range: Some((quota_node.span.byte_start, quota_node.span.byte_end)),
        cited_page: None,
    };

    let rep_no_deref = verify_citations(&doc, &[], true, std::slice::from_ref(&valid_claim));
    assert!(!rep_no_deref.all_verified);
    assert_eq!(
        rep_no_deref.verdicts[0].failure_reason,
        Some(CitationFailureReason::SpanNotDereferenced)
    );

    let deref_spans = vec![(quota_node.span.byte_start, quota_node.span.byte_end)];
    let rep_ok = verify_citations(&doc, &deref_spans, true, &[valid_claim]);
    assert!(rep_ok.all_verified);
    assert_eq!(rep_ok.verified_claims, 1);

    let bad_num_claim = CitationClaimInput {
        claim_text: String::from("Quota Limits specify max DB size 99.00 MiB at $60 budget."),
        cited_node_id: quota_node.node_id,
        cited_span_hash: Some(valid_hash.clone()),
        cited_byte_range: None,
        cited_page: None,
    };
    let rep_num = verify_citations(&doc, &deref_spans, true, &[bad_num_claim]);
    assert!(!rep_num.all_verified);
    assert_eq!(
        rep_num.verdicts[0].failure_reason,
        Some(CitationFailureReason::UnsupportedClaim)
    );

    let bad_hash = CitationClaimInput {
        claim_text: String::from("Quota Limits specify 35.00 MiB."),
        cited_node_id: quota_node.node_id,
        cited_span_hash: Some(String::from("deadbeef")),
        cited_byte_range: None,
        cited_page: None,
    };
    assert_eq!(
        verify_citations(&doc, &deref_spans, true, &[bad_hash]).verdicts[0].failure_reason,
        Some(CitationFailureReason::SpanHashMismatch)
    );

    let bad_range = CitationClaimInput {
        claim_text: String::from("Quota Limits"),
        cited_node_id: quota_node.node_id,
        cited_span_hash: None,
        cited_byte_range: Some((0, 99_999)),
        cited_page: None,
    };
    assert_eq!(
        verify_citations(&doc, &deref_spans, true, &[bad_range]).verdicts[0].failure_reason,
        Some(CitationFailureReason::ByteRangeOutOfBounds)
    );

    let bad_page = CitationClaimInput {
        claim_text: String::from("Quota Limits"),
        cited_node_id: quota_node.node_id,
        cited_span_hash: None,
        cited_byte_range: None,
        cited_page: Some(2),
    };
    assert_eq!(
        verify_citations(&doc, &deref_spans, true, &[bad_page]).verdicts[0].failure_reason,
        Some(CitationFailureReason::PageOutOfRange)
    );

    let missing_node = CitationClaimInput {
        claim_text: String::from("Anything"),
        cited_node_id: 999,
        cited_span_hash: None,
        cited_byte_range: None,
        cited_page: None,
    };
    assert_eq!(
        verify_citations(&doc, &deref_spans, true, &[missing_node]).verdicts[0].failure_reason,
        Some(CitationFailureReason::NodeNotFound)
    );

    let missing_doc = verify_citations_missing_doc(
        "doc_missing",
        &[CitationClaimInput {
            claim_text: String::from("x"),
            cited_node_id: 1,
            cited_span_hash: None,
            cited_byte_range: None,
            cited_page: None,
        }],
    );
    assert!(!missing_doc.all_verified);
    assert_eq!(
        missing_doc.verdicts[0].failure_reason,
        Some(CitationFailureReason::DocNotFound)
    );
}

#[test]
fn pdf_bfrange_tj_asciihex_outlines_cycle_and_filter_chain_limit() {
    let cmap = b"beginbfrange\n<01> <03> <0041>\n<04> <05> [<0044> <0045>]\nendbfrange\n";
    let hex_stream =
        b"4254202F4631203132205466205B3C303130323E202D323030203C3033303430353E5D20544A204554>";
    let utf16_title_hex = "<FEFF0050004400460020005400690074006C0065>";
    let objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /Resources 4 0 R /Contents 5 0 R >>".to_vec(),
        ),
        (4, b"<< /Font << /F1 6 0 R >> >>".to_vec()),
        (
            5,
            [
                format!(
                    "<< /Length {} /Filter /ASCIIHexDecode >>\nstream\n",
                    hex_stream.len()
                )
                .as_bytes(),
                hex_stream,
                b"\nendstream",
            ]
            .concat(),
        ),
        (
            6,
            b"<< /Type /Font /Subtype /Type0 /ToUnicode 7 0 R >>".to_vec(),
        ),
        (
            7,
            [
                format!("<< /Length {} >>\nstream\n", cmap.len()).as_bytes(),
                cmap,
                b"\nendstream",
            ]
            .concat(),
        ),
        (8, format!("<< /Title {utf16_title_hex} >>").into_bytes()),
    ];
    let pdf = build_synthetic_pdf(&objs, 1, Some(8));
    let doc = parse_document(None, "", DocFormat::Pdf, &pdf).expect("parse bfrange + TJ + hex");
    assert_eq!(doc.title, "PDF Title");
    assert!(doc.nodes.iter().any(|n| n.body.contains("AB CDE")));

    let outline_cycle = build_synthetic_pdf(
        &[
            (
                1,
                b"<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R >>".to_vec(),
            ),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (3, b"<< /Type /Page /Parent 2 0 R >>".to_vec()),
            (4, b"<< /Type /Outlines /First 5 0 R >>".to_vec()),
            (
                5,
                b"<< /Title (Loop) /Next 5 0 R /Dest [3 0 R /Fit] >>".to_vec(),
            ),
        ],
        1,
        None,
    );
    assert!(matches!(
        parse_document(None, "ocycle.pdf", DocFormat::Pdf, &outline_cycle),
        Err(DocParseError::MalformedPdf(_))
    ));

    let chain_5 = build_synthetic_pdf(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (3, b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec()),
            (
                4,
                b"<< /Length 4 /Filter [/ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode] >>\nstream\n4142\nendstream".to_vec(),
            ),
        ],
        1,
        None,
    );
    assert!(matches!(
        parse_document(None, "chain5.pdf", DocFormat::Pdf, &chain_5),
        Err(DocParseError::MalformedPdf(_))
    ));
}

#[test]
fn format_detection_plaintext_and_subtree_hash_determinism() {
    assert_eq!(detect_doc_format("spec.md", b"hello"), DocFormat::Markdown);
    assert_eq!(detect_doc_format("page.html", b"hello"), DocFormat::Html);
    assert_eq!(detect_doc_format("paper.tex", b"hello"), DocFormat::Latex);
    assert_eq!(detect_doc_format("lib.rs", b"hello"), DocFormat::CodeRust);
    assert_eq!(detect_doc_format("app.py", b"hello"), DocFormat::CodePython);
    assert_eq!(
        detect_doc_format("idx.ts", b"hello"),
        DocFormat::CodeTypeScript
    );
    assert_eq!(detect_doc_format("blob", b"%PDF-1.7\n"), DocFormat::Pdf);

    let txt = "First paragraph with $12.50 budget.\n\nSecond paragraph with v2.5.1 metrics.";
    let d1 = parse_document(None, "notes.txt", DocFormat::PlainText, txt.as_bytes())
        .expect("parse plain text");
    let d2 = parse_document(None, "notes.txt", DocFormat::PlainText, txt.as_bytes())
        .expect("parse plain text again");
    assert_eq!(d1.doc_id, d2.doc_id);
    assert_eq!(d1.nodes[0].subtree_hash, d2.nodes[0].subtree_hash);
    assert!(d1.nodes.len() >= 2);
}

#[test]
fn bilingual_messy_zero_template_document_builds_section_subsection_leaf_tree() {
    let messy = concat!(
        "临时会议纪要草稿 2026-12-14 未整理版本\n\n",
        "第一章 核心存储引擎与零拷贝演进\n",
        "背景说明：当前系统需要同时服务多租户检索与低延迟编译。\n\n",
        "1.1 Slab 内存布局与对齐约束\n",
        "所有只读段采用 64-byte 对齐，单页阈值 4096 bytes，P99 延迟需低于 1.8ms。\n\n",
        "（一）失败回退策略\n",
        "当 mmap 初始化失败时回退至安全只读拷贝路径，严禁静默丢弃数据。\n\n",
        "Part 2 Billing Quota & Multi-Region DR\n",
        "Overview of cross-region quotas and failover budgets.\n\n",
        "2.1 Cold Standby RTO Target\n",
        "Tokyo failover cluster enforces RTO <= 45s and RPO <= 5s with $4200 monthly cap.\n\n",
        "【附录：审计哈希规范】\n",
        "所有对外引用必须携带 blake3 节点哈希前缀与精确字节范围。\n",
    );
    let doc = parse_document(
        Some("doc:bilingual_messy_01"),
        "messy_bilingual_ops.txt",
        DocFormat::PlainText,
        messy.as_bytes(),
    )
    .expect("parse messy bilingual plain text");

    let sections: Vec<&DocNode> = doc
        .nodes
        .iter()
        .filter(|n| n.kind == DocNodeKind::Section)
        .collect();
    let subsections: Vec<&DocNode> = doc
        .nodes
        .iter()
        .filter(|n| n.kind == DocNodeKind::SubSection)
        .collect();
    assert!(
        sections.len() >= 3,
        "expected >=3 sections, got {}",
        sections.len()
    );
    assert!(
        subsections.len() >= 3,
        "expected >=3 subsections, got {}",
        subsections.len()
    );
    let slab_sub = subsections
        .iter()
        .find(|n| n.heading.contains("1.1 Slab"))
        .expect("1.1 subsection");
    assert!(slab_sub.path.contains("第一章 核心存储引擎与零拷贝演进"));
    assert!(slab_sub.body.contains("1.8ms"));
    let rto_sub = subsections
        .iter()
        .find(|n| n.heading.contains("2.1 Cold Standby"))
        .expect("2.1 subsection");
    assert!(rto_sub.path.contains("Part 2 Billing Quota"));
    assert!(rto_sub.body.contains("$4200"));
}
