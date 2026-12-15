//! `sandbox-run` owns skill output capture. A child may write far more than
//! the display prefix, but the runner must keep draining with bounded memory
//! and still finish the process normally.

use serde_json::Value;
use std::process::Command;

#[test]
fn oversized_child_output_is_bounded_and_the_child_completes() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is unavailable");
        return;
    }
    let workspace = std::env::temp_dir().join(format!("gc-sandbox-output-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&workspace);
    std::fs::create_dir_all(&workspace).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_glass-core"))
        .args([
            "sandbox-run",
            "--",
            "/bin/sh",
            "-c",
            "python3 -c 'import sys; sys.stdout.write(\"x\" * 200000)'",
        ])
        .current_dir(&workspace)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "sandbox-run itself failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["exitCode"], 0);
    assert_eq!(envelope["timedOut"], false);
    let captured = envelope["stdout"].as_str().unwrap();
    assert!(
        captured.contains("… output truncated"),
        "the oversized stream is marked truncated"
    );
    assert!(
        captured.chars().count() <= 25 * 1024,
        "only the bounded display prefix is retained, got {} chars",
        captured.chars().count()
    );
    let _ = std::fs::remove_dir_all(workspace);
}
