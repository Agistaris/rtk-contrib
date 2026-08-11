//! Raw output recovery -- saves unfiltered output to disk on command failure.

use super::constants::RTK_DATA_DIR;
use crate::core::config::Config;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Minimum output size to tee (smaller outputs don't need recovery)
const MIN_TEE_SIZE: usize = 500;

/// Default max files to keep in tee directory
const DEFAULT_MAX_FILES: usize = 20;

/// Default max file size (1MB)
const DEFAULT_MAX_FILE_SIZE: usize = 1_048_576;

/// Distinguishes tee artifacts created by this process. Combined with the PID,
/// this prevents benign concurrent RTK processes from reusing a rotated name.
static TEE_NAME_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn tee_artifact_base(epoch_micros: u128, pid: u32, sequence: u64, slug: &str) -> String {
    // Canonical decimal fields remain unambiguous and collision-safe without
    // spending tokens on forty-plus leading zeroes in every recovery hint.
    format!("rtk_{epoch_micros}_{pid}_{sequence}_{slug}")
}

#[derive(Debug, Clone)]
struct TeeArtifact {
    path: PathBuf,
    complete: bool,
    retained_bytes: usize,
    original_bytes: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct RecoveryHint {
    pub text: String,
    pub complete: bool,
}

/// Sanitize a command slug for use in filenames.
/// Replaces non-alphanumeric chars (except underscore/hyphen) with underscore.
/// Long slugs (usually an embedded file path that duplicates the command the LLM
/// already issued) collapse to a short readable prefix plus a collision-resistant
/// hash, keeping recovery filenames unique but compact — fewer tokens per tee hint.
fn sanitize_slug(slug: &str) -> String {
    let sanitized: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    const MAX_READABLE: usize = 24;
    if sanitized.len() <= MAX_READABLE {
        return sanitized;
    }
    let prefix: String = sanitized.chars().take(8).collect();
    format!("{}_{}", prefix, short_hash(&sanitized))
}

/// First 6 hex chars (24 bits) of the SHA-256 of `s` — a compact, collision-resistant
/// tag. Distinct slugs get distinct tags (~1-in-16M collision), so shortening never
/// makes two different commands share a tee filename (the microsecond epoch, PID, and
/// process-local sequence independently scope each write).
fn short_hash(s: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(s.as_bytes())
        .iter()
        .take(3)
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// Write `content` to a NEW file at `path` with owner-only permissions
/// (`0600` on Unix).
///
/// Uses `create_new` (O_EXCL): the open fails if `path` already exists,
/// including when it is a symlink. This defeats a symlink pre-planted at the
/// predictable artifact name. This matters when a collision or concurrent
/// writer has already claimed a candidate entry.
/// O_EXCL means the truncating open can never follow such a link to clobber an
/// attacker-chosen target. Combined with the `0700` directory, recovered output
/// that may contain credentials stays readable only by the owner. (The previous
/// `std::fs::write` created world-readable `0644` files and followed symlinks.)
///
/// Filenames embed the epoch microsecond. A bounded suffix retry handles any
/// collision while every candidate remains no-clobber.
fn write_file_private(path: &std::path::Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = match crate::core::utils::open_private(
        std::fs::OpenOptions::new().write(true).create_new(true),
        path,
    ) {
        Ok(file) => file,
        Err(_error) if std::fs::symlink_metadata(path).is_ok() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "tee artifact candidate already exists",
            ));
        }
        Err(error) => return Err(error),
    };
    file.write_all(content)
}

/// Get the tee directory, respecting config and env overrides.
fn get_tee_dir(config: &Config) -> Option<PathBuf> {
    // Env var override
    if let Ok(dir) = std::env::var("RTK_TEE_DIR") {
        return admissible_tee_dir(PathBuf::from(dir));
    }

    // Config override
    if let Some(ref dir) = config.tee.directory {
        return admissible_tee_dir(dir.clone());
    }

    // Default: ~/.local/share/rtk/tee/
    dirs::data_local_dir().map(|d| d.join(RTK_DATA_DIR).join("tee"))
}

/// Reject broad or traversal-bearing configurable routes before any directory
/// helper resolves or creates them. An invalid override simply disables the
/// optional artifact; callers retain exact output instead.
fn admissible_tee_dir(path: PathBuf) -> Option<PathBuf> {
    use std::path::Component;

    let mut names_leaf = false;
    for component in path.components() {
        match component {
            Component::ParentDir => return None,
            Component::Normal(_) => names_leaf = true,
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
        }
    }
    names_leaf.then_some(path)
}

fn rtk_artifact_creator_pid(name: &std::ffi::OsStr) -> Option<u32> {
    // Only names created by the hardened writer are eligible for automatic
    // removal. Pre-0.45 `epoch_slug.log` files are intentionally retained:
    // that shape is too broad to distinguish from unrelated files in a custom
    // tee directory without risking deletion of user data.
    let name = name.to_str()?;
    let mut stem = name
        .strip_prefix("rtk_")
        .and_then(|name| name.strip_suffix(".log"))?;

    // Collision retries are emitted canonically as `.1` through `.100`.
    if let Some((base, suffix)) = stem.rsplit_once('.') {
        let Ok(attempt) = suffix.parse::<u32>() else {
            return None;
        };
        if !(1..=100).contains(&attempt) || attempt.to_string() != suffix {
            return None;
        }
        stem = base;
    }

    let mut fields = stem.splitn(4, '_');
    let epoch = fields.next()?;
    let pid = fields.next()?;
    let sequence = fields.next()?;
    let slug = fields.next()?;

    let epoch_value = epoch.parse::<u128>().ok()?;
    let pid_value = pid.parse::<u32>().ok()?;
    let sequence_value = sequence.parse::<u64>().ok()?;
    let valid = epoch_value.to_string() == epoch
        && pid_value.to_string() == pid
        && sequence_value.to_string() == sequence
        && !slug.is_empty()
        && slug.len() <= 24
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    valid.then_some(())?;
    Some(pid_value)
}

