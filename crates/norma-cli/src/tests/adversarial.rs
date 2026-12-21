use norma_core::AtomValue;

use crate::bench::parse_vm_rss_kib;
use crate::cli::{
    CliValueType, parse_atom_value, parse_loopback_http_url, parse_prefix_ratio_milli,
    resolve_data_dir_with,
};

#[test]
fn parse_prefix_ratio_milli_boundary_values() {
    assert_eq!(
        parse_prefix_ratio_milli(0.0).expect("zero ratio should be accepted"),
        0
    );
    assert_eq!(
        parse_prefix_ratio_milli(0.8).expect("upper bound ratio should be accepted"),
        800
    );

    let invalid = [
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        -0.001,
        0.801,
        1.01,
    ];
    for value in invalid {
        assert!(
            parse_prefix_ratio_milli(value).is_err(),
            "expected error for ratio {value:?}"
        );
    }
}

#[test]
fn parse_atom_value_edge_cases() {
    let max_str = i64::MAX.to_string();
    let min_str = i64::MIN.to_string();

    assert_eq!(
        parse_atom_value(CliValueType::Int, &max_str).expect("i64::MAX should parse"),
        AtomValue::Int(i64::MAX)
    );
    assert_eq!(
        parse_atom_value(CliValueType::Int, &min_str).expect("i64::MIN should parse"),
        AtomValue::Int(i64::MIN)
    );
    assert!(parse_atom_value(CliValueType::Int, "9999999999999999999999999").is_err());

    assert_eq!(
        parse_atom_value(CliValueType::Bool, "yes").expect("yes should parse true"),
        AtomValue::Bool(true)
    );
    assert_eq!(
        parse_atom_value(CliValueType::Bool, "0").expect("0 should parse false"),
        AtomValue::Bool(false)
    );
    assert!(parse_atom_value(CliValueType::Bool, "maybe").is_err());
    assert!(parse_atom_value(CliValueType::Bool, "2").is_err());

    assert_eq!(
        parse_atom_value(CliValueType::Literal, "").expect("empty literal should parse"),
        AtomValue::Literal(String::new())
    );
    assert!(parse_atom_value(CliValueType::Sym, "").is_err());
    assert!(parse_atom_value(CliValueType::BlobRef, "").is_err());
}

#[test]
fn parse_loopback_http_url_security_boundary() {
    let rejected = [
        "http://example.com:14242",
        "http://192.168.1.1:14242",
        "https://0.0.0.0:14242",
        "ftp://127.0.0.1:14242",
        "https://127.0.0.1:14242",
    ];
    for raw in rejected {
        assert!(
            parse_loopback_http_url(raw).is_err(),
            "expected rejection for non-loopback or invalid url: {raw}"
        );
    }

    assert_eq!(
        parse_loopback_http_url("").expect("empty disables url"),
        None
    );
    assert_eq!(
        parse_loopback_http_url("none").expect("none disables url"),
        None
    );

    let ipv4 = parse_loopback_http_url("http://127.0.0.1:14242")
        .expect("ipv4 loopback url should be accepted");
    assert_eq!(ipv4.as_deref(), Some("http://127.0.0.1:14242"));

    let localhost = parse_loopback_http_url("http://localhost:14242")
        .expect("localhost loopback url should be accepted");
    assert_eq!(localhost.as_deref(), Some("http://localhost:14242"));
}

#[test]
fn resolve_data_dir_missing_env_and_parse_vm_rss_kib_boundaries() {
    assert!(resolve_data_dir_with(Some(std::path::PathBuf::new()), |_| None).is_err());
    let fallback = resolve_data_dir_with(None, |_| None).expect("fallback to cwd/.norma");
    assert!(fallback.ends_with(".norma"));

    assert_eq!(parse_vm_rss_kib(""), None);
    assert_eq!(
        parse_vm_rss_kib("Name:\tnorma\nState:\tR (running)\n"),
        None
    );
    assert_eq!(parse_vm_rss_kib("VmRSS:\n"), None);
    assert_eq!(parse_vm_rss_kib("VmRSS:\tinvalid kB\n"), None);
    assert_eq!(
        parse_vm_rss_kib("Name:\tnorma\nVmRSS:\t   48120 kB\nThreads:\t1\n"),
        Some(48_120)
    );
}
