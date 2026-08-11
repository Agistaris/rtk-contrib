#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn successful_uv_run_keeps_compact_output_when_failure_only_tee_skips_recovery() {
    let temp = tempfile::tempdir().expect("tempdir");
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).expect("create fake bin");
    let fake_uv = bin.join("uv");
    std::fs::write(
        &fake_uv,
        b"#!/bin/sh\ni=0\nwhile [ \"$i\" -lt 80 ]; do\n  printf 'UV_LINE_%02d %s\\n' \"$i\" 'verbose dependency detail repeated repeated repeated repeated repeated repeated'\n  i=$((i + 1))\ndone\n",
    )
    .expect("write fake uv");
    std::fs::set_permissions(&fake_uv, std::fs::Permissions::from_mode(0o700))
        .expect("chmod fake uv");

    let inherited_path = std::env::var_os("PATH").unwrap_or_default();
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&inherited_path)))
            .expect("construct PATH");
    let state = temp.path().join("state");
    let config = temp.path().join("config");

    let output = Command::new(env!("CARGO_BIN_EXE_rtk"))
        .env("PATH", path)
        .env("RTK_TRACK", "0")
        .env("RTK_TELEMETRY_DISABLED", "1")
        .env("XDG_STATE_HOME", &state)
        .env("XDG_CONFIG_HOME", &config)
        .args(["uv", "run", "fixture.py"])
        .output()
        .expect("rtk uv run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(
        stdout.contains("lines omitted"),
        "expected compact output: {stdout}"
    );
    assert!(stdout.contains("UV_LINE_00"));
    assert!(stdout.contains("UV_LINE_79"));
    assert!(
        !stdout.contains("UV_LINE_40"),
        "raw output replaced compact output"
    );
    assert!(
        !stdout.contains("[full output:"),
        "success-only recovery must be absent"
    );
}