fn is_rtk_artifact_name(name: &std::ffi::OsStr) -> bool {
    rtk_artifact_creator_pid(name).is_some()
}

fn is_owned_regular_artifact_path(path: &std::path::Path) -> std::io::Result<bool> {
    let Some(name) = path.file_name() else {
        return Ok(false);
    };
    if !is_rtk_artifact_name(name) {
        return Ok(false);
    }
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // RTK tee artifacts are single-link, current-user-owned, and have no
        // group/other access. Rotation must never unlink an aliased inode.
        let current_uid = current_user_id();
        if metadata.nlink() != 1
            || metadata.uid() != current_uid
            || metadata.permissions().mode() & 0o077 != 0
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn current_user_id() -> u32 {
    // nosemgrep: unsafe-block -- geteuid has no side effects and is thread-safe.
    unsafe { libc::geteuid() }
}

fn is_owned_regular_artifact(entry: &std::fs::DirEntry) -> std::io::Result<bool> {
    is_owned_regular_artifact_path(&entry.path())
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn creator_may_still_emit_hint(pid: u32) -> bool {
    if pid == 0 || pid > libc::pid_t::MAX as u32 {
        return true;
    }
    // Signal zero performs only an existence/permission check. Fail closed on
    // any result other than ESRCH so rotation never races a live producer.
    // nosemgrep: unsafe-block -- kill(pid, 0) sends no signal.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        return true;
    }
    !matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    )
}

#[cfg(not(unix))]
fn creator_may_still_emit_hint(_pid: u32) -> bool {
    // No portable process-liveness primitive is available. Retaining artifacts
    // is safer than emitting a stale recovery hint.
    true
}

