#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fake_dotnet(root: &Path) -> (PathBuf, std::ffi::OsString) {
    let bin = root.join("bin");
    std::fs::create_dir(&bin).expect("create fake bin");
    let fake = bin.join("dotnet");
    std::fs::write(
        &fake,
        b"#!/bin/sh\ni=0\nwhile [ \"$i\" -lt \"${EDGE_LINES:-1}\" ]; do\n  printf 'DOTNET_STDOUT_%03d %s\\n' \"$i\" 'out detail repeated repeated repeated repeated'\n  printf 'DOTNET_STDERR_%03d %s\\n' \"$i\" 'err detail repeated repeated repeated repeated' >&2\n  i=$((i + 1))\ndone\nexit \"${EDGE_EXIT:-0}\"\n",
    )
    .expect("write fake dotnet");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700))
        .expect("chmod fake dotnet");
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&inherited)))
        .expect("construct PATH");
    (fake, path)
}

fn run_direct(fake: &Path, lines: &str, exit: &str) -> Output {
    Command::new(fake)
        .arg("build")
        .env("EDGE_LINES", lines)
        .env("EDGE_EXIT", exit)
        .output()
        .expect("direct fake dotnet")
}

fn rtk_dotnet(root: &Path, path: &std::ffi::OsStr, lines: &str, exit: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rtk"));
    command
        .env("PATH", path)
        .env("EDGE_LINES", lines)
        .env("EDGE_EXIT", exit)
        .env("RTK_TRACK", "0")
        .env("RTK_TELEMETRY_DISABLED", "1")
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .args(["dotnet", "build"]);
    command
}

#[test]
fn unavailable_recovery_preserves_valid_utf8_dotnet_channels() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (fake, path) = fake_dotnet(temp.path());
    let direct = run_direct(&fake, "2", "0");
    let wrapped = rtk_dotnet(temp.path(), &path, "2", "0")
        .env("RTK_TEE", "0")
        .output()
        .expect("rtk dotnet build");

    assert_eq!(wrapped.status.code(), direct.status.code());
    assert_eq!(wrapped.stdout, direct.stdout);
    assert_eq!(wrapped.stderr, direct.stderr);
}

#[test]
fn partial_recovery_preserves_valid_utf8_dotnet_channels() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (fake, path) = fake_dotnet(temp.path());
    let tee = temp.path().join("tee");
    let config_dir = temp.path().join("config").join("rtk");
    std::fs::create_dir_all(&config_dir).expect("create config dir");
    std::fs::write(
        config_dir.join("config.toml"),
        format!(
            "[tracking]\nenabled = false\nhistory_days = 90\n\n[telemetry]\nenabled = false\n\n[tee]\nenabled = true\nmode = \"failures\"\nmax_files = 20\nmax_file_size = 600\ndirectory = {:?}\n",
            tee
        ),
    )
    .expect("write config");

    let direct = run_direct(&fake, "20", "1");
    let wrapped = rtk_dotnet(temp.path(), &path, "20", "1")
        .output()
        .expect("rtk dotnet build");

    assert_eq!(wrapped.status.code(), direct.status.code());
    assert_eq!(wrapped.stdout, direct.stdout);
    assert_eq!(wrapped.stderr, direct.stderr);
    let artifacts = std::fs::read_dir(&tee)
        .expect("partial recovery directory")
        .collect::<Result<Vec<_>, _>>()
        .expect("partial recovery entries");
    assert_eq!(artifacts.len(), 1);
    let artifact = std::fs::read(artifacts[0].path()).expect("read partial artifact");
    assert!(artifact
        .windows(b"truncated".len())
        .any(|w| w == b"truncated"));
}
