#![cfg(unix)]
//! Integration tests for the shared grep/rg compression filter: the GROUP path
//! with context flags (-A/-B/-C) and the safety-net passthrough for flags (some
//! grep-only like -I, some rg-only like --heading/-p) that break the NUL reparse.

use std::process::Command;

fn rtk() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rtk"));
    command
        .env("RTK_TRACK", "0")
        .env("RTK_TELEMETRY_DISABLED", "1");
    command
}

fn rg_available() -> bool {
    Command::new("rg")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn write_temp(content: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("test.txt");
    std::fs::write(&path, content).expect("write");
    (dir, path)
}

fn full_output_path(output: &str) -> std::path::PathBuf {
    let marker = "[full output: ";
    let start = output.find(marker).expect("full-output recovery hint") + marker.len();
    let end = output[start..].find(']').expect("recovery hint terminator") + start;
    std::path::PathBuf::from(&output[start..end])
}

fn always_tee_config(tee_dir: &std::path::Path) -> std::path::PathBuf {
    let config_home = tee_dir.join("config");
    let config_dir = config_home.join("rtk");
    std::fs::create_dir_all(&config_dir).expect("create tee config directory");
    std::fs::write(
        config_dir.join("config.toml"),
        "[tracking]\nenabled = false\nhistory_days = 1\n\n[tee]\nenabled = true\nmode = \"always\"\nmax_files = 64\nmax_file_size = 1048576\n\n[telemetry]\nenabled = false\n",
    )
    .expect("write always-tee config");
    config_home
}

// --- context compression (the gain win) ---

#[test]
fn single_file_context_shown_without_header() {
    if !rg_available() {
        return;
    }
    let long = "x".repeat(120);
    let content =
        format!("before {long}\nMATCH {long}\nafter1 {long}\nafter2 {long}\nend {long}\n");
    let (_dir, path) = write_temp(&content);
    let out = rtk()
        .args(["grep", "-A2", "MATCH", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        !stdout.contains("matches in"),
        "single-file search must not add a grouped header:\n{stdout}"
    );
    assert!(
        stdout.contains("after1") && stdout.contains("after2"),
        "after-context lines must be shown:\n{stdout}"
    );
}

#[test]
fn after_context_uses_dash_separator_for_context_lines() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("MATCH\nafter1\n");
    let out = rtk()
        .args(["grep", "-nA1", "MATCH", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    let has_context_dash = stdout.lines().any(|l| l.contains("-after1"));
    assert!(
        has_context_dash,
        "context lines must use dash separator:\n{stdout}"
    );
}

#[test]
fn fieldless_single_file_context_falls_back_to_exact_native_output() {
    if !rg_available() {
        return;
    }
    let mut content = String::new();
    for i in 0..60 {
        content.push_str(&format!("MATCH {i:02} {}\n", "detail ".repeat(20)));
        content.push_str(&format!("context {i:02} {}\n", "surrounding ".repeat(20)));
    }
    let (_dir, path) = write_temp(&content);
    let args = ["-A1", "MATCH", path.to_str().unwrap()];
    let direct = Command::new("rg").args(args).output().expect("direct rg");
    let wrapped = rtk().arg("rg").args(args).output().expect("rtk rg");

    assert_eq!(wrapped.status.code(), direct.status.code());
    assert_eq!(wrapped.stdout, direct.stdout);
    assert_eq!(wrapped.stderr, direct.stderr);
    assert!(!String::from_utf8_lossy(&wrapped.stdout).contains("Compact search view:"));
}

#[test]
fn capped_single_file_shows_header() {
    if !rg_available() {
        return;
    }
    let filler: String = (0..40).map(|i| format!("w{i} ")).collect();
    let content: String = (0..60).map(|i| format!("foo {i} {filler}\n")).collect();
    let (_dir, path) = write_temp(&content);
    let tee_dir = tempfile::tempdir().expect("tee tempdir");
    let out = rtk()
        .env("XDG_CONFIG_HOME", always_tee_config(tee_dir.path()))
        .env("RTK_TEE_DIR", tee_dir.path())
        .args(["grep", "foo", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stdout.contains("matches in"),
        "header must show once capping compresses:\n{stdout}"
    );
    assert!(
        stdout.contains("incomplete"),
        "capped output must be unmistakably marked incomplete:\n{stdout}"
    );
    assert!(
        stdout.contains("[full output:"),
        "capped output must point to one complete recovery artifact:\n{stdout}"
    );
}

#[test]
fn capped_search_recovers_beginning_middle_and_end_without_rerun() {
    if !rg_available() {
        return;
    }
    let tee_dir = tempfile::tempdir().expect("tee tempdir");
    let mut content = String::new();
    for i in 1..=60 {
        let marker = match i {
            1 => "BEGIN_CANARY",
            30 => "MIDDLE_CANARY",
            60 => "END_CANARY",
            _ => "ordinary",
        };
        content.push_str(&format!("MATCH {i:02} {marker} {}\n", "detail ".repeat(20)));
    }
    let (_dir, path) = write_temp(&content);
    let args = ["-nH", "MATCH", path.to_str().unwrap()];
    let direct = Command::new("rg").args(args).output().expect("direct rg");

    let out = rtk()
        .env("XDG_CONFIG_HOME", always_tee_config(tee_dir.path()))
        .env("RTK_TEE_DIR", tee_dir.path())
        .arg("rg")
        .args(args)
        .output()
        .expect("rtk rg");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let recovery = full_output_path(&stdout);
    let complete = std::fs::read(&recovery).expect("read complete recovery artifact");
    let complete_text = String::from_utf8_lossy(&complete);

    assert!(stdout.contains("BEGIN_CANARY"));
    assert!(!stdout.contains("MIDDLE_CANARY"));
    assert!(!stdout.contains("END_CANARY"));
    assert!(complete_text.contains("BEGIN_CANARY"));
    assert!(complete_text.contains("MIDDLE_CANARY"));
    assert!(complete_text.contains("END_CANARY"));
    assert_eq!(
        complete_text
            .lines()
            .filter(|line| line.contains("MATCH"))
            .count(),
        60
    );
    assert_eq!(complete, direct.stdout);
}

#[test]
fn directory_search_without_line_numbers_stays_compact_and_recoverable() {
    if !rg_available() {
        return;
    }
    let dir = tempfile::tempdir().expect("fixture tempdir");
    let filler: String = (0..40).map(|index| format!("word{index} ")).collect();
    for name in ["alpha.txt", "omega.txt"] {
        let content: String = (0..40)
            .map(|index| format!("MATCH {name} {index:02} {filler}\n"))
            .collect();
        std::fs::write(dir.path().join(name), content).expect("write search fixture");
    }
    let tee_dir = tempfile::tempdir().expect("tee tempdir");
    let direct = Command::new("rg")
        .current_dir(dir.path())
        .args(["MATCH", "."])
        .output()
        .expect("direct directory rg");
    let wrapped = rtk()
        .current_dir(dir.path())
        .env("XDG_CONFIG_HOME", always_tee_config(tee_dir.path()))
        .env("RTK_TEE_DIR", tee_dir.path())
        .args(["rg", "MATCH", "."])
        .output()
        .expect("rtk directory rg");
    let visible = String::from_utf8_lossy(&wrapped.stdout);

    assert_eq!(wrapped.status.code(), direct.status.code());
    assert!(
        visible.contains("[full output:"),
        "directory search should retain a complete recovery artifact:\n{visible}"
    );
    assert!(
        visible.len() < direct.stdout.len(),
        "directory search should remain smaller than native output"
    );
    assert_eq!(
        std::fs::read(full_output_path(&visible)).expect("read directory recovery"),
        direct.stdout
    );
}

#[test]
fn explicit_multi_file_search_with_line_numbers_is_recoverable() {
    if !rg_available() {
        return;
    }
    let dir = tempfile::tempdir().expect("fixture tempdir");
    let filler = "detail ".repeat(30);
    let alpha = dir.path().join("alpha.txt");
    let omega = dir.path().join("omega.txt");
    std::fs::write(
        &alpha,
        (0..40)
            .map(|index| format!("MATCH alpha {index:02} {filler}\n"))
            .collect::<String>(),
    )
    .expect("write alpha");
    std::fs::write(
        &omega,
        (0..40)
            .map(|index| format!("MATCH omega {index:02} {filler}\n"))
            .collect::<String>(),
    )
    .expect("write omega");
    let tee_dir = tempfile::tempdir().expect("tee tempdir");
    let args = [
        "--sort=path",
        "-nH",
        "MATCH",
        alpha.to_str().unwrap(),
        omega.to_str().unwrap(),
    ];
    let direct = Command::new("rg").args(args).output().expect("direct rg");
    let wrapped = rtk()
        .env("XDG_CONFIG_HOME", always_tee_config(tee_dir.path()))
        .env("RTK_TEE_DIR", tee_dir.path())
        .arg("rg")
        .args(args)
        .output()
        .expect("rtk multi-file rg");
    let visible = String::from_utf8_lossy(&wrapped.stdout);

    assert_eq!(wrapped.status.code(), direct.status.code());
    assert!(visible.contains("[full output:"));
    let recovered = std::fs::read(full_output_path(&visible)).expect("read multi-file recovery");
    assert!(
        recovered == direct.stdout,
        "multi-file recovery differed from deterministic native output"
    );
}

#[test]
fn unparseable_search_fallback_executes_the_engine_once() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).expect("create fake bin");
    let fake_rg = bin.join("rg");
    std::fs::write(
        &fake_rg,
        b"#!/bin/sh\nprintf x >> \"$COUNT_FILE\"\nprintf 'unparseable-search-output\\n'\n",
    )
    .expect("write fake rg");
    std::fs::set_permissions(&fake_rg, std::fs::Permissions::from_mode(0o700))
        .expect("chmod fake rg");
    let count = temp.path().join("count");
    let fixture = temp.path().join("fixture.txt");
    std::fs::write(&fixture, b"MATCH\n").expect("write fixture");
    let inherited_path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(bin.clone()).chain(std::env::split_paths(&inherited_path)),
    )
    .expect("construct PATH");

    let wrapped = rtk()
        .env("PATH", path)
        .env("COUNT_FILE", &count)
        .args(["rg", "-nH", "MATCH", fixture.to_str().unwrap()])
        .output()
        .expect("rtk fake rg");

    assert!(wrapped.status.success());
    assert_eq!(wrapped.stdout, b"unparseable-search-output\n");
    assert_eq!(std::fs::read(&count).unwrap(), b"x");
}

#[test]
fn invalid_utf8_search_recovery_is_byte_exact() {
    if !rg_available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = dir.path().join("search.bin");
    let tee_dir = tempfile::tempdir().expect("tee tempdir");
    let mut content = Vec::new();
    for line in 1..=60 {
        content.extend_from_slice(format!("MATCH {line:02} {}", "detail ".repeat(20)).as_bytes());
        if line == 30 {
            content.push(0xff);
        }
        content.push(b'\n');
    }
    std::fs::write(&fixture, content).expect("write binary search fixture");
    let args = ["-a", "-nH", "MATCH", fixture.to_str().unwrap()];
    let direct = Command::new("rg").args(args).output().expect("direct rg");

    let wrapped = rtk()
        .env("XDG_CONFIG_HOME", always_tee_config(tee_dir.path()))
        .env("RTK_TEE_DIR", tee_dir.path())
        .arg("rg")
        .args(args)
        .output()
        .expect("rtk rg");
    let visible = String::from_utf8_lossy(&wrapped.stdout);
    let recovery = full_output_path(&visible);

    assert!(wrapped.status.success());
    assert_eq!(std::fs::read(recovery).unwrap(), direct.stdout);
}

#[test]
fn proxy_search_is_byte_exact_and_exit_faithful() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("alpha MATCH\nbeta MATCH\ngamma\n");
    let args = ["-nH", "MATCH", path.to_str().unwrap()];
    let direct = Command::new("rg").args(args).output().expect("direct rg");
    let proxied = rtk()
        .arg("proxy")
        .arg("rg")
        .args(args)
        .output()
        .expect("rtk proxy rg");

    assert_eq!(proxied.status.code(), direct.status.code());
    assert_eq!(proxied.stdout, direct.stdout);
    assert_eq!(proxied.stderr, direct.stderr);
}