/// Rotate only verified RTK-owned regular artifacts whose creator can no longer
/// emit a hint. Unrelated files and artifacts owned by live producers survive.
fn cleanup_old_files_with_liveness<F>(
    dir: &std::path::Path,
    max_files: usize,
    mut creator_is_live: F,
) -> std::io::Result<()>
where
    F: FnMut(u32) -> bool,
{
    let mut entries = Vec::new();
    let mut protected = 0usize;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        match is_owned_regular_artifact(&entry) {
            Ok(true) => {
                let Some(pid) = rtk_artifact_creator_pid(&entry.file_name()) else {
                    continue;
                };
                if creator_is_live(pid) {
                    protected += 1;
                    continue;
                }
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                };
                let modified = metadata.modified()?;
                entries.push((modified, entry.file_name(), entry));
            }
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }

    let eligible_limit = max_files.saturating_sub(protected);
    if entries.len() <= eligible_limit {
        return Ok(());
    }

    // Retain the newest artifacts by the metadata observed in this scan. The
    // filename provides a deterministic tie-break without assuming every
    // historical RTK filename used the current timestamp width.
    entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));

    let to_remove = entries.len() - eligible_limit;
    for (_, _, entry) in entries.iter().take(to_remove) {
        match is_owned_regular_artifact(entry) {
            Ok(true) => match std::fs::remove_file(entry.path()) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            },
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn cleanup_old_files(dir: &std::path::Path, max_files: usize) -> std::io::Result<()> {
    cleanup_old_files_with_liveness(dir, max_files, creator_may_still_emit_hint)
}

/// Check if tee should be skipped based on config, mode, exit code, and size.
/// Returns None if should skip, Some(tee_dir) if should proceed.
fn tee_mode_allows(mode: &TeeMode, exit_code: i32) -> bool {
    match mode {
        TeeMode::Never => false,
        TeeMode::Failures => exit_code != 0,
        TeeMode::Always => true,
    }
}

fn should_tee(
    config: &TeeConfig,
    raw_len: usize,
    exit_code: i32,
    tee_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    if !config.enabled {
        return None;
    }

    if !tee_mode_allows(&config.mode, exit_code) {
        return None;
    }

    if raw_len < MIN_TEE_SIZE {
        return None;
    }

    tee_dir
}

/// Create or validate the configured tee leaf. Existing ancestors are never
/// chmodded, and the shared helper refuses symlink/non-directory components.
fn create_tee_dir(tee_dir: &std::path::Path) -> std::io::Result<()> {
    crate::core::utils::create_private_dir(tee_dir)
}

/// Write raw output to a tee file in the given directory.
/// Returns artifact metadata on success.
/// Write raw output to a tee file in the given directory, preserving filesystem
/// failures for focused validation.
fn try_write_tee_file(
    raw: &str,
    command_slug: &str,
    tee_dir: &std::path::Path,
    max_file_size: usize,
    max_files: usize,
) -> std::io::Result<Option<TeeArtifact>> {
    if max_file_size == 0 {
        return Ok(None);
    }

    // Truncate at max_file_size without crossing a UTF-8 boundary. Reserve
    // space for the marker so the configured cap bounds the complete artifact,
    // not only its retained raw prefix.
    let complete = raw.len() <= max_file_size;
    let (content, retained_bytes) = if complete {
        (raw.as_bytes().to_vec(), raw.len())
    } else {
        let marker_budget = format!(
            "\n\n--- truncated: retained {} of {} bytes ---",
            max_file_size,
            raw.len()
        )
        .len();
        let mut boundary = max_file_size.saturating_sub(marker_budget).min(raw.len());
        while boundary > 0 && !raw.is_char_boundary(boundary) {
            boundary -= 1;
        }
        let marker = format!(
            "\n\n--- truncated: retained {} of {} bytes ---",
            boundary,
            raw.len()
        );
        let mut content = raw.as_bytes()[..boundary].to_vec();
        if marker.len() <= max_file_size {
            content.extend_from_slice(marker.as_bytes());
        }
        (content, boundary)
    };

    publish_tee_artifact(
        &content,
        command_slug,
        tee_dir,
        max_files,
        complete,
        retained_bytes,
        raw.len(),
    )
}

fn try_write_complete_tee_bytes(
    raw: &[u8],
    command_slug: &str,
    tee_dir: &std::path::Path,
    max_file_size: usize,
    max_files: usize,
) -> std::io::Result<Option<TeeArtifact>> {
    if raw.len() > max_file_size {
        return Ok(None);
    }
    publish_tee_artifact(
        raw,
        command_slug,
        tee_dir,
        max_files,
        true,
        raw.len(),
        raw.len(),
    )
}

fn publish_tee_artifact(
    content: &[u8],
    command_slug: &str,
    tee_dir: &std::path::Path,
    max_files: usize,
    complete: bool,
    retained_bytes: usize,
    original_bytes: usize,
) -> std::io::Result<Option<TeeArtifact>> {
    if max_files == 0 {
        return Ok(None);
    }

    let tee_dir = crate::core::utils::absolute_private_path(tee_dir)?;
    create_tee_dir(&tee_dir)?;

    let slug = sanitize_slug(command_slug);
    let slug = if slug.is_empty() {
        "output".to_string()
    } else {
        slug
    };
    let epoch_micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(std::io::Error::other)?
        .as_micros();
    let sequence = TEE_NAME_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let base = tee_artifact_base(epoch_micros, std::process::id(), sequence, &slug);

    // PID + process-local sequence makes names unique across benign concurrent
    // writers. The suffix retry retains no-clobber behavior if an entry was
    // pre-planted or a PID/sequence name is unexpectedly reused.
    let mut filepath = tee_dir.join(format!("{base}.log"));
    let mut attempt = 0u32;
    loop {
        match write_file_private(&filepath, content) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                attempt += 1;
                filepath = tee_dir.join(format!("{base}.{attempt}.log"));
            }
            Err(error) => return Err(error),
        }
    }

    // Rotate only artifacts whose producer has exited. A live producer may be
    // holding a hint string that has not reached stdout yet, so deleting any of
    // its artifacts would make a newly emitted recovery path stale.
    if let Err(error) = cleanup_old_files(&tee_dir, max_files) {
        let _ = std::fs::remove_file(&filepath);
        return Err(error);
    }

    // A concurrent rotation may have removed this artifact. Never return a
    // recovery path that no longer exists.
    match is_owned_regular_artifact_path(&filepath) {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }

    Ok(Some(TeeArtifact {
        path: filepath,
        complete,
        retained_bytes,
        original_bytes,
    }))
}

/// Write raw output to a tee file, retaining the historical optional API used
/// by command callers while the checked path above remains directly testable.
fn write_tee_file(
    raw: &str,
    command_slug: &str,
    tee_dir: &std::path::Path,
    max_file_size: usize,
    max_files: usize,
) -> Option<TeeArtifact> {
    try_write_tee_file(raw, command_slug, tee_dir, max_file_size, max_files)
        .ok()
        .flatten()
}

fn tee_artifact(raw: &str, command_slug: &str, exit_code: i32) -> Option<TeeArtifact> {
    // Check RTK_TEE=0 env override (disable)
    if std::env::var("RTK_TEE").ok().as_deref() == Some("0") {
        return None;
    }

    let config = Config::load().ok()?;
    let tee_dir = get_tee_dir(&config)?;

    let tee_dir = should_tee(&config.tee, raw.len(), exit_code, Some(tee_dir))?;

    write_tee_file(
        raw,
        command_slug,
        &tee_dir,
        config.tee.max_file_size,
        config.tee.max_files,
    )
}

fn display_path(path: &std::path::Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Ok(relative) = path.strip_prefix(&home) {
            return format!("~/{}", relative.display());
        }
    }
    path.display().to_string()
}

fn needs_shell_quoting(path: &str) -> bool {
    path.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '\'' | '"'
                    | '\\'
                    | '$'
                    | '`'
                    | '!'
                    | '#'
                    | '&'
                    | '('
                    | ')'
                    | ';'
                    | '<'
                    | '>'
                    | '?'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '|'
                    | '*'
            )
    })
}

fn escape_double_quoted_path(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '\\' | '"' | '$' | '`') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

