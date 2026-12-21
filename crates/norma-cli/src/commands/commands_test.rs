use norma_core::Anchor;

use super::data::compute_lease_anchor;
use super::{emit_output, err_arg, err_chk};
use crate::error::CliError;

#[test]
fn compute_lease_anchor_validates_zero_and_saturates_overflow() {
    assert_eq!(compute_lease_anchor(1_000, None).expect("none"), None);
    assert!(matches!(
        compute_lease_anchor(1_000, Some(0)),
        Err(CliError::InvalidArgument(m)) if m.contains("--lease-seconds")
    ));
    assert_eq!(
        compute_lease_anchor(1_000, Some(60)).expect("60s"),
        Some(Anchor::LeaseUntilMs { unix_ms: 61_000 })
    );
    assert_eq!(
        compute_lease_anchor(1_000, Some(u64::MAX)).expect("u64 max"),
        Some(Anchor::LeaseUntilMs { unix_ms: i64::MAX })
    );
    assert_eq!(
        compute_lease_anchor(i64::MAX - 500, Some(10)).expect("near max"),
        Some(Anchor::LeaseUntilMs { unix_ms: i64::MAX })
    );
}

#[test]
fn emit_output_and_error_helpers() {
    let mut called = 0usize;
    emit_output(false, &42u32, |v| {
        assert_eq!(*v, 42);
        called += 1;
    })
    .expect("human output");
    assert_eq!(called, 1);

    assert!(matches!(err_arg("bad"), CliError::InvalidArgument(m) if m == "bad"));
    assert!(matches!(err_chk("fail"), CliError::CheckFailed(m) if m == "fail"));
}