#[test]
fn true_no_match_exits_1() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("hello world\n");
    let out = rtk()
        .args(["grep", "zzzz_no_match_xyz", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");

    assert_eq!(
        out.status.code(),
        Some(1),
        "true no-match must exit 1, not 0"
    );
}

// --- safety net: flags that break the NUL-based reparse ---

#[test]
fn no_line_number_flag_produces_output_not_zero_matches() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("hello world\n");
    let out = rtk()
        .args(["rg", "-N", "hello", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        !stdout.contains("0 matches"),
        "-N output must not be reported as '0 matches':\n{stdout}"
    );
    assert!(
        stdout.contains("hello"),
        "-N output must contain the matching line:\n{stdout}"
    );
}

#[test]
fn no_filename_flag_produces_output_not_zero_matches() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("hello world\n");
    let out = rtk()
        .args(["grep", "-I", "hello", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        !stdout.contains("0 matches"),
        "-I output must not be reported as '0 matches':\n{stdout}"
    );
    assert!(
        stdout.contains("hello"),
        "-I output must contain the matching line:\n{stdout}"
    );
}

#[test]
fn heading_flag_produces_output_not_zero_matches() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("hello world\n");
    let out = rtk()
        .args(["rg", "--heading", "hello", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        !stdout.contains("0 matches"),
        "--heading output must not be reported as '0 matches':\n{stdout}"
    );
    assert!(
        stdout.contains("hello"),
        "--heading output must contain the matching line:\n{stdout}"
    );
}

#[test]
fn pretty_flag_produces_output_not_zero_matches() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("hello world\n");
    let out = rtk()
        .args(["rg", "-p", "hello", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        !stdout.contains("0 matches"),
        "-p output must not be reported as '0 matches':\n{stdout}"
    );
    assert!(
        stdout.contains("hello"),
        "-p output must contain the matching line:\n{stdout}"
    );
}

// --- shape flags: passthrough, no NUL leak ---

#[test]
fn column_flag_output_has_no_nul() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("hello world\n");
    let out = rtk()
        .args(["rg", "--column", "hello", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        !stdout.contains('\u{0}'),
        "--column output must not contain NUL:\n{stdout:?}"
    );
    assert!(
        stdout.contains("hello"),
        "--column output must contain the match:\n{stdout}"
    );
}

// --- token savings (the compression gain) ---

fn count_tokens(s: &str) -> usize {
    s.split_whitespace().count()
}

// Covers #545: grep savings are measured against the real grep output.
#[test]
fn bulky_grep_yields_token_savings() {
    if !rg_available() {
        return;
    }
    let filler: String = (0..50).map(|i| format!("word{i} ")).collect();
    let mut content = String::new();
    for i in 0..60 {
        content.push_str(&format!("MATCH line {i} {filler}\n"));
    }
    let (_dir, path) = write_temp(&content);
    let tee_dir = tempfile::tempdir().expect("tee tempdir");

    let raw = Command::new("grep")
        .args(["-nH", "MATCH", path.to_str().unwrap()])
        .output()
        .expect("rg");
    let raw_tokens = count_tokens(&String::from_utf8_lossy(&raw.stdout));

    let out = rtk()
        .env("XDG_CONFIG_HOME", always_tee_config(tee_dir.path()))
        .env("RTK_TEE_DIR", tee_dir.path())
        .args(["grep", "MATCH", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let rtk_tokens = count_tokens(&String::from_utf8_lossy(&out.stdout));

    let savings = 100.0 - (rtk_tokens as f64 / raw_tokens as f64 * 100.0);
    assert!(
        savings >= 50.0,
        "expected >=50% token savings, got {savings:.1}% (raw={raw_tokens}, rtk={rtk_tokens})"
    );
}

// --- grep-only syntax falls back to system grep (#2543) ---

#[test]
fn grep_only_flags_fall_back_to_system_grep() {
    if !rg_available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.java"), "DRAFT in java\n").expect("write");
    std::fs::write(dir.path().join("b.txt"), "DRAFT in text\n").expect("write");
    let path = dir.path().to_str().unwrap();

    let out = rtk()
        .args(["grep", "-rn", "DRAFT", "--include=*.java", path])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stdout.contains("a.java"),
        "--include=*.java should match the java file:\n{stdout}"
    );
    assert!(
        !stdout.contains("b.txt"),
        "--include=*.java should exclude the txt file:\n{stdout}"
    );
    assert!(
        !stdout.contains("grep failed") && !stdout.contains("unrecognized"),
        "rg-incompatible flag must fall back to grep, not error:\n{stdout}"
    );
}

// --- never-worse guard: small greps must not cost more than plain grep ---

#[test]
fn small_grep_not_worse_than_plain() {
    if !rg_available() {
        return;
    }
    let (_dir, path) = write_temp("foo\n");
    let out = rtk()
        .args(["grep", "foo", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stdout.trim() == "foo",
        "single-file grep must equal plain `grep` (content only, no position/filename):\n{stdout}"
    );
    assert!(
        !stdout.contains("matches in"),
        "header that costs more than raw must be dropped:\n{stdout}"
    );
}

// --- #2543: bundled files-with-matches cluster (-rln / -ln) lists files, not "0 matches" ---

#[test]
fn bundled_files_with_matches_cluster_lists_files() {
    if !rg_available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "TODO alpha\n").expect("write");
    std::fs::write(dir.path().join("b.txt"), "TODO beta\n").expect("write");
    std::fs::write(dir.path().join("c.txt"), "nothing here\n").expect("write");
    let path = dir.path().to_str().unwrap();

    let out = rtk()
        .args(["grep", "-rln", "TODO", path])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        !stdout.contains("0 matches"),
        "-rln must list files, not report a false '0 matches' (#2543):\n{stdout}"
    );
    assert!(
        stdout.contains("a.txt") && stdout.contains("b.txt"),
        "-rln must list every matching file:\n{stdout}"
    );
    assert!(
        !stdout.contains("c.txt"),
        "-rln must not list non-matching files:\n{stdout}"
    );
}

// Binary handling belongs to the requested engine; RTK must not inject `-I` or
// otherwise change native status and channels.
#[test]
fn binary_handling_matches_native_grep() {
    let dir = tempfile::tempdir().expect("tempdir");
    let p = dir.path().join("blob.bin");
    std::fs::write(&p, b"SECRET\x00\x01binary\xff\xfe").expect("write");
    let path = p.to_str().unwrap();

    let direct = Command::new("grep")
        .args(["SECRET", path])
        .output()
        .expect("direct grep");
    let out = rtk().args(["grep", "SECRET", path]).output().expect("rtk");
    assert_eq!(out.status.code(), direct.status.code());
    assert_eq!(out.stdout, direct.stdout);
    assert_eq!(out.stderr, direct.stderr);

    let out = rtk()
        .args(["grep", "-a", "SECRET", path])
        .output()
        .expect("rtk -a");
    assert_eq!(out.status.code(), Some(0), "-a must surface the match");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("SECRET"),
        "-a must show the binary content"
    );
}