fn display_shell_path(path: &std::path::Path) -> String {
    let display = display_path(path);
    if !needs_shell_quoting(&display) {
        return display;
    }

    if let Some(relative) = display.strip_prefix("~/") {
        let relative = relative.replace(std::path::MAIN_SEPARATOR, "/");
        return format!("\"$HOME/{}\"", escape_double_quoted_path(&relative));
    }

    format!("\"{}\"", escape_double_quoted_path(&display))
}

fn format_hint(artifact: &TeeArtifact) -> RecoveryHint {
    if artifact.complete {
        RecoveryHint {
            text: format!("[full output: {}]", display_shell_path(&artifact.path)),
            complete: true,
        }
    } else {
        RecoveryHint {
            text: format!(
                "[partial output: {}; retained {} of {} bytes]",
                display_shell_path(&artifact.path),
                artifact.retained_bytes,
                artifact.original_bytes
            ),
            complete: false,
        }
    }
}

pub(crate) fn tee_recovery_hint(
    raw: &str,
    command_slug: &str,
    exit_code: i32,
) -> Option<RecoveryHint> {
    let artifact = tee_artifact(raw, command_slug, exit_code)?;
    Some(format_hint(&artifact))
}

/// Convenience: tee + format hint in one call.
/// Returns hint string if file was written, None if skipped.
pub fn tee_and_hint(raw: &str, command_slug: &str, exit_code: i32) -> Option<String> {
    tee_recovery_hint(raw, command_slug, exit_code).map(|hint| hint.text)
}

fn force_tee_artifact(content: &str, command_slug: &str) -> Option<TeeArtifact> {
    if std::env::var("RTK_TEE").ok().as_deref() == Some("0") {
        return None;
    }

    if content.is_empty() {
        return None;
    }

    let config = Config::load().ok()?;

    if !config.tee.enabled {
        return None;
    }
    let tee_dir = get_tee_dir(&config)?;

    write_tee_file(
        content,
        command_slug,
        &tee_dir,
        config.tee.max_file_size,
        config.tee.max_files,
    )
}

/// Returns an honestly labeled full or partial output hint.
pub fn force_tee_hint(raw: &str, command_slug: &str) -> Option<String> {
    let artifact = force_tee_artifact(raw, command_slug)?;
    Some(format_hint(&artifact).text)
}

/// Retain arbitrary child-output bytes exactly and return a complete recovery
/// hint. This is used by bounded native capture paths that must not UTF-8 decode
/// authoritative output before publishing it.
pub fn force_tee_complete_hint_bytes(
    raw: &[u8],
    command_slug: &str,
    exit_code: i32,
) -> Option<String> {
    if std::env::var("RTK_TEE").ok().as_deref() == Some("0") || raw.is_empty() {
        return None;
    }

    let config = Config::load().ok()?;
    if !config.tee.enabled
        || !tee_mode_allows(&config.tee.mode, exit_code)
        || raw.len() > config.tee.max_file_size
    {
        return None;
    }
    let tee_dir = get_tee_dir(&config)?;
    let artifact = try_write_complete_tee_bytes(
        raw,
        command_slug,
        &tee_dir,
        config.tee.max_file_size,
        config.tee.max_files,
    )
    .ok()??;
    Some(format_hint(&artifact).text)
}

/// Returns a complete tail hint or an explicitly partial recovery hint.
pub fn force_tee_tail_hint(
    content: &str,
    command_slug: &str,
    line_offset: usize,
) -> Option<String> {
    let artifact = force_tee_artifact(content, command_slug)?;
    if artifact.complete {
        Some(format!(
            "[see remaining: tail -n +{} {}]",
            line_offset,
            display_shell_path(&artifact.path)
        ))
    } else {
        Some(format!(
            "[partial recovery: tail -n +{} {}; retained {} of {} bytes]",
            line_offset,
            display_shell_path(&artifact.path),
            artifact.retained_bytes,
            artifact.original_bytes
        ))
    }
}

/// TeeMode controls when tee writes files.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TeeMode {
    #[default]
    Failures,
    Always,
    Never,
}

/// Configuration for the tee feature.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TeeConfig {
    pub enabled: bool,
    pub mode: TeeMode,
    pub max_files: usize,
    pub max_file_size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<PathBuf>,
}

