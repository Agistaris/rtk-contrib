//! Utility functions for text processing and command execution.
//!
//! Provides common helpers used across rtk commands:
//! - ANSI color code stripping
//! - Text truncation
//! - Command execution with error context

use anyhow::{Context, Result};
use regex::Regex;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;
use std::sync::OnceLock;

/// Truncates a string to `max_len` characters, appending `...` if needed.
///
/// # Arguments
/// * `s` - The string to truncate
/// * `max_len` - Maximum length before truncation (minimum 3 to include "...")
///
/// # Examples
/// ```
/// use rtk::utils::truncate;
/// assert_eq!(truncate("hello world", 8), "hello...");
/// assert_eq!(truncate("hi", 10), "hi");
/// ```
pub fn truncate(s: &str, max_len: usize) -> String {
    let char_count = s.chars().count();
    if char_count <= max_len {
        s.to_string()
    } else if max_len < 3 {
        // If max_len is too small, just return "..."
        "...".to_string()
    } else {
        format!("{}...", s.chars().take(max_len - 3).collect::<String>())
    }
}

/// Strip ANSI escape codes (colors, styles) from a string.
///
/// # Arguments
/// * `text` - Text potentially containing ANSI escape codes
///
/// # Examples
/// ```
/// use rtk::utils::strip_ansi;
/// let colored = "\x1b[31mError\x1b[0m";
/// assert_eq!(strip_ansi(colored), "Error");
/// ```
pub fn strip_ansi(text: &str) -> String {
    static ANSI_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]").unwrap());

    ANSI_RE.replace_all(text, "").to_string()
}

/// Executes a command and returns cleaned stdout/stderr.
///
/// # Arguments
/// * `cmd` - Command to execute (e.g., "eslint")
/// * `args` - Command arguments
///
/// # Returns
/// `(stdout: String, stderr: String, exit_code: i32)`
/// Formats a token count with K/M suffixes for readability.
///
/// # Arguments
/// * `n` - Number of tokens
///
/// # Returns
/// Formatted string (e.g., "1.2M", "59.2K", "694")
///
/// # Examples
/// ```
/// use rtk::utils::format_tokens;
/// assert_eq!(format_tokens(1_234_567), "1.2M");
/// assert_eq!(format_tokens(59_234), "59.2K");
/// assert_eq!(format_tokens(694), "694");
/// ```
pub fn format_tokens(n: usize) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        format!("{}", n)
    }
}

/// Formats a USD amount with adaptive precision.
///
/// # Arguments
/// * `amount` - Amount in dollars
///
/// # Returns
/// Formatted string with $ prefix
///
/// # Examples
/// ```
/// use rtk::utils::format_usd;
/// assert_eq!(format_usd(1234.567), "$1234.57");
/// assert_eq!(format_usd(12.345), "$12.35");
/// assert_eq!(format_usd(0.123), "$0.12");
/// assert_eq!(format_usd(0.0096), "$0.0096");
/// ```
pub fn format_usd(amount: f64) -> String {
    if !amount.is_finite() {
        return "$0.00".to_string();
    }
    if amount >= 0.01 {
        format!("${:.2}", amount)
    } else {
        format!("${:.4}", amount)
    }
}

/// Format cost-per-token as $/MTok (e.g., "$3.86/MTok")
///
/// # Arguments
/// * `cpt` - Cost per token (not per million tokens)
///
/// # Returns
/// Formatted string like "$3.86/MTok"
///
/// # Examples
/// ```
/// use rtk::utils::format_cpt;
/// assert_eq!(format_cpt(0.000003), "$3.00/MTok");
/// assert_eq!(format_cpt(0.0000038), "$3.80/MTok");
/// assert_eq!(format_cpt(0.00000386), "$3.86/MTok");
/// ```
pub fn format_cpt(cpt: f64) -> String {
    if !cpt.is_finite() || cpt <= 0.0 {
        return "$0.00/MTok".to_string();
    }
    let cpt_per_million = cpt * 1_000_000.0;
    format!("${:.2}/MTok", cpt_per_million)
}

/// Join items into a newline-separated string, appending an overflow hint when total > max.
///
/// # Examples
/// ```
/// use rtk::utils::join_with_overflow;
/// let items = vec!["a".to_string(), "b".to_string()];
/// assert_eq!(join_with_overflow(&items, 5, 3, "items"), "a\nb\n... +2 more items");
/// assert_eq!(join_with_overflow(&items, 2, 3, "items"), "a\nb");
/// ```
pub fn join_with_overflow(items: &[String], total: usize, max: usize, label: &str) -> String {
    let mut out = items.join("\n");
    if total > max {
        out.push_str(&format!("\n… +{} more {}", total - max, label));
    }
    out
}

/// Truncate an ISO 8601 datetime string to just the date portion (first 10 chars).
///
/// # Examples
/// ```
/// use rtk::utils::truncate_iso_date;
/// assert_eq!(truncate_iso_date("2024-01-15T10:30:00Z"), "2024-01-15");
/// assert_eq!(truncate_iso_date("2024-01-15"), "2024-01-15");
/// assert_eq!(truncate_iso_date("short"), "short");
/// ```
pub fn truncate_iso_date(date: &str) -> &str {
    if date.len() >= 10 {
        &date[..10]
    } else {
        date
    }
}

/// Format a confirmation message: "ok \<action\> \<detail\>"
/// Used for write operations (merge, create, comment, edit, etc.)
///
/// # Examples
/// ```
/// use rtk::utils::ok_confirmation;
/// assert_eq!(ok_confirmation("merged", "#42"), "ok merged #42");
/// assert_eq!(ok_confirmation("created", "PR #5 https://..."), "ok created PR #5 https://...");
/// ```
pub fn ok_confirmation(action: &str, detail: &str) -> String {
    if detail.is_empty() {
        format!("ok {}", action)
    } else {
        format!("ok {} {}", action, detail)
    }
}