// --- line truncation must survive when nothing was capped by count ---

#[test]
fn long_line_is_truncated_even_when_no_match_is_capped() {
    let long = "x".repeat(50_000);
    let content = format!("MATCH {long}\nMATCH short\n");
    let (_dir, path) = write_temp(&content);
    let tee_dir = tempfile::tempdir().expect("tee tempdir");
    let args = ["-n", "MATCH", path.to_str().unwrap()];
    let direct = Command::new("grep")
        .args(args)
        .output()
        .expect("direct grep");

    let out = rtk()
        .env("XDG_CONFIG_HOME", always_tee_config(tee_dir.path()))
        .env("RTK_TEE_DIR", tee_dir.path())
        .arg("grep")
        .args(args)
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stdout.contains("MATCH short"),
        "both matches must still be reported:\n{stdout}"
    );
    // Two matches fit well under --max 200, so nothing is dropped; the win here
    // is the per-line cap, and it must not be discarded for that reason.
    assert!(
        stdout.len() < 5_000,
        "a 50 000-char line must be cut to --max-len, got {} bytes",
        stdout.len()
    );
    assert!(stdout.contains("Compact search view:"));
    let recovery = full_output_path(&stdout);
    assert_eq!(std::fs::read(recovery).unwrap(), direct.stdout);
}

