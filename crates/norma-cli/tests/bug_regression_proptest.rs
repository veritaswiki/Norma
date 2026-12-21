#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;

struct SplitMix64(u64);

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn temp_data_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "norma_cli_bug_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[test]
fn bug_family8_cli_doctor_and_blake3_ledger_integrity() {
    let bin = env!("CARGO_BIN_EXE_norma");
    let dir = temp_data_dir("fam8");
    let export_path = dir.join("export.jsonl");
    let import_dir = temp_data_dir("fam8_import");

    let mut rng = SplitMix64::new(0xB008_2026_8888_4444);
    for i in 0..4 {
        let val = format!("cli_val_{i}_{:x}", rng.next_u64() & 0xFFFF);
        let out = Command::new(bin)
            .args([
                "--data-dir",
                &dir.to_string_lossy(),
                "assert",
                "--space",
                "cli_sp",
                "--kind",
                "state",
                "--subject",
                "cli_subj",
                "--slot",
                &format!("slot_{i}"),
                "--value",
                &val,
                "--json",
            ])
            .output();
        let Ok(out) = out else {
            panic!("failed to invoke norma assert");
        };
        assert!(
            out.status.success(),
            "norma assert failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let Ok(doc_out) = Command::new(bin)
        .args(["--data-dir", &dir.to_string_lossy(), "doctor", "--json"])
        .output()
    else {
        panic!("failed to invoke norma doctor");
    };
    assert!(
        doc_out.status.success(),
        "norma doctor failed: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc_stdout = String::from_utf8_lossy(&doc_out.stdout);
    assert!(
        doc_stdout.contains("\"healthy\": true") || doc_stdout.contains("\"healthy\":true"),
        "doctor did not report healthy=true: {doc_stdout}"
    );

    let Ok(exp_out) = Command::new(bin)
        .args([
            "--data-dir",
            &dir.to_string_lossy(),
            "export",
            "--format",
            "jsonl",
            "--out",
            &export_path.to_string_lossy(),
        ])
        .output()
    else {
        panic!("failed to invoke norma export");
    };
    assert!(
        exp_out.status.success(),
        "norma export failed: {}",
        String::from_utf8_lossy(&exp_out.stderr)
    );

    let Ok(imp_out) = Command::new(bin)
        .args([
            "--data-dir",
            &import_dir.to_string_lossy(),
            "import",
            "--in",
            &export_path.to_string_lossy(),
        ])
        .output()
    else {
        panic!("failed to invoke norma import");
    };
    assert!(
        imp_out.status.success(),
        "norma import failed: {}",
        String::from_utf8_lossy(&imp_out.stderr)
    );

    let Ok(doc2) = Command::new(bin)
        .args([
            "--data-dir",
            &import_dir.to_string_lossy(),
            "doctor",
            "--json",
        ])
        .output()
    else {
        panic!("failed to invoke norma doctor on imported store");
    };
    assert!(doc2.status.success(), "imported store doctor failed");
}