/// Extract exit code from a process output. Returns the actual exit code, or
/// `128 + signal` per Unix convention when terminated by a signal (no exit code
/// available). Falls back to 1 on non-Unix platforms.
pub fn exit_code_from_output(output: &std::process::Output, label: &str) -> i32 {
    match output.status.code() {
        Some(code) => code,
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = output.status.signal() {
                    eprintln!("[rtk] {}: process terminated by signal {}", label, sig);
                    return 128 + sig;
                }
            }
            eprintln!("[rtk] {}: process terminated by signal", label);
            1
        }
    }
}

/// Extract exit code from an ExitStatus (for `.status()` calls, not `.output()`).
/// Returns the actual exit code, or `128 + signal` per Unix convention when
/// terminated by a signal. Falls back to 1 on non-Unix platforms.
pub fn exit_code_from_status(status: &std::process::ExitStatus, label: &str) -> i32 {
    match status.code() {
        Some(code) => code,
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = status.signal() {
                    eprintln!("[rtk] {}: process terminated by signal {}", label, sig);
                    return 128 + sig;
                }
            }
            eprintln!("[rtk] {}: process terminated by signal", label);
            1
        }
    }
}

/// Return the last `n` lines of output with a label, for use as a fallback
/// when filter parsing fails. Logs a diagnostic to stderr.
pub fn fallback_tail(output: &str, label: &str, n: usize) -> String {
    eprintln!(
        "[rtk] {}: output format not recognized, showing last {} lines",
        label, n
    );
    let lines: Vec<&str> = output.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

/// Create or validate an owner-controlled directory.
///
/// Existing ancestors are only validated: their modes are never changed. Missing
/// components are created owner-only and tightened through a no-follow handle.
/// Existing requested directories may retain read/execute bits but must be
/// owned by the current user and not group/other-writable. Symlink and
/// non-directory components are refused; newly created leaves are 0700.
/// On non-Unix targets, the same type checks apply but Unix mode bits do not.
pub fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::path::Component;

    // Validate the caller's lexical route completely before resolving or
    // creating anything. This prevents `missing/../leaf` from leaving the
    // `missing` prefix behind and keeps empty/dot/root routes from selecting a
    // broad existing directory such as the current checkout.
    let mut lexical_leaf = false;
    for component in path.components() {
        match component {
            Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "private directory path may not contain '..'",
                ));
            }
            Component::Normal(_) => lexical_leaf = true,
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
        }
    }
    if !lexical_leaf {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "private directory path must name a leaf",
        ));
    }
    let path = absolute_private_path(path)?;

    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => current.push(component.as_os_str()),
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "private directory path may not contain '..'",
                ));
            }
            Component::Normal(part) => {
                current.push(part);
            }
        }

        match fs::symlink_metadata(&current) {
            Ok(metadata) => validate_private_directory_component(&current, &path, &metadata)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(&current) {
                    Ok(()) => set_owner_only(&current, 0o700)?,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        let metadata = fs::symlink_metadata(&current)?;
                        validate_private_directory_component(&current, &path, &metadata)?;
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }

    Ok(())
}

/// Resolve one private-state pathname against the current directory exactly
/// once so validation and later opens share the same absolute anchor.
pub fn absolute_private_path(path: &std::path::Path) -> std::io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn validate_private_directory_component(
    component: &std::path::Path,
    requested_leaf: &std::path::Path,
    metadata: &fs::Metadata,
) -> std::io::Result<()> {
    validate_directory(component, metadata)?;
    if component == requested_leaf {
        validate_owner(component, metadata)?;
        validate_private_parent_mode(component, metadata)
    } else {
        validate_trusted_ancestor(component, metadata)
    }
}

/// Validate an existing owner-private regular file without opening or mutating
/// it. This is safe for live SQLite sidecars, which may be memory-mapped by a
/// concurrent process and must not be opened or chmodded as a post-hoc repair.
pub fn validate_private_file(path: &std::path::Path) -> std::io::Result<()> {
    let path = absolute_private_path(path)?;
    validate_directory_chain(path.parent().unwrap_or_else(|| std::path::Path::new(".")))?;
    let metadata = fs::symlink_metadata(&path)?;
    validate_regular_file(&path, &metadata)?;
    validate_private_file_mode(&path, &metadata)
}

/// Open a file owner-only (0600 on Unix), applied at creation so content is
/// never briefly readable under a permissive umask. Creation is exclusive, and
/// existing targets must already satisfy the complete private-file contract.
/// Existing permissions are never repaired because opening with truncate/write
/// options could otherwise mutate the file before its privacy defect is known.
/// On non-Unix targets, creation remains exclusive but Unix mode bits do not apply.
pub fn open_private(
    opts: &mut fs::OpenOptions,
    path: &std::path::Path,
) -> std::io::Result<fs::File> {
    let path = absolute_private_path(path)?;
    validate_directory_chain(path.parent().unwrap_or_else(|| std::path::Path::new(".")))?;
    let create_new = match fs::symlink_metadata(&path) {
        Ok(_) => {
            validate_private_file(&path)?;
            false
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => return Err(error),
    };

    if create_new {
        opts.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let file = opts.open(&path)?;
    let metadata = file.metadata()?;
    validate_regular_file(&path, &metadata)?;
    if create_new {
        set_file_owner_only(&file, 0o600)?;
    }
    validate_private_file_mode(&path, &file.metadata()?)?;
    Ok(file)
}

/// Validate that every existing component is a real directory and cannot be
/// replaced by another user. Root-owned and current-user-owned ancestors are
/// trusted when they are not group/other writable; sticky shared ancestors
/// such as `/tmp` are also permitted. The selected leaf must be current-user
/// owned and not group/other writable. No mode is changed.
pub fn validate_directory_chain(path: &std::path::Path) -> std::io::Result<()> {
    use std::path::Component;

    let path = absolute_private_path(path)?;
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => current.push(component.as_os_str()),
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "private path may not contain '..'",
                ));
            }
            Component::Normal(part) => current.push(part),
        }
        let metadata = fs::symlink_metadata(&current)?;
        validate_directory(&current, &metadata)?;
        validate_trusted_ancestor(&current, &metadata)?;
    }
    let metadata = fs::symlink_metadata(&path)?;
    validate_directory(&path, &metadata)?;
    validate_owner(&path, &metadata)?;
    validate_private_parent_mode(&path, &metadata)
}