#[test]
fn many_short_matches_keep_the_faithful_baseline() {
    let content = (0..20)
        .map(|i| format!("MATCH line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (_dir, path) = write_temp(&format!("{content}\n"));

    let out = rtk()
        .args(["grep", "-n", "MATCH", path.to_str().unwrap()])
        .output()
        .expect("rtk grep");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        !stdout.contains("matches in"),
        "nothing was capped, so no grouped header belongs here:\n{stdout}"
    );
    for i in 0..20 {
        assert!(
            stdout.contains(&format!("MATCH line {i}")),
            "short matches must survive untouched:\n{stdout}"
        );
    }
}

#[test]
fn search_larger_than_recovery_cap_falls_back_exactly() {
    if !rg_available() {
        return;
    }
    let long = "x".repeat(1_100_000);
    let content = format!("MATCH {long}\n");
    let (_dir, path) = write_temp(&content);
    let tee_dir = tempfile::tempdir().expect("tee tempdir");
    let args = ["-n", "MATCH", path.to_str().unwrap()];
    let direct = Command::new("grep")
        .args(args)
        .output()
        .expect("direct grep");

    let out = rtk()
        .env("XDG_CONFIG_HOME", always_tee_config(tee_dir.path()))
        .env("RTK_TEE_DIR", tee_dir.path())
        .arg("grep")
        .args(args)
        .output()
        .expect("rtk grep");

    assert_eq!(out.status.code(), direct.status.code());
    assert_eq!(out.stdout, direct.stdout);
    assert_eq!(
        std::fs::read_dir(tee_dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(
                |entry| entry.path().extension().and_then(|value| value.to_str()) == Some("log")
            )
            .count(),
        0,
        "an exact fallback must not leave a misleading partial artifact"
    );
}
