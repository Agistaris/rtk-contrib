#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn successful_mypy_respects_failures_only_tee_mode() {
    let root = tempfile::tempdir().expect("test root");
    let bin_dir = root.path().join("bin");
    let config_home = root.path().join("config");
    let config_dir = config_home.join("rtk");
    let tee_dir = root.path().join("recovery");
    fs::create_dir_all(&bin_dir).expect("create fake bin directory");
    fs::create_dir_all(&config_dir).expect("create config directory");

    let native_output = "Success: no issues found in 1 source file\n".repeat(20);
    let fake_mypy = bin_dir.join("mypy");
    fs::write(
        &fake_mypy,
        format!("#!/bin/sh\nprintf '%s' '{}'\n", native_output),
    )
    .expect("write fake mypy");
    fs::set_permissions(&fake_mypy, fs::Permissions::from_mode(0o700))
        .expect("make fake mypy executable");

    fs::write(
        config_dir.join("config.toml"),
        format!(
            "[tracking]\nenabled = false\nhistory_days = 1\n\n\
             [tee]\nenabled = true\nmode = \"failures\"\nmax_files = 8\n\
             max_file_size = 1048576\ndirectory = {:?}\n\n\
             [telemetry]\nenabled = false\n",
            tee_dir
        ),
    )
    .expect("write isolated RTK config");

    let inherited_path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(bin_dir).chain(std::env::split_paths(&inherited_path)),
    )
    .expect("construct PATH");
    let output = Command::new(env!("CARGO_BIN_EXE_rtk"))
        .args(["mypy", "fixture.py"])
        .env("PATH", path)
        .env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_DATA_HOME", root.path().join("data"))
        .env("RTK_TRACK", "0")
        .env("RTK_TELEMETRY_DISABLED", "1")
        .env_remove("RTK_TEE")
        .env_remove("RTK_TEE_DIR")
        .output()
        .expect("run RTK mypy route");

    assert!(output.status.success());
    assert_eq!(output.stdout, native_output.as_bytes());
    assert!(output.stderr.is_empty());
    let artifact_count = tee_dir
        .read_dir()
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(
        artifact_count, 0,
        "successful mypy created a failure artifact"
    );
}