#[cfg(unix)]
fn validate_trusted_ancestor(
    path: &std::path::Path,
    metadata: &fs::Metadata,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let owner = metadata.uid();
    let current_user = effective_user_id();
    if !trusted_ancestor_owner(path, owner, current_user, metadata.mode()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "private directory ancestor is controlled by another user: {}",
                path.display()
            ),
        ));
    }

    let mode = metadata.mode();
    if mode & 0o022 != 0 && mode & 0o1000 == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "private directory ancestor is writable without sticky protection: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn trusted_ancestor_owner(
    path: &std::path::Path,
    owner: u32,
    current_user: u32,
    mode: u32,
) -> bool {
    if owner == 0 || owner == current_user {
        return true;
    }

    // An unprivileged user namespace reports unmapped host-root-owned paths as
    // its configured overflow UID. Require both that exact owner and proof that
    // host UID 0 is absent from this namespace's UID map before admitting only
    // the two structurally protected system ancestors used by evaluation.
    user_namespace_overflow_owner(owner)
        && (path == std::path::Path::new("/")
            || path == std::path::Path::new("/tmp") && mode & 0o1000 != 0)
}

#[cfg(target_os = "linux")]
fn user_namespace_overflow_owner(owner: u32) -> bool {
    let Ok(overflow) = fs::read_to_string("/proc/sys/kernel/overflowuid") else {
        return false;
    };
    let Ok(uid_map) = fs::read_to_string("/proc/self/uid_map") else {
        return false;
    };
    user_namespace_overflow_owner_from(owner, &overflow, &uid_map)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn user_namespace_overflow_owner(_owner: u32) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn user_namespace_overflow_owner_from(owner: u32, overflow: &str, uid_map: &str) -> bool {
    let Ok(overflow_uid) = overflow.trim().parse::<u32>() else {
        return false;
    };
    if owner != overflow_uid {
        return false;
    }

    let mut saw_mapping = false;
    for line in uid_map.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 3 {
            return false;
        }
        let (Ok(_inside_start), Ok(outside_start), Ok(length)) = (
            fields[0].parse::<u64>(),
            fields[1].parse::<u64>(),
            fields[2].parse::<u64>(),
        ) else {
            return false;
        };
        if length == 0 {
            return false;
        }
        let Some(_outside_end) = outside_start.checked_add(length) else {
            return false;
        };
        saw_mapping = true;
        if outside_start == 0 {
            return false;
        }
    }
    saw_mapping
}

#[cfg(not(unix))]
fn validate_trusted_ancestor(
    _path: &std::path::Path,
    _metadata: &fs::Metadata,
) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn validate_private_parent_mode(
    path: &std::path::Path,
    metadata: &fs::Metadata,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    if metadata.mode() & 0o022 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "private directory is writable by group or others: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_private_parent_mode(
    _path: &std::path::Path,
    _metadata: &fs::Metadata,
) -> std::io::Result<()> {
    Ok(())
}

fn validate_directory(path: &std::path::Path, metadata: &fs::Metadata) -> std::io::Result<()> {
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "private directory component is not a directory: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn validate_regular_file(path: &std::path::Path, metadata: &fs::Metadata) -> std::io::Result<()> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "private file target is not a regular file: {}",
                path.display()
            ),
        ));
    }
    validate_owner(path, metadata)?;
    validate_single_link(path, metadata)
}

#[cfg(unix)]
fn validate_single_link(path: &std::path::Path, metadata: &fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if metadata.nlink() != 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("private file has multiple hard links: {}", path.display()),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_single_link(_path: &std::path::Path, _metadata: &fs::Metadata) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn validate_private_file_mode(
    path: &std::path::Path,
    metadata: &fs::Metadata,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if metadata.mode() & 0o077 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "private file is accessible by group or others: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_private_file_mode(
    _path: &std::path::Path,
    _metadata: &fs::Metadata,
) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn validate_owner(path: &std::path::Path, metadata: &fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if metadata.uid() != effective_user_id() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "private path is not owned by the current user: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn effective_user_id() -> u32 {
    // nosemgrep: unsafe-block -- geteuid has no side effects and is thread-safe.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn validate_owner(_path: &std::path::Path, _metadata: &fs::Metadata) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_file_owner_only(file: &fs::File, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_file_owner_only(_file: &fs::File, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_owner_only(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let metadata = fs::symlink_metadata(path)?;
    validate_directory(path, &metadata)?;
    validate_owner(path, &metadata)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let opened_metadata = file.metadata()?;
    validate_directory(path, &opened_metadata)?;
    validate_owner(path, &opened_metadata)?;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_owner_only(path: &std::path::Path, _mode: u32) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    validate_directory(path, &metadata)
}

/// Build a Command for Ruby tools, auto-detecting bundle exec.
/// Uses `bundle exec <tool>` when a Gemfile exists (transitive deps like rake
/// won't appear in the Gemfile but still need bundler for version isolation).
pub fn ruby_exec(tool: &str) -> Command {
    if std::path::Path::new("Gemfile").exists() {
        let mut c = Command::new("bundle");
        c.arg("exec").arg(tool);
        return c;
    }
    Command::new(tool)
}

/// Count whitespace-delimited tokens in text. Used by filter tests to verify
/// token savings claims.
#[cfg(test)]
pub fn count_tokens(text: &str) -> usize {
    text.split_whitespace().count()
}

/// Detect the package manager used in the current directory.
/// Returns "pnpm", "yarn", or "npm" based on lockfile presence.
///
/// # Examples
/// ```no_run
/// use rtk::utils::detect_package_manager;
/// let pm = detect_package_manager();
/// // Returns "pnpm" if pnpm-lock.yaml exists, "yarn" if yarn.lock, else "npm"
/// ```
#[allow(dead_code)]
pub fn detect_package_manager() -> &'static str {
    if std::path::Path::new("pnpm-lock.yaml").exists() {
        "pnpm"
    } else if std::path::Path::new("yarn.lock").exists() {
        "yarn"
    } else {
        "npm"
    }
}