impl Default for TeeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: TeeMode::default(),
            max_files: DEFAULT_MAX_FILES,
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            directory: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_sanitize_slug() {
        assert_eq!(sanitize_slug("cargo_test"), "cargo_test");
        assert_eq!(sanitize_slug("cargo test"), "cargo_test");
        assert_eq!(sanitize_slug("cargo-test"), "cargo-test");
        assert_eq!(sanitize_slug("go/test/./pkg"), "go_test___pkg");
        // Long slugs (embedded paths) collapse to a readable prefix + hash, staying short.
        let long = format!("grep_0_{}", "a".repeat(50));
        let short = sanitize_slug(&long);
        assert!(
            short.len() < 24,
            "long slug should shorten, got '{}'",
            short
        );
        assert!(
            short.starts_with("grep_0_a"),
            "keeps a readable prefix, got '{}'",
            short
        );
        // Deterministic, and different slugs never collide onto the same filename.
        assert_eq!(sanitize_slug(&long), short);
        let other = sanitize_slug(&format!("grep_1_{}", "a".repeat(50)));
        assert_ne!(other, short, "distinct slugs must not collide");
    }

    #[test]
    fn test_should_tee_disabled() {
        let config = TeeConfig {
            enabled: false,
            ..TeeConfig::default()
        };
        let dir = PathBuf::from("/tmp/tee");
        assert!(should_tee(&config, 1000, 1, Some(dir)).is_none());
    }

    #[test]
    fn test_should_tee_never_mode() {
        let config = TeeConfig {
            mode: TeeMode::Never,
            ..TeeConfig::default()
        };
        let dir = PathBuf::from("/tmp/tee");
        assert!(should_tee(&config, 1000, 1, Some(dir)).is_none());
    }

    #[test]
    fn test_should_tee_skip_small_output() {
        let config = TeeConfig::default();
        let dir = PathBuf::from("/tmp/tee");
        // Below MIN_TEE_SIZE (500)
        assert!(should_tee(&config, 100, 1, Some(dir)).is_none());
    }

    #[test]
    fn test_should_tee_skip_success_in_failures_mode() {
        let config = TeeConfig::default(); // mode = Failures
        let dir = PathBuf::from("/tmp/tee");
        assert!(should_tee(&config, 1000, 0, Some(dir)).is_none());
    }

    #[test]
    fn test_should_tee_proceed_on_failure() {
        let config = TeeConfig::default(); // mode = Failures
        let dir = PathBuf::from("/tmp/tee");
        assert!(should_tee(&config, 1000, 1, Some(dir)).is_some());
    }

    #[test]
    fn test_should_tee_always_mode_success() {
        let config = TeeConfig {
            mode: TeeMode::Always,
            ..TeeConfig::default()
        };
        let dir = PathBuf::from("/tmp/tee");
        assert!(should_tee(&config, 1000, 0, Some(dir)).is_some());
    }

    #[test]
    fn test_write_tee_file_creates_file() {
        let tmpdir = tempfile::tempdir().unwrap();
        let content = "error: test failed\n".repeat(50);
        let result = write_tee_file(
            &content,
            "cargo_test",
            tmpdir.path(),
            DEFAULT_MAX_FILE_SIZE,
            20,
        );
        assert!(result.is_some());

        let artifact = result.unwrap();
        assert!(artifact.complete);
        assert_eq!(artifact.retained_bytes, content.len());
        assert_eq!(artifact.original_bytes, content.len());
        assert!(artifact.path.exists());
        let written = fs::read_to_string(&artifact.path).unwrap();
        assert!(written.contains("error: test failed"));
    }

    #[test]
    fn complete_byte_writer_preserves_non_utf8_content() {
        let tmpdir = tempfile::tempdir().unwrap();
        let raw = b"begin\xff\0end\n";
        let artifact = try_write_complete_tee_bytes(
            raw,
            "search_complete",
            tmpdir.path(),
            DEFAULT_MAX_FILE_SIZE,
            20,
        )
        .unwrap()
        .expect("complete byte artifact");

        assert!(artifact.complete);
        assert_eq!(artifact.original_bytes, raw.len());
        assert_eq!(fs::read(artifact.path).unwrap(), raw);
    }

    // Tee output can contain secrets, so the dir must be 0700 and files 0600.
    #[cfg(unix)]
    #[test]
    fn test_tee_file_and_dir_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path().join("tee");

        create_tee_dir(&dir).expect("tee directory created");
        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "tee dir must be 0700, got {:o}", dir_mode);

        let content = "secret token output\n".repeat(50);
        let artifact = write_tee_file(&content, "curl", &dir, DEFAULT_MAX_FILE_SIZE, 20).unwrap();
        let file_mode = fs::metadata(&artifact.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            file_mode, 0o600,
            "tee file must be 0600, got {:o}",
            file_mode
        );
    }

    // O_EXCL must refuse a pre-planted symlink and never follow it to clobber
    // the link's victim. This is the core of the symlink-hardening fix.
    #[cfg(unix)]
    #[test]
    fn test_write_file_private_refuses_symlink() {
        use std::os::unix::fs::symlink;
        let tmpdir = tempfile::tempdir().unwrap();
        let victim = tmpdir.path().join("victim.txt");
        fs::write(&victim, "DO NOT TOUCH").unwrap();

        let link = tmpdir.path().join("1234_curl.log");
        symlink(&victim, &link).unwrap();

        let err = write_file_private(&link, b"attacker-redirected secrets").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        // Victim untouched: the write never followed the symlink.
        assert_eq!(fs::read_to_string(&victim).unwrap(), "DO NOT TOUCH");
    }

    // O_EXCL refuses an existing regular file too (no clobber).
    #[test]
    fn test_write_file_private_refuses_existing_file() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("1234_curl.log");
        fs::write(&path, "original").unwrap();

        let err = write_file_private(&path, b"replacement").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&path).unwrap(), "original");
    }

    // Two tees with the same slug must never clobber each other. The
    // AlreadyExists retry path picks a fresh name.
    #[test]
    fn test_write_tee_file_never_clobbers_same_slug() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let content = "error output\n".repeat(50);

        let p1 = write_tee_file(&content, "cargo_test", dir, DEFAULT_MAX_FILE_SIZE, 50)
            .unwrap()
            .path;
        let p2 = write_tee_file(&content, "cargo_test", dir, DEFAULT_MAX_FILE_SIZE, 50)
            .unwrap()
            .path;

        assert_ne!(p1, p2, "second tee must not reuse the first file");
        assert!(p1.exists() && p2.exists());
    }

    #[test]
    fn test_write_tee_file_concurrent_same_slug_is_lossless() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = std::sync::Arc::new(tmpdir.path().to_path_buf());
        let handles: Vec<_> = (0..32)
            .map(|i| {
                let dir = std::sync::Arc::clone(&dir);
                std::thread::spawn(move || {
                    let content = format!("concurrent artifact {i}\n").repeat(40);
                    let artifact =
                        write_tee_file(&content, "same_slug", &dir, DEFAULT_MAX_FILE_SIZE, 64)
                            .unwrap();
                    (artifact.path, content)
                })
            })
            .collect();

        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        let unique: std::collections::HashSet<_> =
            results.iter().map(|(path, _)| path.clone()).collect();
        assert_eq!(unique.len(), results.len());
        for (path, expected) in results {
            assert_eq!(fs::read_to_string(path).unwrap(), expected);
        }
    }

    #[test]
    fn test_write_tee_file_zero_rotation_limit_skips_artifact() {
        let tmpdir = tempfile::tempdir().unwrap();
        let result = write_tee_file(
            &"output\n".repeat(100),
            "test",
            tmpdir.path(),
            DEFAULT_MAX_FILE_SIZE,
            0,
        );
        assert!(result.is_none());
        assert_eq!(fs::read_dir(tmpdir.path()).unwrap().count(), 0);
    }

    #[test]
    #[cfg(unix)]
    fn test_write_tee_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let tmpdir = tempfile::tempdir().unwrap();
        let tee_dir = tmpdir.path().join("tee");
        let artifact = write_tee_file(
            "secret output\n",
            "grep",
            &tee_dir,
            DEFAULT_MAX_FILE_SIZE,
            20,
        )
        .expect("tee file written");

        let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&artifact.path), 0o600, "tee file must be owner-only");
        assert_eq!(mode(&tee_dir), 0o700, "tee dir must be owner-only");
    }

    #[test]
    fn test_write_tee_file_truncation() {
        let tmpdir = tempfile::tempdir().unwrap();
        let big_output = "x".repeat(2000);
        // Set max_file_size to 1000 bytes
        let result = write_tee_file(&big_output, "test", tmpdir.path(), 1000, 20);
        assert!(result.is_some());

        let artifact = result.unwrap();
        assert!(!artifact.complete);
        assert!(artifact.retained_bytes < 1000);
        assert_eq!(artifact.original_bytes, 2000);
        let content = fs::read_to_string(&artifact.path).unwrap();
        assert!(content.contains(&format!(
            "--- truncated: retained {} of 2000 bytes ---",
            artifact.retained_bytes
        )));
        assert!(content.len() <= 1000);
    }

    #[test]
    fn test_write_tee_file_truncation_utf8_boundary() {
        let tmpdir = tempfile::tempdir().unwrap();
        // Create a string where the truncation point falls inside a multi-byte char.
        // Japanese chars are 3 bytes each in UTF-8.
        // 332 chars * 3 bytes = 996 bytes, then one more = 999 bytes.
        // With max_file_size=998, the cut falls mid-character.
        let japanese = "\u{6F22}".repeat(333); // 999 bytes of 3-byte chars
        assert_eq!(japanese.len(), 999);

        // Truncate at 998 — falls in the middle of the 333rd character
        let result = write_tee_file(&japanese, "test_utf8", tmpdir.path(), 998, 20);
        assert!(result.is_some());

        let artifact = result.unwrap();
        assert!(!artifact.complete);
        assert_eq!(artifact.retained_bytes % 3, 0);
        let content = fs::read_to_string(&artifact.path).unwrap();
        assert!(content.contains(&format!(
            "--- truncated: retained {} of 999 bytes ---",
            artifact.retained_bytes
        )));
        assert!(content.len() <= 998);
        assert!(content.starts_with(&"\u{6F22}".repeat(artifact.retained_bytes / 3)));
    }

    #[test]
    fn test_write_tee_file_truncation_emoji() {
        let tmpdir = tempfile::tempdir().unwrap();
        // Emoji are 4 bytes each in UTF-8
        let emojis = "\u{1F600}".repeat(100); // 400 bytes
        assert_eq!(emojis.len(), 400);

        // Truncate at 201 — falls mid-emoji (4-byte boundary is at 200, 204)
        let result = write_tee_file(&emojis, "test_emoji", tmpdir.path(), 201, 20);
        assert!(result.is_some());

        let artifact = result.unwrap();
        assert!(!artifact.complete);
        assert_eq!(artifact.retained_bytes % 4, 0);
        let content = fs::read_to_string(&artifact.path).unwrap();
        assert!(content.contains(&format!(
            "--- truncated: retained {} of 400 bytes ---",
            artifact.retained_bytes
        )));
        assert!(content.len() <= 201);
        let target = "\u{1F600}".repeat(artifact.retained_bytes / 4);
        assert!(content.starts_with(&target));
    }

    #[test]
    fn test_cleanup_old_files() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();

        // Create 25 owner-only current-schema RTK artifacts plus an unrelated log.
        for i in 0..25 {
            let filename = format!(
                "{}.log",
                tee_artifact_base(1_000_000 + i, 42, i as u64, "test")
            );
            write_file_private(&dir.join(&filename), b"content").unwrap();
        }
        let unrelated = dir.join("application.log");
        fs::write(&unrelated, "keep me").unwrap();

        cleanup_old_files_with_liveness(dir, 20, |_| false).unwrap();

        let remaining: Vec<_> = fs::read_dir(dir).unwrap().filter_map(|e| e.ok()).collect();
        assert_eq!(remaining.len(), 21);
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "keep me");

        // Oldest 5 should be removed
        for i in 0..5 {
            let filename = format!(
                "{}.log",
                tee_artifact_base(1_000_000 + i, 42, i as u64, "test")
            );
            assert!(!dir.join(&filename).exists());
        }
        // Newest 20 should remain
        for i in 5..25 {
            let filename = format!(
                "{}.log",
                tee_artifact_base(1_000_000 + i, 42, i as u64, "test")
            );
            assert!(dir.join(&filename).exists());
        }
    }

    #[test]
    fn test_artifact_name_requires_exact_current_writer_schema() {
        let base = tee_artifact_base(1, 2, 3, "build-log");
        assert!(is_rtk_artifact_name(std::ffi::OsStr::new(&format!(
            "{base}.log"
        ))));
        assert!(is_rtk_artifact_name(std::ffi::OsStr::new(&format!(
            "{base}.1.log"
        ))));
        assert!(is_rtk_artifact_name(std::ffi::OsStr::new(&format!(
            "{base}.100.log"
        ))));
        assert_eq!(
            rtk_artifact_creator_pid(std::ffi::OsStr::new(&format!("{base}.log"))),
            Some(2)
        );

        for lookalike in [
            "rtk_2026_tax.log",
            "rtk_1_2_3_build-log.0.log",
            "rtk_1_2_3_build-log.01.log",
            "rtk_01_2_3_build-log.log",
            "rtk_1_02_3_build-log.log",
            "rtk_1_2_03_build-log.log",
            "rtk_1_2_3_slug-that-is-longer-than-24.log",
        ] {
            assert!(!is_rtk_artifact_name(std::ffi::OsStr::new(lookalike)));
        }
    }

    #[test]
    fn test_cleanup_preserves_owner_private_rtk_lookalike() {
        let tmpdir = tempfile::tempdir().unwrap();
        let lookalike = tmpdir.path().join("rtk_2026_tax.log");
        write_file_private(&lookalike, b"private notes").unwrap();

        cleanup_old_files(tmpdir.path(), 0).unwrap();

        assert_eq!(fs::read_to_string(lookalike).unwrap(), "private notes");
    }

    #[test]
    fn test_cleanup_preserves_ambiguous_legacy_artifact_name() {
        let tmpdir = tempfile::tempdir().unwrap();
        let legacy = tmpdir.path().join("1700000000_build.log");
        write_file_private(&legacy, b"legacy").unwrap();

        cleanup_old_files(tmpdir.path(), 0).unwrap();

        assert_eq!(fs::read_to_string(legacy).unwrap(), "legacy");
    }

    #[test]
    fn test_generated_artifact_names_are_compact_and_distinct() {
        let first = tee_artifact_base(1_786_471_508_994_521, 42, 2, "log");
        let second = tee_artifact_base(1_786_471_508_994_521, 42, 10, "log");
        assert_eq!(first, "rtk_1786471508994521_42_2_log");
        assert_ne!(first, second);
        assert!(first.len() < 40);
    }

    #[cfg(unix)]
    #[test]
    fn test_cleanup_preserves_symlink_and_victim() {
        use std::os::unix::fs::symlink;

        let tmpdir = tempfile::tempdir().unwrap();
        let victim = tmpdir.path().join("victim.log");
        fs::write(&victim, "unchanged").unwrap();
        let link = tmpdir
            .path()
            .join(format!("{}.log", tee_artifact_base(1, 2, 3, "redirect")));
        symlink(&victim, &link).unwrap();
        let owned = tmpdir
            .path()
            .join(format!("{}.log", tee_artifact_base(2, 2, 4, "owned")));
        write_file_private(&owned, b"owned").unwrap();

        cleanup_old_files(tmpdir.path(), 0).unwrap();

        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(victim).unwrap(), "unchanged");
    }

    #[cfg(unix)]
    #[test]
    fn test_cleanup_preserves_hardlinked_rtk_artifact() {
        let tmpdir = tempfile::tempdir().unwrap();
        let artifact = tmpdir
            .path()
            .join(format!("{}.log", tee_artifact_base(1, 2, 3, "hardlinked")));
        let alias = tmpdir.path().join("alias.log");
        write_file_private(&artifact, b"unchanged").unwrap();
        fs::hard_link(&artifact, &alias).unwrap();

        cleanup_old_files(tmpdir.path(), 0).unwrap();

        assert_eq!(fs::read_to_string(&artifact).unwrap(), "unchanged");
        assert_eq!(fs::read_to_string(&alias).unwrap(), "unchanged");
    }

    #[test]
    fn test_format_hint() {
        let path = PathBuf::from("/tmp/rtk/tee/123_cargo_test.log");
        let artifact = TeeArtifact {
            path,
            complete: true,
            retained_bytes: 100,
            original_bytes: 100,
        };
        let hint = format_hint(&artifact);
        assert!(hint.complete);
        assert!(hint.text.starts_with("[full output: "));
        assert!(hint.text.ends_with(']'));
        assert!(hint.text.contains("123_cargo_test.log"));
    }

    #[test]
    fn test_format_hint_never_labels_truncated_artifact_full() {
        let artifact = TeeArtifact {
            path: PathBuf::from("/tmp/rtk/tee/123_large.log"),
            complete: false,
            retained_bytes: 1000,
            original_bytes: 2000,
        };
        let hint = format_hint(&artifact);
        assert!(!hint.complete);
        assert!(hint.text.starts_with("[partial output: "));
        assert!(hint.text.contains("retained 1000 of 2000 bytes"));
        assert!(!hint.text.contains("[full output:"));
    }

    #[test]
    fn test_display_shell_path_preserves_simple_paths() {
        let path = PathBuf::from("/tmp/rtk/tee/123_cargo_test.log");
        assert_eq!(display_shell_path(&path), "/tmp/rtk/tee/123_cargo_test.log");
    }

    #[test]
    fn test_display_shell_path_quotes_paths_with_spaces() {
        let path = PathBuf::from("/tmp/rtk/Application Support/123_go_test.log");
        assert_eq!(
            display_shell_path(&path),
            "\"/tmp/rtk/Application Support/123_go_test.log\""
        );
    }

    #[test]
    fn test_display_shell_path_quotes_backslashes() {
        let path = PathBuf::from(r"/tmp/rtk/tee/path\segment.log");
        assert_eq!(
            display_shell_path(&path),
            r#""/tmp/rtk/tee/path\\segment.log""#
        );
    }

    #[test]
    fn test_display_shell_path_uses_home_var_for_home_paths_with_spaces() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let path = home
            .join("Library")
            .join("Application Support")
            .join("rtk")
            .join("tee")
            .join("123_go_test.log");

        assert_eq!(
            display_shell_path(&path),
            "\"$HOME/Library/Application Support/rtk/tee/123_go_test.log\""
        );
    }

    #[test]
    fn test_format_hint_avoids_backslash_escaped_whitespace() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let path = home
            .join("Library")
            .join("Application Support")
            .join("rtk")
            .join("tee")
            .join("123_go_test.log");
        let artifact = TeeArtifact {
            path,
            complete: true,
            retained_bytes: 100,
            original_bytes: 100,
        };
        let hint = format_hint(&artifact);

        assert_eq!(
            hint.text,
            "[full output: \"$HOME/Library/Application Support/rtk/tee/123_go_test.log\"]"
        );
        assert!(
            !hint.text.contains("\\ "),
            "hint should not encourage backslash-escaped whitespace"
        );
    }

    #[test]
    fn test_tee_config_default() {
        let config = TeeConfig::default();
        assert!(config.enabled);
        assert_eq!(config.mode, TeeMode::Failures);
        assert_eq!(config.max_files, 20);
        assert_eq!(config.max_file_size, 1_048_576);
        assert!(config.directory.is_none());
    }

    #[test]
    fn test_tee_config_deserialize() {
        let toml_str = r#"
enabled = true
mode = "always"
max_files = 10
max_file_size = 524288
directory = "/tmp/rtk-tee"
"#;
        let config: TeeConfig = toml::from_str(toml_str).unwrap();
        assert!(config.enabled);
        assert_eq!(config.mode, TeeMode::Always);
        assert_eq!(config.max_files, 10);
        assert_eq!(config.max_file_size, 524288);
        assert_eq!(config.directory, Some(PathBuf::from("/tmp/rtk-tee")));

        // Round-trip
        let serialized = toml::to_string_pretty(&config).unwrap();
        let deserialized: TeeConfig = toml::from_str(&serialized).unwrap();
        assert_eq!(deserialized.mode, TeeMode::Always);
        assert_eq!(deserialized.max_files, 10);
    }

    #[test]
    fn test_tee_mode_serde() {
        // Test all modes via JSON
        let mode: TeeMode = serde_json::from_str(r#""always""#).unwrap();
        assert_eq!(mode, TeeMode::Always);

        let mode: TeeMode = serde_json::from_str(r#""failures""#).unwrap();
        assert_eq!(mode, TeeMode::Failures);

        let mode: TeeMode = serde_json::from_str(r#""never""#).unwrap();
        assert_eq!(mode, TeeMode::Never);
    }

    #[test]
    fn test_force_tee_hint_skip_empty() {
        let hint = force_tee_hint("", "test_cmd");
        assert!(hint.is_none(), "Should skip empty content");
    }

    #[test]
    fn test_force_tee_hint_respects_env_disable() {
        // When RTK_TEE=0, force_tee_hint should return None
        std::env::set_var("RTK_TEE", "0");
        let large_output = "x".repeat(1000);
        let hint = force_tee_hint(&large_output, "test_cmd");
        std::env::remove_var("RTK_TEE");
        assert!(hint.is_none(), "Should respect RTK_TEE=0");
    }

    #[test]
    fn test_force_tee_tail_hint_skip_empty() {
        let hint = force_tee_tail_hint("", "test_cmd", 22);
        assert!(hint.is_none(), "Should skip empty content");
    }

    #[test]
    fn test_force_tee_tail_hint_format() {
        let path = std::path::PathBuf::from("/tmp/rtk/tee/123_docker_images.log");
        let display = display_path(&path);
        let hint = format!("[see remaining: tail -n +{} {}]", 22, display);
        assert!(hint.starts_with("[see remaining: tail -n +22 "));
        assert!(hint.ends_with(']'));
        assert!(hint.contains("123_docker_images.log"));
    }
}
