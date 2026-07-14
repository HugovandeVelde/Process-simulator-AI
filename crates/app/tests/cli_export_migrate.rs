//! CLI integration tests for the `--export-learnings` / `--migrate-learnings`
//! flag paths in `main()`.
//!
//! These spawn the actual built binary (via Cargo's `CARGO_BIN_EXE_*`) with
//! Chroma + Ollama pointed at a dead local port. The binary degrades to a
//! disabled Chroma store and both flag paths print an "unavailable" message and
//! exit non-zero — WITHOUT ever binding the web-server port, so this can never
//! collide with a running dev server.

use std::process::Command;

/// Build a `Command` for the binary under test with both backends pointed at a
/// guaranteed-dead local port (127.0.0.1:1 → connection refused, fails fast).
fn binary_with_dead_backends() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_process-simulator"));
    cmd.env("CHROMA_URL", "http://127.0.0.1:1")
        .env("OLLAMA_URL", "http://127.0.0.1:1")
        // Disable the on-disk decision cache so the run touches no shared state.
        .env("PS_AGENTIC_CACHE_DIR", "off");
    cmd
}

#[test]
fn export_learnings_exits_nonzero_when_chroma_unavailable() {
    let output = binary_with_dead_backends()
        .arg("--export-learnings")
        .output()
        .expect("failed to spawn binary");

    // Chroma is unreachable → store is None → the export branch exits with 1.
    assert!(
        !output.status.success(),
        "expected non-zero exit when Chroma is unavailable; status={:?}",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("[export]"),
        "expected an [export] diagnostic on stderr, got: {stderr}"
    );
}

#[test]
fn migrate_learnings_exits_nonzero_when_chroma_unavailable() {
    let output = binary_with_dead_backends()
        .arg("--migrate-learnings")
        .output()
        .expect("failed to spawn binary");

    assert!(
        !output.status.success(),
        "expected non-zero exit when Chroma is unavailable; status={:?}",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("[migrate]"),
        "expected a [migrate] diagnostic on stderr, got: {stderr}"
    );
}

#[test]
fn conflicting_flags_are_rejected_at_parse_time() {
    // clap's `conflicts_with` should reject both flags before any work runs.
    let output = binary_with_dead_backends()
        .arg("--export-learnings")
        .arg("--migrate-learnings")
        .output()
        .expect("failed to spawn binary");
    assert!(!output.status.success());
}