/// Build a Command using the detected package manager's exec mechanism.
/// Returns a Command ready to have tool-specific args appended.
pub fn package_manager_exec(tool: &str) -> Command {
    if tool_exists(tool) {
        resolved_command(tool)
    } else {
        let pm = detect_package_manager();
        match pm {
            "pnpm" => {
                let mut c = resolved_command("pnpm");
                c.arg("exec").arg("--").arg(tool);
                c
            }
            "yarn" => {
                let mut c = resolved_command("yarn");
                c.arg("exec").arg("--").arg(tool);
                c
            }
            _ => {
                let mut c = resolved_command("npx");
                c.arg("--no-install").arg("--").arg(tool);
                c
            }
        }
    }
}

/// Resolve a binary name to its full path, honoring PATHEXT on Windows.
///
/// On Windows, Node.js tools are installed as `.CMD`/`.BAT`/`.PS1` shims.
/// Rust's `std::process::Command::new()` does NOT honor PATHEXT, so
/// `Command::new("vitest")` fails even when `vitest.CMD` is on PATH.
///
/// This function uses the `which` crate to perform proper PATH+PATHEXT resolution.
///
/// # Arguments
/// * `name` - Binary name (e.g., "vitest", "eslint", "tsc")
///
/// # Returns
/// Full path to the resolved binary, or error if not found.
pub fn resolve_binary(name: &str) -> Result<PathBuf> {
    which::which(name).context(format!("Binary '{}' not found on PATH", name))
}

/// Create a `Command` with PATHEXT-aware binary resolution.
///
/// Drop-in replacement for `Command::new(name)` that works on Windows
/// with `.CMD`/`.BAT`/`.PS1` wrappers.
///
/// Falls back to `Command::new(name)` if resolution fails, so native
/// commands (git, cargo) still work even if `which` can't find them.
///
/// # Arguments
/// * `name` - Binary name (e.g., "vitest", "eslint")
///
/// # Returns
/// A `Command` configured with the resolved binary path.
pub fn resolved_command(name: &str) -> Command {
    match resolve_binary(name) {
        Ok(path) => Command::new(path),
        Err(e) => {
            // On Windows, resolution failure likely means a .CMD/.BAT wrapper
            // wasn't found — always warn so users have a signal.
            // On Unix, this is less common; only log in debug builds.
            if cfg!(any(target_os = "windows", debug_assertions)) {
                eprintln!(
                    "rtk: Failed to resolve '{}' via PATH, falling back to direct exec: {}",
                    name, e
                );
            }

            Command::new(name)
        }
    }
}

/// Return Composer bin directories in precedence order.
///
/// Composer allows overriding the default `vendor/bin` via `COMPOSER_BIN_DIR`
/// or `composer.json` `config.bin-dir`. Keep the default as a fallback so we
/// continue recognizing the common layout even when the repo is not configured.
pub fn composer_bin_dirs() -> Vec<PathBuf> {
    // Resolution depends only on the process's env + cwd composer.json, both
    // constant for a single rtk invocation. The rewrite hot path queries this
    // several times per command segment, so read the file once and cache.
    static CACHE: OnceLock<Vec<PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let env_bin_dir = std::env::var("COMPOSER_BIN_DIR").ok();
            let composer_json = fs::read_to_string("composer.json").ok();
            composer_bin_dirs_from(env_bin_dir.as_deref(), composer_json.as_deref())
        })
        .clone()
}

pub fn composer_tool_paths(tool: &str) -> Vec<PathBuf> {
    composer_bin_dirs()
        .into_iter()
        .map(|dir| dir.join(tool))
        .collect()
}

fn composer_bin_dirs_from(env_bin_dir: Option<&str>, composer_json: Option<&str>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Some(dir) = env_bin_dir
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| composer_json.and_then(read_composer_bin_dir))
    {
        dirs.push(dir);
    }

    let default_dir = PathBuf::from("vendor/bin");
    if !dirs.iter().any(|dir| dir == &default_dir) {
        dirs.push(default_dir);
    }

    dirs
}

fn read_composer_bin_dir(composer_json: &str) -> Option<PathBuf> {
    let parsed: Value = serde_json::from_str(composer_json).ok()?;
    let bin_dir = parsed.get("config")?.get("bin-dir")?.as_str()?.trim();
    if bin_dir.is_empty() {
        None
    } else {
        Some(PathBuf::from(bin_dir))
    }
}

/// Check if a tool exists on PATH (PATHEXT-aware on Windows).
///
/// Replaces manual `Command::new("which").arg(tool)` checks that fail on Windows.
pub fn tool_exists(name: &str) -> bool {
    which::which(name).is_ok()
}

/// Extract short name from AWS ARN.
/// Example: `arn:aws:ecs:region:acct:service/cluster/name` -> `name`
/// For simple ARNs like `arn:aws:iam::123:user/alice`, returns `alice`.
pub fn shorten_arn(arn: &str) -> &str {
    // ARNs use "/" or ":" as separators. Try "/" first (service/cluster/name pattern),
    // then fall back to ":" for Lambda/IAM ARNs.
    let slash_result = arn.rsplit('/').next().unwrap_or(arn);
    // If rsplit('/') returned the whole string (no '/' found), try ':'
    if slash_result == arn {
        arn.rsplit(':').next().unwrap_or(arn)
    } else {
        slash_result
    }
}

