use super::*;

#[test]
fn endpoint_parser_supports_tcp_ipv6_and_unix_sockets() {
    let tcp = parse_embed_endpoint("http://127.0.0.1:18082").expect("tcp");
    assert_eq!(
        tcp,
        EmbedEndpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 18082,
            path: "/v1/embeddings".into(),
            host_header: "127.0.0.1:18082".into(),
        }
    );

    let tcp_path = parse_embed_endpoint("http://[::1]:18082/custom/embeddings").expect("ipv6");
    assert_eq!(
        tcp_path,
        EmbedEndpoint::Tcp {
            host: "::1".into(),
            port: 18082,
            path: "/custom/embeddings".into(),
            host_header: "[::1]:18082".into(),
        }
    );

    #[cfg(unix)]
    {
        let uds = parse_embed_endpoint("unix:///tmp/norma-embed.sock").expect("uds");
        assert_eq!(
            uds,
            EmbedEndpoint::Unix {
                socket_path: PathBuf::from("/tmp/norma-embed.sock"),
                path: "/v1/embeddings".into(),
                host_header: "localhost".into(),
            }
        );

        let http_uds =
            parse_embed_endpoint("http+unix://%2Ftmp%2Fembed.sock/v1/embeddings").expect("uds");
        assert_eq!(
            http_uds,
            EmbedEndpoint::Unix {
                socket_path: PathBuf::from("/tmp/embed.sock"),
                path: "/v1/embeddings".into(),
                host_header: "localhost".into(),
            }
        );
    }

    assert!(parse_embed_endpoint("https://example.com/v1/embeddings").is_none());
    assert!(parse_embed_endpoint("http://127.0.0.1:18082/bad\r\nHeader: x").is_none());
}

#[test]
fn embed_spi_client_is_permanently_disabled_and_never_calls_vectors() {
    assert!(EmbedSpiConfig::from_env().is_none());
    let cfg = EmbedSpiConfig::from_url("http://127.0.0.1:18082", "mock", 50).expect("cfg");
    let client = EmbedSpiClient::new(Some(cfg));
    assert!(!client.is_enabled());
    assert!(client.embed_texts(&["hello"]).is_none());
    assert_eq!(RecallMode::Hybrid.as_str(), "deterministic-fallback");
}

#[test]
fn embed_spi_config_debug_redacts_api_key() {
    let secret = "sk-embed-synthetic-9f8e7d6c";
    let cfg = EmbedSpiConfig::from_url("http://127.0.0.1:18082", "mock", 50)
        .expect("cfg")
        .with_api_key(Some(secret.to_string()));
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains(secret), "raw api_key leaked in Debug: {dbg}");
    assert!(dbg.contains("[REDACTED]"), "missing [REDACTED]: {dbg}");
}
