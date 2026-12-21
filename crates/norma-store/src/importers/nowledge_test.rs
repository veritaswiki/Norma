use std::io::{Read, Write};
use std::net::TcpListener;

use super::*;
use crate::importers::distill::DEFAULT_MAX_BLOB_BYTES;

#[test]
fn test_json_id_str_parses_integer_and_string_ids() {
    for (v, exp) in [
        (r#"{"community_id":138}"#, "138"),
        (r#"{"community_id":0}"#, "0"),
        (r#"{"community_id":-7}"#, "-7"),
        (r#"{"community_id":" comm1 "}"#, "comm1"),
        (r#"{"community_id":null}"#, ""),
        (r#"{"community_id":1.5}"#, ""),
        (r#"{}"#, ""),
    ] {
        let parsed: JsonValue = norma_core::json::parse_json(v).expect("json");
        assert_eq!(json_id_str(&parsed, "community_id"), exp);
    }
}

#[test]
fn test_wiki_index_integer_community_id_fetches_full_markdown_and_json_pages() {
    let dir = crate::TempDirGuard::new("nowledge-test").expect("dir");
    let store = NormaStore::open_dir(dir.path()).expect("open");
    let lis = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = lis.local_addr().expect("addr").port();
    let srv = std::thread::spawn(move || {
        for _ in 0..32 {
            let Ok((mut s, _)) = lis.accept() else { break };
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0_u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(buf.get(..n).unwrap_or_default());
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (st, ct, body) = match path {
                "/__stop" => {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
                    break;
                }
                "/library/wiki-index" => (
                    "200 OK",
                    "application/json",
                    r#"{"communities":[{"community_id":138,"name":"Example Cluster Phase 0-4","summary":"Short index summary 138","updated_at":"2026-12-03T10:00:00Z"},{"community_id":72,"name":"LensBench Tool Layer","summary":"Short index summary 72","updated_at":"2026-12-03T11:00:00Z"},{"community_id":"topic-str","name":"Fallback Summary Topic","summary":"Fallback summary kept when full wiki page returns 404.","updated_at":"2026-12-03T12:00:00Z"}]}"#,
                ),
                "/library/wiki-page/topic/138" => (
                    "200 OK",
                    "text/markdown; charset=utf-8",
                    "---\ncommunity_id: 138\nname: \"Example Cluster Phase 0-4\"\n---\n\n# Example Cluster Phase 0-4\n\nFull AI-enriched markdown topic body for community 138 on 127.0.0.1:19420.\n",
                ),
                "/library/wiki-page/topic/72" => (
                    "200 OK",
                    "application/json",
                    r##"{"markdown":"# LensBench Tool Layer\n\nFull JSON-wrapped wiki markdown for community 72."}"##,
                ),
                "/library/wiki-page/topic/topic-str" => (
                    "404 Not Found",
                    "application/json",
                    r#"{"detail":"not found"}"#,
                ),
                _ => ("200 OK", "application/json", "{}"),
            };
            let _ = s.write_all(format!("HTTP/1.1 {st}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
        }
    });
    let base = format!("http://127.0.0.1:{port}");
    let cfg = NowledgeSourceConfig {
        content_db_path: None,
        working_memory_dir: None,
        api_base_url: Some(base.clone()),
        spaces: vec!["default".into()],
        http_timeout_ms: 3_000,
        include_threads: false,
        include_chunks: false,
        include_api: true,
    };
    let st = import_nowledge_with_deduper(
        &store,
        &cfg,
        &mut ImportDeduper::default(),
        64,
        DEFAULT_MAX_BLOB_BYTES,
    )
    .expect("import");
    let _ = loopback_http_get_json(&base, "/__stop", Duration::from_secs(1));
    let _ = srv.join();
    assert_eq!(
        (
            st.nonfatal_errors,
            st.docs_processed,
            st.blobs_inserted,
            st.atoms_superseded
        ),
        (0, 3, 3, 0)
    );

    let events = store.events_after(0, 500).expect("events");
    let refs: BTreeSet<String> = events.into_iter().map(|ev| ev.witness_ref).collect();
    for exp in [
        "nowledge:wiki:138",
        "nowledge:wiki:72",
        "nowledge:wiki:topic-str",
    ] {
        assert!(refs.contains(exp), "missing {exp}");
    }

    let mut blobs = Vec::new();
    for bid in store.list_blob_ids() {
        let sl = store.get_blob_slice(&bid, 0, 64 * 1024).expect("blob");
        if let Some(txt) = sl.text_utf8 {
            blobs.push(txt);
        }
    }
    for needle in [
        "Full AI-enriched markdown topic body for community 138",
        "Full JSON-wrapped wiki markdown for community 72",
        "Fallback summary kept when full wiki page returns 404.",
    ] {
        assert!(blobs.iter().any(|b| b.contains(needle)), "missing {needle}");
    }
    assert!(store.doctor().expect("doc").healthy);
}

#[test]
fn test_loopback_http_malformed_chunked_non_utf8_and_non_loopback_rejected() {
    use crate::error::StoreError;

    let cases: [(&str, &[u8]); 4] = [
        (
            "invalid_hex_chunk_len",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nZZZ\r\nhello\r\n0\r\n\r\n",
        ),
        (
            "truncated_chunk_body",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabcd",
        ),
        (
            "missing_chunk_trailing_crlf",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhelloXX0\r\n\r\n",
        ),
        (
            "non_utf8_headers",
            b"HTTP/1.1 200 OK\r\nX-Bad: \xFF\xFE\xC3\x28\r\nContent-Length: 2\r\n\r\n{}",
        ),
    ];

    for (label, raw_resp) in cases {
        let lis = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = lis.local_addr().expect("addr").port();
        let resp = raw_resp.to_vec();
        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = lis.accept() {
                let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                let mut req_buf = [0_u8; 1024];
                let _ = s.read(&mut req_buf);
                let _ = s.write_all(&resp);
                let _ = s.flush();
            }
        });
        let base = format!("http://127.0.0.1:{port}");
        let err =
            loopback_http_get_json(&base, "/spaces", Duration::from_secs(1)).expect_err(label);
        let _ = srv.join();
        assert!(
            matches!(err, StoreError::InvalidInput(_)),
            "{label}: unexpected error {err:?}"
        );
    }

    let non_loopback =
        loopback_http_get_json("http://192.0.2.1:18424", "/spaces", Duration::from_secs(1))
            .expect_err("non-loopback must be rejected");
    assert!(matches!(non_loopback, StoreError::InvalidInput(_)));

    let crlf_inject = loopback_http_get_json(
        "http://127.0.0.1:1",
        "/spaces\r\nX-Injected: 1",
        Duration::from_secs(1),
    )
    .expect_err("CRLF injection must be rejected");
    assert!(matches!(crlf_inject, StoreError::InvalidInput(_)));
}