/// Convert bytes to human-readable format (KB, MB, GB, TB).
/// Used for S3 object sizes.
pub fn human_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    const TB: u64 = GB * 1024;

    if bytes >= TB {
        format!("{:.1} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_truncate_short_string() {
        assert_eq!(truncate("hello", 10), "hello");
    }

    #[test]
    fn test_truncate_long_string() {
        let result = truncate("hello world", 8);
        assert_eq!(result, "hello...");
    }

    #[test]
    fn test_truncate_exact_length() {
        assert_eq!(truncate("hello", 5), "hello");
    }

    #[test]
    fn test_truncate_edge_case() {
        // max_len < 3 returns just "..."
        assert_eq!(truncate("hello", 2), "...");
        // When string length equals max_len, return as is
        assert_eq!(truncate("abc", 3), "abc");
        // When string is longer and max_len is exactly 3, return "..."
        assert_eq!(truncate("hello world", 3), "...");
    }

    #[test]
    fn test_composer_bin_dirs_use_default_when_unconfigured() {
        assert_eq!(
            composer_bin_dirs_from(None, None),
            vec![PathBuf::from("vendor/bin")]
        );
    }

    #[test]
    fn test_composer_bin_dirs_prefer_env_override() {
        let composer_json = r#"{"config":{"bin-dir":"tools/bin"}}"#;
        assert_eq!(
            composer_bin_dirs_from(Some("custom/bin"), Some(composer_json)),
            vec![PathBuf::from("custom/bin"), PathBuf::from("vendor/bin")]
        );
    }

    #[test]
    fn test_composer_bin_dirs_read_composer_config() {
        let composer_json = r#"{"config":{"bin-dir":"tools/bin"}}"#;
        assert_eq!(
            composer_bin_dirs_from(None, Some(composer_json)),
            vec![PathBuf::from("tools/bin"), PathBuf::from("vendor/bin")]
        );
    }

    #[test]
    fn test_strip_ansi_simple() {
        let input = "\x1b[31mError\x1b[0m";
        assert_eq!(strip_ansi(input), "Error");
    }

    #[test]
    fn test_strip_ansi_multiple() {
        let input = "\x1b[1m\x1b[32mSuccess\x1b[0m\x1b[0m";
        assert_eq!(strip_ansi(input), "Success");
    }

    #[test]
    fn test_strip_ansi_no_codes() {
        assert_eq!(strip_ansi("plain text"), "plain text");
    }

    #[test]
    fn test_strip_ansi_complex() {
        let input = "\x1b[32mGreen\x1b[0m normal \x1b[31mRed\x1b[0m";
        assert_eq!(strip_ansi(input), "Green normal Red");
    }

    #[test]
    fn test_format_tokens_millions() {
        assert_eq!(format_tokens(1_234_567), "1.2M");
        assert_eq!(format_tokens(12_345_678), "12.3M");
    }

    #[test]
    fn test_format_tokens_thousands() {
        assert_eq!(format_tokens(59_234), "59.2K");
        assert_eq!(format_tokens(1_000), "1.0K");
    }

    #[test]
    fn test_format_tokens_small() {
        assert_eq!(format_tokens(694), "694");
        assert_eq!(format_tokens(0), "0");
    }

    #[test]
    fn test_format_usd_large() {
        assert_eq!(format_usd(1234.567), "$1234.57");
        assert_eq!(format_usd(1000.0), "$1000.00");
    }

    #[test]
    fn test_format_usd_medium() {
        assert_eq!(format_usd(12.345), "$12.35");
        assert_eq!(format_usd(0.99), "$0.99");
    }

    #[test]
    fn test_format_usd_small() {
        assert_eq!(format_usd(0.0096), "$0.0096");
        assert_eq!(format_usd(0.0001), "$0.0001");
    }

    #[test]
    fn test_format_usd_edge() {
        assert_eq!(format_usd(0.01), "$0.01");
        assert_eq!(format_usd(0.009), "$0.0090");
    }

    #[test]
    fn test_ok_confirmation_with_detail() {
        assert_eq!(ok_confirmation("merged", "#42"), "ok merged #42");
        assert_eq!(
            ok_confirmation("created", "PR #5 https://github.com/foo/bar/pull/5"),
            "ok created PR #5 https://github.com/foo/bar/pull/5"
        );
    }

    #[test]
    fn test_ok_confirmation_no_detail() {
        assert_eq!(ok_confirmation("commented", ""), "ok commented");
    }

    #[test]
    fn test_format_cpt_normal() {
        assert_eq!(format_cpt(0.000003), "$3.00/MTok");
        assert_eq!(format_cpt(0.0000038), "$3.80/MTok");
        assert_eq!(format_cpt(0.00000386), "$3.86/MTok");
    }

    #[test]
    fn test_format_cpt_edge_cases() {
        assert_eq!(format_cpt(0.0), "$0.00/MTok"); // zero
        assert_eq!(format_cpt(-0.000001), "$0.00/MTok"); // negative
        assert_eq!(format_cpt(f64::INFINITY), "$0.00/MTok"); // infinite
        assert_eq!(format_cpt(f64::NAN), "$0.00/MTok"); // NaN
    }

    #[test]
    fn test_detect_package_manager_default() {
        // In the test environment (rtk repo), there's no JS lockfile
        // so it should default to "npm"
        let pm = detect_package_manager();
        assert!(["pnpm", "yarn", "npm"].contains(&pm));
    }

    #[test]
    fn test_truncate_multibyte_thai() {
        // Thai characters are 3 bytes each
        let thai = "สวัสดีครับ";
        let result = truncate(thai, 5);
        // Should not panic, should produce valid UTF-8
        assert!(result.len() <= thai.len());
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_truncate_multibyte_emoji() {
        let emoji = "🎉🎊🎈🎁🎂🎄🎃🎆🎇✨";
        let result = truncate(emoji, 5);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_truncate_multibyte_cjk() {
        let cjk = "你好世界测试字符串";
        let result = truncate(cjk, 6);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_truncate_multibyte_cyrillic_issue_2787() {
        // Regression: `rtk gain --history` panicked slicing this at byte 22,
        // which falls inside 'н' (Cyrillic chars are 2 bytes each)
        let cmd = "rtk ls -la Ародинамический расчёт Новый";
        let result = truncate(cmd, 25);
        assert_eq!(result.chars().count(), 25);
        assert!(result.ends_with("..."));
        assert_eq!(result, "rtk ls -la Ародинамиче...");
    }

    // ===== resolve_binary tests (issue #212) =====

    #[test]
    fn test_resolve_binary_finds_known_command() {
        // "cargo" must be on PATH in any Rust dev environment
        let result = resolve_binary("cargo");
        assert!(
            result.is_ok(),
            "resolve_binary('cargo') should succeed, got: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_resolve_binary_returns_absolute_path() {
        let path = resolve_binary("cargo").expect("cargo should be resolvable");
        assert!(
            path.is_absolute(),
            "resolve_binary should return absolute path, got: {:?}",
            path
        );
    }

    #[test]
    fn test_resolve_binary_fails_for_unknown() {
        let result = resolve_binary("nonexistent_binary_xyz_99999");
        assert!(
            result.is_err(),
            "resolve_binary should fail for nonexistent binary"
        );
    }

    #[test]
    fn test_resolve_binary_path_contains_binary_name() {
        let path = resolve_binary("cargo").expect("cargo should be resolvable");
        let filename = path
            .file_name()
            .expect("should have filename")
            .to_string_lossy();
        // On Windows this could be "cargo.exe", on Unix just "cargo"
        assert!(
            filename.starts_with("cargo"),
            "resolved path filename should start with 'cargo', got: {}",
            filename
        );
    }

    // ===== resolved_command tests (issue #212) =====

    #[test]
    fn test_resolved_command_executes_known_command() {
        let output = resolved_command("cargo")
            .arg("--version")
            .output()
            .expect("resolved_command('cargo') should execute");
        assert!(
            output.status.success(),
            "cargo --version should succeed via resolved_command"
        );
    }

    // ===== tool_exists tests (issue #212) =====

    #[test]
    fn test_tool_exists_finds_cargo() {
        assert!(
            tool_exists("cargo"),
            "tool_exists('cargo') should return true"
        );
    }

    #[test]
    fn test_tool_exists_rejects_unknown() {
        assert!(
            !tool_exists("nonexistent_binary_xyz_99999"),
            "tool_exists should return false for nonexistent binary"
        );
    }

    #[test]
    fn test_tool_exists_finds_git() {
        assert!(tool_exists("git"), "tool_exists('git') should return true");
    }

    // ===== Windows-specific PATHEXT resolution tests (issue #212) =====

    #[cfg(target_os = "windows")]
    mod windows_tests {
        use super::super::*;
        use std::fs;

        /// Create a temporary .cmd wrapper to simulate Node.js tool installation
        fn create_temp_cmd_wrapper(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
            let cmd_path = dir.join(format!("{}.cmd", name));
            fs::write(&cmd_path, "@echo off\r\necho fake-tool-output\r\n")
                .expect("failed to create .cmd wrapper");
            cmd_path
        }

        /// Build a PATH string that includes the temp dir
        fn path_with_dir(dir: &std::path::Path) -> std::ffi::OsString {
            let original = std::env::var_os("PATH").unwrap_or_default();
            let mut new_path = std::ffi::OsString::from(dir.as_os_str());
            new_path.push(";");
            new_path.push(&original);
            new_path
        }

        #[test]
        fn test_resolve_binary_finds_cmd_wrapper() {
            let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
            create_temp_cmd_wrapper(temp_dir.path(), "fake-tool-test");

            // Use which::which_in to avoid mutating global PATH (thread-safe)
            let search_path = path_with_dir(temp_dir.path());
            let result = which::which_in(
                "fake-tool-test",
                Some(search_path),
                std::env::current_dir().unwrap(),
            );

            assert!(
                result.is_ok(),
                "which_in should find .cmd wrapper on Windows, got: {:?}",
                result.err()
            );

            let path = result.unwrap();
            let ext = path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            assert!(
                ext == "cmd" || ext == "bat",
                "resolved path should have .cmd/.bat extension, got: {:?}",
                path
            );
        }

        #[test]
        fn test_resolve_binary_finds_bat_wrapper() {
            let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
            let bat_path = temp_dir.path().join("fake-bat-tool.bat");
            fs::write(&bat_path, "@echo off\r\necho bat-output\r\n")
                .expect("failed to create .bat wrapper");

            let search_path = path_with_dir(temp_dir.path());
            let result = which::which_in(
                "fake-bat-tool",
                Some(search_path),
                std::env::current_dir().unwrap(),
            );

            assert!(
                result.is_ok(),
                "which_in should find .bat wrapper on Windows, got: {:?}",
                result.err()
            );
        }

        #[test]
        fn test_resolved_command_executes_cmd_wrapper() {
            let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
            create_temp_cmd_wrapper(temp_dir.path(), "fake-exec-test");

            // Resolve the full path, then execute it directly (no PATH mutation)
            let search_path = path_with_dir(temp_dir.path());
            let resolved = which::which_in(
                "fake-exec-test",
                Some(search_path),
                std::env::current_dir().unwrap(),
            )
            .expect("should resolve fake-exec-test");

            let output = Command::new(&resolved).output();

            assert!(
                output.is_ok(),
                "Command with resolved path should execute .cmd wrapper on Windows"
            );
            let output = output.unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains("fake-tool-output"),
                "should get output from .cmd wrapper, got: {}",
                stdout
            );
        }

        #[test]
        fn test_resolved_command_fallback_on_unknown_binary() {
            // When resolve_binary fails, resolved_command should fall back to
            // Command::new(name) instead of panicking.  On Windows this also
            // prints a warning to stderr.
            let mut cmd = resolved_command("nonexistent_binary_xyz_99999");
            // The Command should be created (not panic).  Attempting to run it
            // will fail, but that's expected — we just verify the fallback path
            // produces a usable Command.
            let result = cmd.output();
            assert!(
                result.is_err() || !result.unwrap().status.success(),
                "nonexistent binary should fail to execute, but resolved_command must not panic"
            );
        }

        #[test]
        fn test_tool_exists_finds_cmd_wrapper() {
            let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
            create_temp_cmd_wrapper(temp_dir.path(), "fake-exists-test");

            let search_path = path_with_dir(temp_dir.path());
            let result = which::which_in(
                "fake-exists-test",
                Some(search_path),
                std::env::current_dir().unwrap(),
            );

            assert!(
                result.is_ok(),
                "which_in should find .cmd wrapper on Windows"
            );
        }
    }

    // ===== AWS helper function tests =====

    #[test]
    fn test_shorten_arn_ecs_service() {
        assert_eq!(
            shorten_arn("arn:aws:ecs:us-east-1:123:service/cluster/api-service"),
            "api-service"
        );
    }

    #[test]
    fn test_shorten_arn_iam_user() {
        assert_eq!(shorten_arn("arn:aws:iam::123456789012:user/alice"), "alice");
    }

    #[test]
    fn test_shorten_arn_lambda() {
        assert_eq!(
            shorten_arn("arn:aws:lambda:us-west-2:123:function:my-function"),
            "my-function"
        );
    }

    #[test]
    fn test_shorten_arn_fallback() {
        // Non-ARN string - return as-is
        assert_eq!(shorten_arn("simple-name"), "simple-name");
    }

    #[test]
    fn test_human_bytes_bytes() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1023), "1023 B");
    }

    #[test]
    fn test_human_bytes_kb() {
        assert_eq!(human_bytes(1024), "1.0 KB");
        assert_eq!(human_bytes(2048), "2.0 KB");
        assert_eq!(human_bytes(1536), "1.5 KB");
    }

    #[test]
    fn test_human_bytes_mb() {
        assert_eq!(human_bytes(1_048_576), "1.0 MB");
        assert_eq!(human_bytes(5_242_880), "5.0 MB");
    }

    #[test]
    fn test_human_bytes_gb() {
        assert_eq!(human_bytes(1_073_741_824), "1.0 GB");
        assert_eq!(human_bytes(2_147_483_648), "2.0 GB");
    }

    #[test]
    fn test_human_bytes_tb() {
        assert_eq!(human_bytes(1_099_511_627_776), "1.0 TB");
    }

    #[test]
    fn test_count_tokens_basic() {
        assert_eq!(count_tokens("hello world"), 2);
        assert_eq!(count_tokens("one two three four"), 4);
    }

    #[test]
    fn test_count_tokens_empty() {
        assert_eq!(count_tokens(""), 0);
        assert_eq!(count_tokens("   "), 0);
    }

    #[test]
    fn test_count_tokens_multiple_spaces() {
        assert_eq!(count_tokens("hello    world"), 2);
        assert_eq!(count_tokens("  hello   world  "), 2);
    }

    #[cfg(unix)]
    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    #[cfg(unix)]
    fn test_create_private_dir_new_leaf_is_owner_only() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("rtk").join("tee");
        create_private_dir(&nested).unwrap();
        assert_eq!(mode_of(&nested), 0o700);
    }

    #[test]
    #[cfg(unix)]
    fn test_create_private_dir_preserves_existing_safe_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("legacy");
        fs::create_dir_all(&dir).unwrap();
        set_owner_only(&dir, 0o755).unwrap();

        create_private_dir(&dir).unwrap();
        assert_eq!(mode_of(&dir), 0o755);
    }

    #[test]
    #[cfg(unix)]
    fn test_create_private_dir_does_not_chmod_existing_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let supplied_parent = tmp.path().join("supplied");
        fs::create_dir(&supplied_parent).unwrap();
        set_owner_only(&supplied_parent, 0o755).unwrap();

        let leaf = supplied_parent.join("tee");
        create_private_dir(&leaf).unwrap();

        assert_eq!(mode_of(&supplied_parent), 0o755);
        assert_eq!(mode_of(&leaf), 0o700);
    }

    #[test]
    #[cfg(unix)]
    fn test_create_private_dir_rejects_unsafe_ancestor_before_mutation() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        let leaf = shared.join("tee");

        assert!(create_private_dir(&leaf).is_err());
        assert!(!leaf.exists());
        assert_eq!(mode_of(&shared), 0o777);
    }

    #[test]
    fn test_relative_private_path_is_anchored_once() {
        let expected = std::env::current_dir()
            .unwrap()
            .join("relative")
            .join("private");
        assert_eq!(
            absolute_private_path(std::path::Path::new("relative/private")).unwrap(),
            expected
        );
    }

    #[test]
    #[cfg(unix)]
    fn test_create_private_dir_refuses_intermediate_and_final_symlinks() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        fs::create_dir(&victim).unwrap();
        set_owner_only(&victim, 0o755).unwrap();

        let intermediate = tmp.path().join("redirect");
        symlink(&victim, &intermediate).unwrap();
        assert!(create_private_dir(&intermediate.join("tee")).is_err());
        assert_eq!(mode_of(&victim), 0o755);

        let final_link = tmp.path().join("tee-link");
        symlink(&victim, &final_link).unwrap();
        assert!(create_private_dir(&final_link).is_err());
        assert_eq!(mode_of(&victim), 0o755);
    }

    #[test]
    fn test_create_private_dir_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a").join("b");
        create_private_dir(&dir).unwrap();
        create_private_dir(&dir).expect("second call must succeed");
        assert!(dir.is_dir());
    }

    #[test]
    fn test_create_private_dir_rejects_broad_routes_before_mutation() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        let traversal = missing.join("..").join("tee");

        assert!(create_private_dir(std::path::Path::new("")).is_err());
        assert!(create_private_dir(std::path::Path::new(".")).is_err());
        assert!(create_private_dir(std::path::Path::new("/")).is_err());
        assert!(create_private_dir(&traversal).is_err());
        assert!(!missing.exists(), "rejected traversal created a prefix");
    }

    #[test]
    #[cfg(unix)]
    fn test_validate_private_file_accepts_owner_only_and_never_repairs_modes() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("history.db");
        fs::write(&file, b"x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();

        validate_private_file(&file).unwrap();
        assert_eq!(mode_of(&file), 0o600);

        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(validate_private_file(&file).is_err());
        assert_eq!(mode_of(&file), 0o644);
    }

    #[test]
    fn test_validate_private_file_surfaces_missing_path() {
        let tmp = tempfile::tempdir().unwrap();
        let error = validate_private_file(&tmp.path().join("absent.db-wal")).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    #[cfg(unix)]
    fn test_open_private_refuses_symlink_and_preserves_victim() {
        use std::io::Write;
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        fs::write(&victim, b"unchanged").unwrap();
        let link = tmp.path().join("private.log");
        symlink(&victim, &link).unwrap();

        let error = open_private(
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
            &link,
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&victim).unwrap(), b"unchanged");

        let path = tmp.path().join("created.log");
        let mut file =
            open_private(fs::OpenOptions::new().write(true).create(true), &path).unwrap();
        file.write_all(b"secret").unwrap();
        assert_eq!(mode_of(&path), 0o600);
    }

    #[test]
    #[cfg(unix)]
    fn test_open_private_rejects_permissive_existing_file_without_repair_or_truncation() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("existing.db");
        fs::write(&path, b"unchanged").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        assert!(open_private(
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
            &path,
        )
        .is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unchanged");
        assert_eq!(mode_of(&path), 0o644);
    }

    #[test]
    #[cfg(unix)]
    fn test_open_private_refuses_intermediate_symlink_and_preserves_victim() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        fs::create_dir(&victim).unwrap();
        let link = tmp.path().join("redirect");
        symlink(&victim, &link).unwrap();

        let target = link.join("private.log");
        assert!(open_private(fs::OpenOptions::new().write(true).create(true), &target,).is_err());
        assert!(!victim.join("private.log").exists());
    }

    #[test]
    #[cfg(unix)]
    fn test_open_private_rejects_writable_nonsticky_ancestor_without_mutation() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        let private = shared.join("private");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(&private).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        let sentinel = private.join("sentinel");
        fs::write(&sentinel, b"unchanged").unwrap();

        let target = private.join("private.log");
        assert!(open_private(fs::OpenOptions::new().write(true).create(true), &target).is_err());
        assert!(!target.exists());
        assert_eq!(fs::read(&sentinel).unwrap(), b"unchanged");
        assert_eq!(mode_of(&shared), 0o777);
        assert_eq!(mode_of(&private), 0o700);
    }

    #[test]
    #[cfg(unix)]
    fn test_open_private_allows_sticky_shared_ancestor() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        let private = shared.join("private");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(&private).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();

        let target = private.join("private.log");
        let mut file =
            open_private(fs::OpenOptions::new().write(true).create(true), &target).unwrap();
        file.write_all(b"secret").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"secret");
        assert_eq!(mode_of(&target), 0o600);
        assert_eq!(
            fs::metadata(&shared).unwrap().permissions().mode() & 0o7777,
            0o1777
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_user_namespace_overflow_owner_requires_exact_owner_and_unmapped_host_root() {
        let overflow_uid = 65_534;
        let remapped = "         0       1000          1\n";
        let initial = "         0          0 4294967295\n";

        assert!(user_namespace_overflow_owner_from(
            overflow_uid,
            "65534\n",
            remapped
        ));
        assert!(!user_namespace_overflow_owner_from(
            12_345, "65534\n", remapped
        ));
        assert!(!user_namespace_overflow_owner_from(
            overflow_uid,
            "65534\n",
            initial
        ));
        assert!(!user_namespace_overflow_owner_from(
            overflow_uid,
            "not-a-uid",
            remapped
        ));
    }

    #[test]
    #[cfg(unix)]
    fn test_user_namespace_system_ancestor_shape_is_narrow() {
        let overflow_uid = 65_534;
        let current_uid = effective_user_id();
        if !user_namespace_overflow_owner(overflow_uid) {
            assert!(!trusted_ancestor_owner(
                std::path::Path::new("/"),
                overflow_uid,
                current_uid,
                0o755
            ));
        }
        assert!(!trusted_ancestor_owner(
            std::path::Path::new("/tmp"),
            12_345,
            current_uid,
            0o1777
        ));
        assert!(!trusted_ancestor_owner(
            std::path::Path::new("/srv/foreign"),
            overflow_uid,
            current_uid,
            0o755
        ));
    }

    #[test]
    #[cfg(unix)]
    fn test_validate_private_file_rejects_hardlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("history.db");
        let link = tmp.path().join("history-copy.db");
        fs::write(&file, b"x").unwrap();
        std::fs::hard_link(&file, &link).unwrap();
        assert!(validate_private_file(&file).is_err());
    }
}
