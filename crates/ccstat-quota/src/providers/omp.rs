//! Optional oh-my-pi (OMP) quota provider backed by `omp usage --json --redact`.
//!
//! OMP is not required: when the `omp` binary cannot be found the provider returns no
//! buckets and no error, so machines without OMP see no change in output or exit codes.
//! Errors are only reported when `omp` exists but the call fails or returns unusable output.
//!
//! Diagnostics are value-free: errors carry an exit status, byte counts, or a fixed category
//! (plus a JSON line/column), never stderr text or fragments of the payload, because they flow
//! into CLI/MCP output and the snapshot cache.

use crate::account::{account_key_from_account, account_key_from_org};
use crate::config::OmpQuotaConfig;
use crate::provider::{QuotaProvider, RawQuotaBucket};
use crate::types::{ProviderQuotaError, QuotaProviderKind, ResetCredits, format_window_label};
use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Timelike, Utc};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

const OMP_SOURCE: &str = "omp_usage_cli";
/// Upper bound on `omp usage --json` stdout we are willing to buffer.
const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on stderr we buffer; only its length is ever reported.
const MAX_STDERR_BYTES: usize = 64 * 1024;
/// Longest window duration accepted from OMP; anything larger is treated as unknown.
const MAX_WINDOW_MS: u64 = 366 * 24 * 60 * 60 * 1000;
/// Most buckets one `omp usage` run may produce. Report-level strings are copied into every
/// bucket, so without a cap a payload under [`MAX_STDOUT_BYTES`] could expand to gigabytes.
const MAX_BUCKETS: usize = 512;
/// Longest free-text field (upstream, plan, labels, tier, limit id) copied into a bucket, in chars.
const MAX_TEXT_CHARS: usize = 128;
/// Appended to the label of a window whose reported duration was rejected.
const REJECTED_MARK: &str = " (?)";
/// Appended to a fallback limit id whose label already ends in a mark, so marked and
/// unmarked fallback ids can never be equal (see [`fallback_limit_id`]).
const ESCAPE_MARK: &str = " (=)";
/// Longest string `credentialId` kept verbatim as a suffix; longer ids are hashed.
const MAX_CREDENTIAL_ID_CHARS: usize = 64;

/// Collects per-account subscription quota windows from the local `omp` CLI.
#[derive(Debug, Clone)]
pub struct OmpQuotaProvider {
    config: OmpQuotaConfig,
}

impl OmpQuotaProvider {
    /// Create an OMP quota provider with the given configuration.
    pub fn new(config: OmpQuotaConfig) -> Self {
        Self { config }
    }

    /// Locate the `omp` binary. `Ok(None)` means OMP is simply not installed.
    ///
    /// An explicitly configured path (config or `CCSTAT_OMP_BIN`) that does not exist is an
    /// error, since the user asked for that binary specifically. The error never echoes the
    /// path, because it flows into MCP output and the snapshot cache. Explicit paths are made
    /// absolute (relative to the current directory) so the file we check is the file we run;
    /// a bare name like `omp` would otherwise be checked in the cwd but resolved on `PATH`.
    ///
    /// Discovered candidates (`PATH`, `~/.local/bin`, `~/.bun/bin`) must be regular files and,
    /// on Unix, be executable by the current user (`access(X_OK)`); anything else is skipped
    /// and the search continues with the next location.
    fn resolve_binary(&self, search: &BinarySearch) -> Result<Option<PathBuf>, ProviderQuotaError> {
        if let Some(explicit) = &self.config.binary_path {
            if explicit.is_file() {
                return Ok(Some(absolutize(explicit)));
            }
            return Err(missing_binary_error("configured OMP binary not found"));
        }

        if let Some(env_bin) = search.env_bin.as_deref().map(str::trim)
            && !env_bin.is_empty()
        {
            let candidate = PathBuf::from(env_bin);
            if candidate.is_file() {
                return Ok(Some(absolutize(&candidate)));
            }
            return Err(missing_binary_error(
                "OMP binary from CCSTAT_OMP_BIN not found",
            ));
        }

        if let Some(path_os) = &search.path {
            for dir in std::env::split_paths(path_os) {
                if let Some(found) = find_omp_in_dir(&dir) {
                    return Ok(Some(found));
                }
            }
        }

        if let Some(home) = &search.home {
            for sub in [".local/bin", ".bun/bin"] {
                if let Some(found) = find_omp_in_dir(&home.join(sub)) {
                    return Ok(Some(found));
                }
            }
        }

        Ok(None)
    }

    async fn fetch_with(
        &self,
        search: &BinarySearch,
    ) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
        let Some(binary) = self.resolve_binary(search)? else {
            return Ok(Vec::new());
        };
        let timeout_secs = self.config.timeout_secs.max(1);
        let timeout = Duration::from_secs(timeout_secs);
        let provider = QuotaProviderKind::Omp.as_str().to_string();

        // Unredacted: `--redact` truncates org ids/names, which would make `account_key`
        // collide. Raw ids are hashed immediately in the parser and never stored or logged.
        let mut cmd = Command::new(&binary);
        cmd.arg("usage")
            .arg("--json")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // On Unix the group guard below owns cleanup, including when this future is dropped;
        // Tokio's kill_on_drop would signal the pid even after a failed `wait()`.
        #[cfg(not(unix))]
        cmd.kill_on_drop(true);
        // Own process group, so a timeout or overflow can kill wrapper descendants (e.g. a shell
        // script's `sleep`) instead of only the direct child.
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd.spawn().map_err(|err| ProviderQuotaError {
            provider: provider.clone(),
            // Value-free: the I/O error kind only, never the binary path.
            message: format!("Failed to execute the OMP binary ({})", err.kind()),
            retryable: err.kind() != std::io::ErrorKind::NotFound,
        })?;
        let child_pid = child.id();
        // Kills the group if this future is dropped before the child is reaped (e.g. the
        // quota server aborting a background refresh on shutdown).
        let guard = GroupGuard::new(child_pid);
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            kill_tree(&mut child, child_pid).await;
            guard.disarm();
            return Err(capture_error(provider, "OMP CLI pipes were not available"));
        };

        // Read both pipes concurrently with byte caps so a noisy or hostile `omp` cannot make
        // us buffer unbounded output; the whole exchange shares one deadline.
        // Set when `wait()` itself failed (e.g. ECHILD because another reaper collected the
        // child): the pid may already be reused, so its group must not be signalled.
        let wait_lost = std::sync::atomic::AtomicBool::new(false);
        let run = async {
            let (out, err) = tokio::try_join!(
                read_capped(stdout, MAX_STDOUT_BYTES, "stdout"),
                read_capped(stderr, MAX_STDERR_BYTES, "stderr"),
            )?;
            let waited = child.wait().await;
            // Reaped, or lost to another reaper: either way the group id may now be reused.
            guard.disarm();
            let status = waited.map_err(|_| {
                wait_lost.store(true, std::sync::atomic::Ordering::Relaxed);
                CaptureFailure::Fixed("failed to wait for OMP CLI")
            })?;
            Ok::<_, CaptureFailure>((status, out, err.len()))
        };
        let outcome = tokio::time::timeout(timeout, run).await;
        let (status, stdout, stderr_len) = match outcome {
            Ok(Ok(done)) => done,
            Ok(Err(failure)) => {
                if !wait_lost.load(std::sync::atomic::Ordering::Relaxed) {
                    kill_tree(&mut child, child_pid).await;
                }
                guard.disarm();
                return Err(capture_error(provider, &failure.message()));
            }
            Err(_) => {
                kill_tree(&mut child, child_pid).await;
                guard.disarm();
                return Err(ProviderQuotaError {
                    provider,
                    message: format!("`omp usage --json` timed out after {timeout_secs}s"),
                    retryable: true,
                });
            }
        };

        if !status.success() {
            // Never echo stderr: it may contain account details despite `--redact`.
            return Err(ProviderQuotaError {
                provider,
                message: format!("OMP CLI failed ({status}; {stderr_len} bytes on stderr)"),
                retryable: true,
            });
        }

        let stdout = String::from_utf8(stdout).map_err(|_| ProviderQuotaError {
            provider,
            message: "OMP CLI output was not valid UTF-8".to_string(),
            retryable: false,
        })?;

        parse_omp_usage_json(&stdout, Utc::now())
    }
}

/// Process environment inputs used to discover the binary (injectable for tests).
struct BinarySearch {
    env_bin: Option<String>,
    path: Option<OsString>,
    home: Option<PathBuf>,
}

impl BinarySearch {
    fn from_process() -> Self {
        Self {
            env_bin: std::env::var("CCSTAT_OMP_BIN").ok(),
            path: std::env::var_os("PATH"),
            home: dirs::home_dir(),
        }
    }
}

fn missing_binary_error(message: &str) -> ProviderQuotaError {
    ProviderQuotaError {
        provider: QuotaProviderKind::Omp.as_str().to_string(),
        message: message.to_string(),
        retryable: false,
    }
}

/// Kill the child and, on Unix, every process in its process group, then reap the child.
///
/// Only called before the child has been reaped, so its pid (which is also the group id, see
/// `process_group(0)`) cannot have been reused. This requires ccstat to be the only reaper of
/// its children for the whole run: a host that reaps them itself (e.g. by ignoring `SIGCHLD`)
/// is unsupported, because the group could be signalled after its id was reused.
async fn kill_tree(child: &mut tokio::process::Child, pid: Option<u32>) {
    signal_group(pid);
    // Kills the direct child if it is still running (no-op otherwise) and reaps it.
    let _ = child.kill().await;
}

/// SIGKILL the process group `pid` leads (Unix; no-op elsewhere).
fn signal_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pgid) = pid.and_then(|p| libc::pid_t::try_from(p).ok())
        && pgid > 1
    {
        // SAFETY: killpg only sends a signal; pgid is a positive group id we created, never 0
        // (our own group) or 1.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Kills the child's process group (and the child itself) on drop unless disarmed, so a
/// cancelled fetch (its future dropped mid-run) does not leave wrapper descendants behind.
/// Disarmed once the child has been reaped or `wait()` failed, after which the group id may be
/// reused. Same exclusive-reaper requirement as [`kill_tree`]. The killed child is then reaped
/// by Tokio's orphan queue, which is best effort: a host that shuts its runtime down right
/// after cancelling a fetch can be left with a zombie until it exits.
struct GroupGuard {
    pid: Option<u32>,
    armed: std::sync::atomic::AtomicBool,
}

impl GroupGuard {
    fn new(pid: Option<u32>) -> Self {
        Self {
            pid,
            armed: std::sync::atomic::AtomicBool::new(true),
        }
    }

    fn disarm(&self) {
        self.armed
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if *self.armed.get_mut() {
            signal_group(self.pid);
            // The direct child too, in case it moved itself out of its group. Still unreaped
            // while armed, so its pid cannot have been reused.
            #[cfg(unix)]
            if let Some(pid) = self.pid.and_then(|p| libc::pid_t::try_from(p).ok())
                && pid > 1
            {
                // SAFETY: kill only sends a signal to our own unreaped child.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }
}

fn find_omp_in_dir(dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let names = ["omp.exe", "omp.cmd", "omp"];
    #[cfg(not(windows))]
    let names = ["omp"];

    names
        .into_iter()
        .map(|name| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
        .map(|candidate| absolutize(&candidate))
}

/// A regular file the current user may execute, checked with effective ids where supported
/// (Unix); existence as a file elsewhere.
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // Effective ids, which execution uses, where the platform supports it.
        #[cfg(any(target_os = "linux", target_vendor = "apple", target_os = "freebsd"))]
        // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
        let ok = unsafe {
            libc::faccessat(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                libc::X_OK,
                libc::AT_EACCESS,
            ) == 0
        };
        #[cfg(not(any(target_os = "linux", target_vendor = "apple", target_os = "freebsd")))]
        // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
        let ok = unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 };
        ok
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn absolutize(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Why capturing the child's output failed. Messages are fixed strings plus byte caps.
enum CaptureFailure {
    Overflow { stream: &'static str, cap: usize },
    Read(&'static str),
    Fixed(&'static str),
}

impl CaptureFailure {
    fn message(&self) -> String {
        match self {
            Self::Overflow { stream, cap } => {
                format!("OMP CLI {stream} exceeded {cap} bytes; process killed")
            }
            Self::Read(stream) => format!("failed to read OMP CLI {stream}"),
            Self::Fixed(msg) => (*msg).to_string(),
        }
    }
}

fn capture_error(provider: String, message: &str) -> ProviderQuotaError {
    ProviderQuotaError {
        provider,
        message: message.to_string(),
        retryable: true,
    }
}

/// Read `reader` to EOF, failing as soon as more than `cap` bytes arrive.
async fn read_capped<R: AsyncRead + Unpin>(
    reader: R,
    cap: usize,
    stream: &'static str,
) -> Result<Vec<u8>, CaptureFailure> {
    let mut buf = Vec::new();
    reader
        .take(cap as u64 + 1)
        .read_to_end(&mut buf)
        .await
        .map_err(|_| CaptureFailure::Read(stream))?;
    if buf.len() > cap {
        return Err(CaptureFailure::Overflow { stream, cap });
    }
    Ok(buf)
}

#[async_trait]
impl QuotaProvider for OmpQuotaProvider {
    fn kind(&self) -> QuotaProviderKind {
        QuotaProviderKind::Omp
    }

    async fn fetch(&self) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
        self.fetch_with(&BinarySearch::from_process()).await
    }
}

#[derive(Deserialize)]
struct OmpUsageResponse {
    reports: Vec<OmpReport>,
}

#[derive(Deserialize)]
struct OmpReport {
    provider: String,
    #[serde(default)]
    metadata: Option<OmpMetadata>,
    #[serde(default)]
    limits: Vec<OmpLimit>,
    #[serde(default, rename = "resetCredits")]
    reset_credits: Option<OmpResetCredits>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OmpResetCredits {
    #[serde(default)]
    available_count: Option<u32>,
    #[serde(default)]
    redeemable_count: Option<u32>,
    #[serde(default)]
    credits: Vec<OmpResetCredit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OmpResetCredit {
    #[serde(default)]
    status: Option<String>,
    /// Anthropic reports redeemability explicitly; Codex only reports `status`.
    #[serde(default)]
    usable: Option<bool>,
    #[serde(default)]
    remaining_count: Option<u32>,
    #[serde(default)]
    clears: Vec<String>,
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct OmpMetadata {
    /// Kept as the raw JSON literal: integers past `u64::MAX` would otherwise be rounded to
    /// the same `f64` before the suffix is derived.
    #[serde(default)]
    credential_id: Option<Box<RawValue>>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    subscription_plan: Option<String>,
    #[serde(default)]
    plan_type: Option<String>,
    // Identity fields are only hashed into `account_key` (see `crate::account`). The org name
    // is not read: it can carry an email, and display names come from config.
    #[serde(default, deserialize_with = "lenient_string")]
    account_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    email: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    org_id: Option<String>,
}

/// An optional identity string: any other JSON type reads as absent rather than rejecting
/// the whole response (other logins' quota rows included).
fn lenient_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => Some(s),
        _ => None,
    })
}

#[derive(Deserialize)]
struct OmpLimit {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    window: Option<OmpWindow>,
    #[serde(default)]
    amount: Option<OmpAmount>,
    #[serde(default)]
    scope: Option<OmpScope>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OmpWindow {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    resets_at: Option<i64>,
    #[serde(default)]
    duration_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OmpAmount {
    #[serde(default)]
    used: Option<f64>,
    #[serde(default)]
    limit: Option<f64>,
    #[serde(default)]
    remaining: Option<f64>,
    #[serde(default)]
    used_fraction: Option<f64>,
    #[serde(default)]
    remaining_fraction: Option<f64>,
    #[serde(default)]
    unit: Option<String>,
}

#[derive(Deserialize)]
struct OmpScope {
    #[serde(default)]
    shared: Option<bool>,
    #[serde(default)]
    tier: Option<String>,
}

/// Parse raw stdout from `omp usage --json` into normalized quota buckets.
///
/// Each OMP login gets its own `account` label (`<upstream>-<suffix>`, see [`credential_suffix`]
/// for the suffix contract), so two accounts of one upstream provider stay distinct without
/// exposing emails or account ids. Model-scoped windows (e.g. a Fable-only weekly cap) are
/// tagged with that model as `group`. Limits that carry no real quota (a non-percent window
/// with a zero limit, such as an unfunded spend cap) are skipped rather than reported as
/// exhausted.
///
/// Output is bounded: at most [`MAX_BUCKETS`] buckets are produced (the rest are dropped with a
/// value-free warning) and every free-text field copied into a bucket is truncated to
/// [`MAX_TEXT_CHARS`] characters.
pub fn parse_omp_usage_json(
    stdout: &str,
    now: DateTime<Utc>,
) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
    let provider_name = QuotaProviderKind::Omp.as_str().to_string();
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(ProviderQuotaError {
            provider: provider_name,
            message: "OMP CLI returned empty output".to_string(),
            retryable: true,
        });
    }

    // serde_json's Display can quote offending values, so report only category and position.
    let parsed: OmpUsageResponse =
        serde_json::from_str(trimmed).map_err(|err| ProviderQuotaError {
            provider: provider_name.clone(),
            message: format!(
                "Failed to parse `omp usage --json` output ({} error at line {}, column {})",
                json_error_category(&err),
                err.line(),
                err.column()
            ),
            retryable: false,
        })?;

    let mut ordinals: HashMap<String, usize> = HashMap::new();
    let mut buckets = Vec::new();
    let mut orders = Vec::new();
    let mut capped = false;

    'reports: for report in parsed.reports {
        let upstream = bounded_ident(&sanitize_token(&report.provider));
        if upstream.is_empty() || report.limits.is_empty() {
            continue;
        }
        let ordinal = {
            let n = ordinals.entry(upstream.clone()).or_insert(0);
            *n += 1;
            *n
        };
        let metadata = report.metadata.unwrap_or_default();
        let suffix = credential_suffix(metadata.credential_id.as_deref(), ordinal);
        let reset_credits = report
            .reset_credits
            .as_ref()
            .and_then(|rc| normalize_reset_credits(rc, &upstream, now));
        let account = format!("{upstream}-{suffix}");
        let email = metadata.email.as_deref();
        let account_key = metadata
            .org_id
            .as_deref()
            .and_then(|org| account_key_from_org(&upstream, org, email))
            .or_else(|| {
                account_key_from_account(&upstream, metadata.account_id.as_deref()?, email?)
            });
        let plan_type = [
            metadata.subscription_plan,
            metadata.plan,
            metadata.plan_type,
        ]
        .into_iter()
        .flatten()
        .find_map(|s| bounded_text(Some(&s)));

        for limit in report.limits {
            if buckets.len() >= MAX_BUCKETS {
                capped = true;
                break 'reports;
            }
            let Some(amount) = limit.amount.as_ref() else {
                continue;
            };
            let is_percent = amount
                .unit
                .as_deref()
                .is_none_or(|u| u.eq_ignore_ascii_case("percent"));
            if !is_percent && amount.limit.is_some_and(|l| l <= 0.0) {
                continue;
            }

            let used_fraction = [
                amount.used_fraction,
                amount
                    .limit
                    .filter(|l| *l > 0.0)
                    .zip(amount.used)
                    .map(|(l, u)| u / l),
                amount.remaining_fraction.map(|r| 1.0 - r),
            ]
            .into_iter()
            .flatten()
            .find(|f| f.is_finite());
            let Some(used_fraction) = used_fraction else {
                continue;
            };
            let used_pct = (used_fraction * 100.0).clamp(0.0, 100.0);

            let window = limit.window.as_ref();
            let window_id = window.and_then(|w| non_empty(w.id.as_deref()));
            // Implausible durations (> 366 days, compared in raw milliseconds before rounding
            // down) are treated as an unknown window rather than fed into pacing math.
            let duration_ms = window.and_then(|w| w.duration_ms);
            let window_minutes = duration_ms
                .filter(|ms| *ms <= MAX_WINDOW_MS)
                .map(|ms| ms / 60_000)
                .filter(|m| *m >= 1);
            // Full, untruncated label: the fallback limit id is derived from it, so two long
            // labels that differ only past the display cap keep distinct ids.
            let full_label = window_minutes
                .map(format_window_label)
                .or_else(|| window.and_then(|w| non_empty(w.label.as_deref())))
                .or_else(|| window_id.clone())
                .or_else(|| non_empty(limit.label.as_deref()))
                .unwrap_or_else(|| "window".to_string());
            // A duration was given but rejected: mark the label so a text label such as `7d`
            // cannot make an implausible window count as weekly downstream. The mark fits
            // inside the display cap.
            let rejected = duration_ms.is_some() && window_minutes.is_none();
            let shown = escape_controls(&full_label);
            let window_label = if rejected {
                format!(
                    "{}{REJECTED_MARK}",
                    truncate_chars(&shown, MAX_TEXT_CHARS - REJECTED_MARK.len())
                )
            } else {
                truncate_chars(&shown, MAX_TEXT_CHARS)
            };
            let resets_at = window
                .and_then(|w| w.resets_at)
                .and_then(|ms| Utc.timestamp_millis_opt(ms).single());

            let explicit_id = non_empty(limit.id.as_deref()).or_else(|| window_id.clone());
            // Without an id, the source label (as reported, not the formatted duration)
            // names the limit, so two labelled windows of one duration keep their own ids
            // whichever of them is present. Only unlabelled ones fall back to the duration.
            let id_label = window
                .and_then(|w| non_empty(w.label.as_deref()))
                .or_else(|| non_empty(limit.label.as_deref()))
                .unwrap_or_else(|| full_label.clone());
            let raw_id = explicit_id
                .clone()
                .unwrap_or_else(|| fallback_limit_id(&id_label, rejected));
            // Strip `{provider}:` without building that prefix per limit (the provider name
            // can be most of a 4 MiB payload).
            let short_id = bounded_ident(
                raw_id
                    .strip_prefix(report.provider.as_str())
                    .and_then(|rest| rest.strip_prefix(':'))
                    .unwrap_or(&raw_id),
            );

            // A tier-scoped window whose id names the tier (e.g. `anthropic:7d:fable`) is a
            // per-model cap, not whole-account exhaustion. Without an id, the source labels
            // as reported are checked, before duration formatting or marks replace them.
            let group = limit.scope.as_ref().and_then(|s| {
                let tier = non_empty(s.tier.as_deref())?;
                let suffix = format!(":{tier}");
                let names_tier = match non_empty(limit.id.as_deref()) {
                    Some(id) => id.ends_with(&suffix),
                    None => [
                        window_id.clone(),
                        window.and_then(|w| non_empty(w.label.as_deref())),
                        non_empty(limit.label.as_deref()),
                    ]
                    .iter()
                    .flatten()
                    .any(|name| name.ends_with(&suffix)),
                };
                (s.shared != Some(true) && names_tier)
                    .then(|| bounded_ident(&escape_controls(&tier)))
            });
            let order = DedupeOrder {
                fallback: explicit_id.is_none(),
                fingerprint: stable_fingerprint(&limit),
                phase: window
                    .and_then(|w| w.resets_at)
                    .zip(window_minutes.and(duration_ms))
                    .and_then(|(at, ms)| i64::try_from(ms).ok().map(|ms| at.rem_euclid(ms))),
                resets_at: window.and_then(|w| w.resets_at),
            };

            let credits_balance = amount
                .unit
                .as_deref()
                .is_some_and(|u| u.eq_ignore_ascii_case("credits"))
                .then(|| {
                    amount
                        .remaining
                        .or_else(|| amount.limit.zip(amount.used).map(|(l, u)| l - u))
                })
                .flatten();

            orders.push(order);
            buckets.push(RawQuotaBucket {
                id: format!("omp:{account}:{short_id}"),
                provider: provider_name.clone(),
                account: account.clone(),
                group,
                window_label,
                window_minutes,
                used_pct,
                resets_at,
                credits_balance,
                plan_type: plan_type.clone(),
                upstream_provider: None,
                account_key: account_key.clone(),
                reset_credits: reset_credits.clone(),
                source: OMP_SOURCE.to_string(),
                observed_at: now,
            });
        }
    }

    dedupe_bucket_ids(&mut buckets, &orders);

    if capped {
        // Value-free: only the cap, never payload text.
        tracing::warn!(
            "OMP usage output exceeded {MAX_BUCKETS} quota windows; the rest were dropped"
        );
    }

    Ok(buckets)
}

/// Fallback limit id for a window that has no id: its full, untruncated label.
///
/// A window whose duration was rejected gets [`REJECTED_MARK`], so it never shares an id with
/// a real window of the same label. An unmarked label that already ends in [`REJECTED_MARK`] or
/// [`ESCAPE_MARK`] gets [`ESCAPE_MARK`] appended. Marked ids therefore always end in
/// [`REJECTED_MARK`] and escaped or marked-looking unmarked ids never do, so a literal `7d (?)`
/// label without a duration cannot take a rejected `7d` window's id.
fn fallback_limit_id(full_label: &str, rejected: bool) -> String {
    if rejected {
        format!("{full_label}{REJECTED_MARK}")
    } else if full_label.ends_with(REJECTED_MARK) || full_label.ends_with(ESCAPE_MARK) {
        format!("{full_label}{ESCAPE_MARK}")
    } else {
        full_label.to_string()
    }
}

/// How buckets that share an id are ordered before they are told apart, using only what
/// stays the same from one fetch to the next, so a reordered payload keeps every id.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct DedupeOrder {
    /// Buckets with an explicit id keep it ahead of fallback ones (`false` sorts first).
    fallback: bool,
    /// Hash of the limit's non-volatile fields (labels, duration, scope, unit).
    fingerprint: u64,
    /// `resetsAt` modulo the window duration: unchanged when a fixed window rolls over.
    phase: Option<i64>,
    resets_at: Option<i64>,
}

/// Hash of the fields of a limit that do not change between fetches: not its usage amounts
/// or reset time.
fn stable_fingerprint(limit: &OmpLimit) -> u64 {
    let window = limit.window.as_ref();
    let scope = limit.scope.as_ref();
    let stable = format!(
        "{:?}",
        (
            limit.label.as_deref(),
            window.and_then(|w| w.label.as_deref()),
            window.and_then(|w| w.duration_ms),
            scope.and_then(|s| s.tier.as_deref()),
            scope.and_then(|s| s.shared),
            limit.amount.as_ref().and_then(|a| a.unit.as_deref()),
        )
    );
    fnv1a64(stable.as_bytes())
}

/// Bucket ids key alert cooldown state, so they must be unique within one run. Buckets that
/// still share an id (idless windows with the same label, or an explicit id equal to a
/// fallback one) are ordered by [`DedupeOrder`], then payload position. The first keeps the
/// id; the others get `~2`, `~3`, ... in that order, skipping any spelling another bucket
/// already uses. Windows identical in every stable field and in reset phase can still trade
/// ids when one's reset time moves past the other's.
fn dedupe_bucket_ids(buckets: &mut [RawQuotaBucket], orders: &[DedupeOrder]) {
    let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut first_seen: Vec<&str> = Vec::new();
    for (i, bucket) in buckets.iter().enumerate() {
        let members = groups.entry(bucket.id.as_str()).or_default();
        if members.is_empty() {
            first_seen.push(bucket.id.as_str());
        }
        members.push(i);
    }
    let mut taken: HashSet<String> = groups.keys().map(|id| id.to_string()).collect();
    let mut renames: Vec<(usize, String)> = Vec::new();
    for id in first_seen {
        let mut members = groups[id].clone();
        if members.len() < 2 {
            continue;
        }
        members.sort_by(|&a, &b| orders[a].cmp(&orders[b]).then(a.cmp(&b)));
        let mut n = 2usize;
        for &i in &members[1..] {
            let unique = loop {
                let candidate = format!("{id}~{n}");
                n += 1;
                if !taken.contains(&candidate) {
                    break candidate;
                }
            };
            taken.insert(unique.clone());
            renames.push((i, unique));
        }
    }
    for (i, id) in renames {
        buckets[i].id = id;
    }
}

/// Payload text for display, with control characters (newlines, escapes, ...) written as
/// `\u{..}` so they never reach a terminal or break line-based output.
fn escape_controls(s: &str) -> String {
    if !s.chars().any(|c| c.is_control() || c == '\\') {
        return s.to_string();
    }
    s.chars()
        .map(|c| {
            if c.is_control() {
                format!("\\u{{{:x}}}", u32::from(c))
            } else if c == '\\' {
                "\\\\".to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Normalize one report's `resetCredits` into the shared `reset_credits` shape.
///
/// Anthropic flags each credit with `usable`/`remainingCount`/`clears`; Codex only gives a
/// `status`. Returns `None` when the account holds no saved credits.
fn normalize_reset_credits(
    rc: &OmpResetCredits,
    upstream: &str,
    now: DateTime<Utc>,
) -> Option<ResetCredits> {
    let saved = rc.available_count.unwrap_or(rc.credits.len() as u32);
    if saved == 0 {
        return None;
    }
    let usable_credits: Vec<&OmpResetCredit> = rc
        .credits
        .iter()
        .filter(|c| match c.usable {
            Some(u) => u,
            None => {
                c.status
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("available"))
                    && c.expires_at.is_none_or(|e| e > now)
            }
        })
        .collect();
    let usable = rc.redeemable_count.unwrap_or_else(|| {
        if rc.credits.is_empty() {
            saved
        } else {
            usable_credits
                .iter()
                .map(|c| c.remaining_count.unwrap_or(1))
                .sum()
        }
    });
    let expires_at = usable_credits
        .iter()
        .filter_map(|c| c.expires_at)
        .min()
        .and_then(|e| e.with_nanosecond(0));

    let prefix = format!("{upstream}:");
    let mut clears: Vec<String> = Vec::new();
    for raw in usable_credits.iter().flat_map(|c| c.clears.iter()) {
        let label = raw
            .strip_prefix(&prefix)
            .unwrap_or(raw)
            .split(':')
            .next()
            .unwrap_or_default();
        let is_window = label.len() > 1
            && label.ends_with(['m', 'h', 'd'])
            && label[..label.len() - 1].bytes().all(|b| b.is_ascii_digit());
        if is_window && !clears.iter().any(|c| c == label) {
            clears.push(label.to_string());
        }
    }

    Some(ResetCredits {
        usable,
        saved,
        expires_at,
        clears,
    })
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Like [`non_empty`], for display: control characters escaped, then truncated to
/// [`MAX_TEXT_CHARS`] characters (on a char boundary).
fn bounded_text(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(&escape_controls(s), MAX_TEXT_CHARS))
}

/// Length of the `_h` + 16 hex digits tail that marks a hashed identity.
const IDENT_HASH_TAIL: usize = 18;

/// An identity field (upstream, limit id, tier) bounded to [`MAX_TEXT_CHARS`] characters.
///
/// Longer values become a prefix plus `_h` and the 16 hex digits of the full value's 64-bit
/// FNV-1a hash, exactly [`MAX_TEXT_CHARS`] characters, so two long values that share a prefix
/// stay distinct. That spelling is reserved: a value of exactly [`MAX_TEXT_CHARS`] characters
/// that already ends in `_h` + 16 lowercase hex digits is hashed too, so a literal value can
/// never equal the shortened form of a different one. Never adds a `-`.
fn bounded_ident(s: &str) -> String {
    let chars = s.chars().count();
    if chars < MAX_TEXT_CHARS || (chars == MAX_TEXT_CHARS && !has_ident_hash_tail(s)) {
        return s.to_string();
    }
    format!(
        "{}_h{:016x}",
        truncate_chars(s, MAX_TEXT_CHARS - IDENT_HASH_TAIL),
        fnv1a64(s.as_bytes())
    )
}

/// Whether `s` ends in `_h` + 16 lowercase hex digits, the tail [`bounded_ident`] generates.
fn has_ident_hash_tail(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= IDENT_HASH_TAIL && {
        let tail = &b[b.len() - IDENT_HASH_TAIL..];
        tail.starts_with(b"_h")
            && tail[2..]
                .iter()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    }
}

/// The first `max` characters of `s`, never splitting a UTF-8 character.
fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((end, _)) => s[..end].to_string(),
        None => s.to_string(),
    }
}

/// Keep only characters safe for an account label.
fn sanitize_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect()
}

/// Account-label suffix for one OMP login.
///
/// Contract (shared with consumers such as Herdr Desktop): the account label is
/// `format!("{upstream}-{suffix}")` and `suffix` never contains `-`, so consumers recover the
/// upstream by splitting at the **last** dash.
///
/// The id is read as its raw JSON literal, so numbers are classified from the text as written.
///
/// - Non-negative integer `credentialId` up to `u64::MAX` -> its decimal string (`98` -> `98`).
/// - String `credentialId` -> kept as-is when it is non-empty, at most 64 characters long,
///   consists only of ASCII alphanumerics and `_`, and does not have the shape of another
///   class (all digits, `o` + digits, or `h`/`n` + 16 lowercase hex). Otherwise -> `h` + the
///   16 lowercase hex digits of the 64-bit FNV-1a hash of the raw string. Hashing instead of
///   stripping keeps ids such as `a-b` and `ab` distinct, and the reserved shapes keep the
///   classes disjoint (a string `"98"` or `"o2"` never equals a numeric or ordinal suffix).
/// - Any other number (negative, fractional, exponent form, or past `u64::MAX`) -> `n` + the
///   same 16-digit hash of its JSON literal as written, so `18446744073709551616` and
///   `18446744073709551617` stay distinct. The JSON type is in the prefix, outside the digest, so a hashed number can never
///   equal a hashed string.
/// - Missing/`null`/other JSON types -> `o` + the 1-based ordinal of the login among that
///   upstream's logins that have limits (`o1`, `o2`, ...). The `o` prefix keeps it from
///   colliding with a numeric `credentialId`. Ordinals are positional: if an earlier login of
///   the same upstream gains or loses limits, later ordinal-labelled logins are renumbered.
fn credential_suffix(credential_id: Option<&RawValue>, ordinal: usize) -> String {
    let literal = credential_id.map(|raw| raw.get().trim()).unwrap_or("null");
    if literal.starts_with('"') {
        // serde_json already validated the literal; decoding it cannot fail.
        let Ok(raw) = serde_json::from_str::<String>(literal) else {
            return format!("o{ordinal}");
        };
        let kept: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if kept.is_empty()
            || kept != raw
            || kept.len() > MAX_CREDENTIAL_ID_CHARS
            || has_reserved_suffix_shape(&kept)
        {
            hashed_suffix('h', &raw)
        } else {
            kept
        }
    } else if literal.starts_with(|c: char| c == '-' || c.is_ascii_digit()) {
        match literal.parse::<u64>() {
            Ok(v) if literal.bytes().all(|b| b.is_ascii_digit()) => v.to_string(),
            _ => hashed_suffix('n', literal),
        }
    } else {
        format!("o{ordinal}")
    }
}

/// Shapes produced by the numeric, ordinal and hashed suffix classes.
fn has_reserved_suffix_shape(s: &str) -> bool {
    let all_digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let hash16 =
        |t: &str| t.len() == 16 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    all_digits(s)
        || s.strip_prefix('o').is_some_and(all_digits)
        || s.strip_prefix('h').is_some_and(hash16)
        || s.strip_prefix('n').is_some_and(hash16)
}

/// `prefix` (`h` for a string, `n` for a number) + the 16 hex digits of the FNV-1a hash of
/// `text`. The JSON type lives in the prefix, outside the digest.
fn hashed_suffix(prefix: char, text: &str) -> String {
    format!("{prefix}{:016x}", fnv1a64(text.as_bytes()))
}

/// 64-bit FNV-1a: deterministic across runs and platforms (unlike `DefaultHasher`).
fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    bytes
        .iter()
        .fold(OFFSET, |hash, b| (hash ^ u64::from(*b)).wrapping_mul(PRIME))
}

fn json_error_category(err: &serde_json::Error) -> &'static str {
    match err.classify() {
        serde_json::error::Category::Io => "I/O",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "schema",
        serde_json::error::Category::Eof => "unexpected end of input",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const SAMPLE_OMP_JSON: &str = r#"{
      "generatedAt": 1797700000000,
      "capacity": {},
      "accountsWithoutUsage": [],
      "disabledCredentials": [],
      "reports": [
        {
          "provider": "anthropic",
          "fetchedAt": 1797700000000,
          "metadata": {"accountId": "acct-fake-1", "email": "Fake@Example.com", "orgId": "org-fake-uuid-1", "orgName": "Fake Org_1", "subscriptionPlan": "Team 5x", "credentialId": 98},
          "limits": [
            {"id": "anthropic:5h", "label": "Claude 5 Hour",
             "window": {"id": "5h", "label": "5 Hour", "durationMs": 18000000},
             "amount": {"used": 0, "limit": 100, "remaining": 100, "usedFraction": 0, "remainingFraction": 1, "unit": "percent"},
             "status": "ok", "scope": {"provider": "anthropic", "windowId": "5h", "shared": true}},
            {"id": "anthropic:7d", "label": "Claude 7 Day",
             "window": {"id": "7d", "label": "7 Day", "durationMs": 604800000, "resetsAt": 1797926400000},
             "amount": {"used": 70, "limit": 100, "remaining": 30, "usedFraction": 0.7, "remainingFraction": 0.3, "unit": "percent"},
             "status": "ok", "scope": {"provider": "anthropic", "windowId": "7d", "shared": true}},
            {"id": "anthropic:7d:fable", "label": "Claude 7 Day (Fable)",
             "window": {"id": "7d", "label": "7 Day", "durationMs": 604800000, "resetsAt": 1797926400000},
             "amount": {"used": 100, "limit": 100, "remaining": 0, "usedFraction": 1, "remainingFraction": 0, "unit": "percent"},
             "status": "exhausted", "scope": {"provider": "anthropic", "windowId": "7d", "tier": "fable"}}
          ]
        },
        {
          "provider": "anthropic",
          "metadata": {"accountId": "acct-fake-1", "email": "fake@example.com", "orgId": "org-fake-uuid-2", "orgName": "Fake Org 2", "subscriptionPlan": "Team 5x", "credentialId": 99},
          "limits": [
            {"id": "anthropic:7d", "label": "Claude 7 Day",
             "window": {"id": "7d", "durationMs": 604800000, "resetsAt": 1797926400000},
             "amount": {"used": 10, "limit": 100, "remaining": 90, "usedFraction": 0.1, "remainingFraction": 0.9, "unit": "percent"},
             "status": "ok", "scope": {"provider": "anthropic", "windowId": "7d", "shared": true}}
          ]
        },
        {
          "provider": "github-copilot",
          "metadata": {"accountId": "jm*", "plan": "individual", "credentialId": 48},
          "limits": [
            {"id": "copilot:premium", "label": "AI Credits",
             "window": {"id": "monthly", "label": "Monthly", "resetsAt": 1798761600000},
             "amount": {"used": 21, "limit": 1500, "remaining": 1479, "usedFraction": 0.014, "remainingFraction": 0.986, "unit": "credits"},
             "status": "ok", "scope": {"provider": "github-copilot", "accountId": "jm*", "tier": "individual", "windowId": "monthly"}}
          ]
        },
        {
          "provider": "openai-codex",
          "metadata": {"planType": "pro", "credentialId": 91},
          "limits": [
            {"id": "openai-codex:spend-cap", "label": "Spend cap",
             "window": {"id": "spend-cap", "label": "Spend cap", "resetsAt": 1798761600000},
             "amount": {"used": 0, "limit": 0, "remaining": 0, "usedFraction": 1, "remainingFraction": 0, "unit": "credits"},
             "status": "exhausted", "scope": {"provider": "openai-codex", "tier": "credits", "windowId": "spend-cap", "shared": true}}
          ]
        },
        {"provider": "ollama", "metadata": null, "limits": []}
      ]
    }"#;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-19T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn parses_two_accounts_units_model_scope_and_missing_reset() {
        let buckets = parse_omp_usage_json(SAMPLE_OMP_JSON, now()).unwrap();
        // 3 + 1 anthropic, 1 copilot; empty ollama and zero-limit spend cap are skipped.
        assert_eq!(buckets.len(), 5);
        assert!(
            buckets
                .iter()
                .all(|b| b.provider == "omp" && b.source == OMP_SOURCE)
        );

        let a98: Vec<_> = buckets
            .iter()
            .filter(|b| b.account == "anthropic-98")
            .collect();
        let a99: Vec<_> = buckets
            .iter()
            .filter(|b| b.account == "anthropic-99")
            .collect();
        assert_eq!(a98.len(), 3);
        assert_eq!(a99.len(), 1);

        // Missing resetsAt stays None; duration maps to a compact label.
        let five_h = a98.iter().find(|b| b.window_label == "5h").unwrap();
        assert_eq!(five_h.id, "omp:anthropic-98:5h");
        assert_eq!(five_h.window_minutes, Some(300));
        assert!(five_h.resets_at.is_none());
        assert_eq!(five_h.plan_type.as_deref(), Some("Team 5x"));
        assert!(five_h.group.is_none());

        let weekly = a98.iter().find(|b| b.id == "omp:anthropic-98:7d").unwrap();
        assert!((weekly.used_pct - 70.0).abs() < 1e-9);
        assert_eq!(weekly.window_minutes, Some(10_080));
        assert!(weekly.resets_at.is_some());
        assert!(weekly.group.is_none());

        // Model-scoped cap is grouped, not mistaken for whole-account exhaustion.
        let fable = a98
            .iter()
            .find(|b| b.id == "omp:anthropic-98:7d:fable")
            .unwrap();
        assert_eq!(fable.group.as_deref(), Some("fable"));
        assert!((fable.used_pct - 100.0).abs() < 1e-9);

        // Same upstream, second account: distinct ids and account label.
        assert_eq!(a99[0].id, "omp:anthropic-99:7d");
        assert!((a99[0].used_pct - 10.0).abs() < 1e-9);

        // Credits unit: percent from fraction, balance from remaining, plan from `plan`.
        let copilot = buckets
            .iter()
            .find(|b| b.account == "github-copilot-48")
            .unwrap();
        assert!((copilot.used_pct - 1.4).abs() < 1e-9);
        assert_eq!(copilot.credits_balance, Some(1479.0));
        assert_eq!(copilot.window_label, "Monthly");
        assert!(copilot.window_minutes.is_none());
        assert!(copilot.group.is_none());
        assert_eq!(copilot.plan_type.as_deref(), Some("individual"));

        let ids: std::collections::HashSet<_> = buckets.iter().map(|b| &b.id).collect();
        assert_eq!(ids.len(), buckets.len());
    }

    #[test]
    fn hashed_account_key_from_metadata() {
        let buckets = parse_omp_usage_json(SAMPLE_OMP_JSON, now()).unwrap();
        let first = buckets
            .iter()
            .find(|b| b.account == "anthropic-98")
            .unwrap();
        let second = buckets
            .iter()
            .find(|b| b.account == "anthropic-99")
            .unwrap();
        assert_eq!(
            first.account_key,
            crate::account::account_key_from_org(
                "anthropic",
                "org-fake-uuid-1",
                Some("fake@example.com")
            )
        );
        assert_ne!(first.account_key, second.account_key);
        for b in &buckets {
            let key = b.account_key.as_deref().unwrap_or_default();
            assert!(!key.contains("fake"), "{key}");
        }
        // No orgId: fall back to accountId+email, or null when either is missing.
        let json = r#"{"reports":[
          {"provider":"anthropic","metadata":{"accountId":"a1","email":"E@x.io"},"limits":[{"id":"anthropic:5h","window":{"id":"5h"},"amount":{"usedFraction":0.5,"unit":"percent"}}]},
          {"provider":"anthropic","metadata":{"accountId":"a1"},"limits":[{"id":"anthropic:5h","window":{"id":"5h"},"amount":{"usedFraction":0.5,"unit":"percent"}}]}
        ]}"#;
        let b = parse_omp_usage_json(json, now()).unwrap();
        assert!(b[0].account_key.as_deref().unwrap().starts_with("acct:"));
        assert!(b[1].account_key.is_none());
    }

    #[test]
    fn malformed_identity_metadata_reads_as_absent() {
        let json = r#"{"reports":[
          {"provider":"anthropic","metadata":{"accountId":42,"email":null,"orgId":{"x":1},"credentialId":7},"limits":[{"id":"anthropic:5h","window":{"id":"5h"},"amount":{"usedFraction":0.5,"unit":"percent"}}]},
          {"provider":"openai-codex","metadata":{"orgId":"org-1","email":"me@x.io"},"limits":[{"id":"codex:5h","window":{"id":"5h"},"amount":{"usedFraction":0.25,"unit":"percent"}}]},
          {"provider":"openai-codex","metadata":{"orgId":"org-1"},"limits":[{"id":"codex:5h","window":{"id":"5h"},"amount":{"usedFraction":0.25,"unit":"percent"}}]}
        ]}"#;
        let b = parse_omp_usage_json(json, now()).unwrap();
        assert_eq!(b.len(), 3);
        assert_eq!(b[0].account, "anthropic-7");
        assert!(b[0].account_key.is_none());
        assert_eq!(
            b[1].account_key,
            crate::account::account_key_from_org("openai-codex", "org-1", Some("me@x.io"))
        );
        // An org id without a member identity is not a shared key.
        assert!(b[2].account_key.is_none());
    }

    #[test]
    fn falls_back_to_ordinal_without_credential_id() {
        let json = r#"{"reports":[
          {"provider":"anthropic","limits":[{"id":"anthropic:5h","window":{"id":"5h"},"amount":{"usedFraction":0.5,"unit":"percent"}}]},
          {"provider":"anthropic","limits":[{"id":"anthropic:5h","window":{"id":"5h"},"amount":{"usedFraction":0.2,"unit":"percent"}}]}
        ]}"#;
        let buckets = parse_omp_usage_json(json, now()).unwrap();
        let accounts: Vec<_> = buckets.iter().map(|b| b.account.as_str()).collect();
        assert_eq!(accounts, ["anthropic-o1", "anthropic-o2"]);
    }

    #[test]
    fn ordinal_suffix_cannot_collide_with_numeric_credential_id() {
        // The first login has no id (ordinal 1, the second would be 2); the next uses id 2.
        let json = r#"{"reports":[
          {"provider":"anthropic","limits":[{"id":"anthropic:5h","window":{"id":"5h"},"amount":{"usedFraction":0.5,"unit":"percent"}}]},
          {"provider":"anthropic","metadata":{"credentialId":2},"limits":[{"id":"anthropic:5h","window":{"id":"5h"},"amount":{"usedFraction":0.2,"unit":"percent"}}]},
          {"provider":"anthropic","limits":[{"id":"anthropic:5h","window":{"id":"5h"},"amount":{"usedFraction":0.3,"unit":"percent"}}]}
        ]}"#;
        let buckets = parse_omp_usage_json(json, now()).unwrap();
        let accounts: Vec<_> = buckets.iter().map(|b| b.account.as_str()).collect();
        assert_eq!(accounts, ["anthropic-o1", "anthropic-2", "anthropic-o3"]);
        let ids: std::collections::HashSet<_> = buckets.iter().map(|b| &b.id).collect();
        assert_eq!(ids.len(), buckets.len());
    }

    #[test]
    fn output_is_capped_and_text_truncated() {
        let long = "L".repeat(10_000);
        let limits: Vec<String> = (0..(MAX_BUCKETS + 100))
            .map(|i| {
                format!(
                    r#"{{"id":"p:{i}{long}","label":"{long}","window":{{"label":"{long}"}},"amount":{{"usedFraction":0.1,"unit":"percent"}},"scope":{{"tier":"{long}"}}}}"#
                )
            })
            .collect();
        let json = format!(
            r#"{{"reports":[{{"provider":"{long}","metadata":{{"plan":"{long}"}},"limits":[{}]}}]}}"#,
            limits.join(",")
        );
        let buckets = parse_omp_usage_json(&json, now()).unwrap();
        assert_eq!(buckets.len(), MAX_BUCKETS);
        for b in &buckets {
            assert!(
                b.account.chars().count() <= MAX_TEXT_CHARS + 16,
                "{}",
                b.account.len()
            );
            assert!(b.window_label.chars().count() <= MAX_TEXT_CHARS);
            assert!(
                b.plan_type
                    .as_ref()
                    .is_none_or(|p| p.chars().count() <= MAX_TEXT_CHARS)
            );
            assert!(
                b.group
                    .as_ref()
                    .is_none_or(|g| g.chars().count() <= MAX_TEXT_CHARS)
            );
            assert!(b.id.len() < 4 * MAX_TEXT_CHARS, "{}", b.id.len());
        }
        // Identity fields that share a long prefix keep distinct ids.
        let a = "x".repeat(300) + "a";
        let b = "x".repeat(300) + "b";
        assert_ne!(bounded_ident(&a), bounded_ident(&b));
        assert_eq!(bounded_ident(&a).chars().count(), MAX_TEXT_CHARS);
        assert!(!bounded_ident(&a).contains('-'));
        assert_eq!(bounded_ident("short"), "short");
        let full = "y".repeat(MAX_TEXT_CHARS);
        assert_eq!(bounded_ident(&full), full);
        // The shortened spelling is reserved: a literal value equal to the shortened form of
        // a longer one is itself hashed, so the two never share an identity.
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        let shortened = bounded_ident(&long);
        assert!(has_ident_hash_tail(&shortened));
        assert_ne!(bounded_ident(&shortened), shortened);
        assert_ne!(bounded_ident(&shortened), bounded_ident(&long));
        // Multi-byte characters are counted, not bytes, and never split.
        let wide = "é".repeat(MAX_TEXT_CHARS + 5);
        assert_eq!(bounded_ident(&wide).chars().count(), MAX_TEXT_CHARS);

        // Fallback limit ids come from the full label, not the truncated display label.
        let la = "x".repeat(MAX_TEXT_CHARS) + "a";
        let lb = "x".repeat(MAX_TEXT_CHARS) + "b";
        let json = format!(
            r#"{{"reports":[{{"provider":"p","limits":[
              {{"label":"{la}","amount":{{"usedFraction":0.1,"unit":"percent"}}}},
              {{"label":"{lb}","amount":{{"usedFraction":0.2,"unit":"percent"}}}}]}}]}}"#
        );
        let parsed = parse_omp_usage_json(&json, now()).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_ne!(parsed[0].id, parsed[1].id);
        assert!(parsed[0].window_label.chars().count() <= MAX_TEXT_CHARS);
        let json = format!(
            r#"{{"reports":[{{"provider":"p","limits":[
              {{"id":"p:{a}","amount":{{"usedFraction":0.1,"unit":"percent"}}}},
              {{"id":"p:{b}","amount":{{"usedFraction":0.2,"unit":"percent"}}}}]}}]}}"#
        );
        let ids: Vec<_> = parse_omp_usage_json(&json, now())
            .unwrap()
            .into_iter()
            .map(|b| b.id)
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);

        // Truncation never splits a multi-byte character.
        assert_eq!(truncate_chars("ééé", 2), "éé");
        assert_eq!(truncate_chars("ab", 5), "ab");
    }

    #[test]
    fn fallback_ids_are_unique_and_marks_cannot_be_forged() {
        let parse = |limits: &str| {
            let json = format!(r#"{{"reports":[{{"provider":"anthropic","limits":[{limits}]}}]}}"#);
            parse_omp_usage_json(&json, now())
                .unwrap()
                .into_iter()
                .map(|b| b.id)
                .collect::<Vec<_>>()
        };
        let amount = r#""amount":{"usedFraction":0.1,"unit":"percent"}"#;
        let week = |resets: u64| {
            format!(r#"{{"window":{{"durationMs":604800000,"resetsAt":{resets}}},{amount}}}"#)
        };
        // Two idless weekly windows with different resets no longer share cooldown state, and
        // each keeps its id when the payload order flips or a window rolls over a week later.
        let hour = 3_600_000u64;
        let week_ms = 604_800_000u64;
        let (a, b) = (10 * hour, 11 * hour);
        assert_eq!(
            parse(&format!("{},{}", week(a), week(b))),
            ["omp:anthropic-o1:7d", "omp:anthropic-o1:7d~2"]
        );
        assert_eq!(
            parse(&format!("{},{}", week(b), week(a))),
            ["omp:anthropic-o1:7d~2", "omp:anthropic-o1:7d"]
        );
        assert_eq!(
            parse(&format!("{},{}", week(b), week(a + week_ms))),
            ["omp:anthropic-o1:7d~2", "omp:anthropic-o1:7d"]
        );
        // Windows that differ in a stable field are told apart by it, not by reset time.
        let labelled = |label: &str, resets: u64| {
            format!(
                r#"{{"window":{{"label":"{label}","durationMs":604800000,"resetsAt":{resets}}},{amount}}}"#
            )
        };
        let ab = parse(&format!("{},{}", labelled("x", b), labelled("y", a)));
        let ba = parse(&format!("{},{}", labelled("y", b), labelled("x", a)));
        assert_eq!(ab, [ba[1].clone(), ba[0].clone()]);

        // A rejected `7d` and a literal `7d (?)` label without a duration get different ids,
        // whatever their order.
        let rejected = format!(
            r#"{{"window":{{"label":"7d","durationMs":{}}},{amount}}}"#,
            MAX_WINDOW_MS + 1
        );
        let literal = format!(r#"{{"window":{{"label":"7d (?)"}},{amount}}}"#);
        let ab = parse(&format!("{rejected},{literal}"));
        let ba = parse(&format!("{literal},{rejected}"));
        assert_eq!(
            ab,
            ["omp:anthropic-o1:7d (?)", "omp:anthropic-o1:7d (?) (=)"]
        );
        assert_eq!(ba, [ab[1].clone(), ab[0].clone()]);
        assert_eq!(fallback_limit_id("x (=)", false), "x (=) (=)");
        assert_eq!(fallback_limit_id("x", false), "x");

        // Generated suffixes skip spellings another bucket already uses.
        let explicit = |id: &str| format!(r#"{{"id":"{id}",{amount}}}"#);
        assert_eq!(
            parse(&[explicit("x"), explicit("x"), explicit("x~2")].join(",")),
            [
                "omp:anthropic-o1:x",
                "omp:anthropic-o1:x~3",
                "omp:anthropic-o1:x~2"
            ]
        );

        // An explicit id keeps its spelling when an id-less window falls back to the same one,
        // whichever comes first.
        let idless = format!(r#"{{"window":{{"durationMs":604800000}},{amount}}}"#);
        assert_eq!(
            parse(&format!("{idless},{}", explicit("7d"))),
            ["omp:anthropic-o1:7d~2", "omp:anthropic-o1:7d"]
        );
        assert_eq!(
            parse(&format!("{},{idless}", explicit("7d"))),
            ["omp:anthropic-o1:7d", "omp:anthropic-o1:7d~2"]
        );
    }

    #[test]
    fn idless_tier_window_keeps_its_tier_group() {
        let parse = |duration_ms: u64| {
            let json = format!(
                r#"{{"reports":[{{"provider":"anthropic","limits":[{{"scope":{{"tier":"fable"}},
                "window":{{"label":"7d:fable","durationMs":{duration_ms}}},"amount":{{"usedFraction":1,"unit":"percent"}}}}]}}]}}"#
            );
            parse_omp_usage_json(&json, now()).unwrap().remove(0)
        };
        // Rejected duration: the label is marked.
        let b = parse(1);
        assert_eq!(b.window_label, "7d:fable (?)");
        assert_eq!(b.group.as_deref(), Some("fable"));
        // Valid duration: the label is reformatted as `7d`.
        let b = parse(604_800_000);
        assert_eq!(b.window_label, "7d");
        assert_eq!(b.group.as_deref(), Some("fable"));
        // A generic window id does not hide the tier the labels name.
        let json = r#"{"reports":[{"provider":"anthropic","limits":[{"scope":{"tier":"fable"},
            "window":{"id":"7d","label":"7d:fable","durationMs":604800000},"amount":{"usedFraction":1,"unit":"percent"}}]}]}"#;
        let b = parse_omp_usage_json(json, now()).unwrap().remove(0);
        assert_eq!(b.group.as_deref(), Some("fable"));
    }

    #[test]
    fn labelled_fallback_ids_survive_a_missing_sibling() {
        let window = |label: &str| {
            format!(
                r#"{{"window":{{"label":"{label}","durationMs":604800000}},"amount":{{"usedFraction":0.5,"unit":"percent"}}}}"#
            )
        };
        let parse = |limits: &[String]| -> Vec<String> {
            let json = format!(
                r#"{{"reports":[{{"provider":"anthropic","limits":[{}]}}]}}"#,
                limits.join(",")
            );
            parse_omp_usage_json(&json, now())
                .unwrap()
                .into_iter()
                .map(|b| b.id)
                .collect()
        };
        let both = parse(&[window("Weekly A"), window("Weekly B")]);
        assert_eq!(both[1], parse(&[window("Weekly B")])[0]);
        assert_ne!(both[0], both[1]);
    }

    #[test]
    fn control_characters_are_escaped_in_display_text() {
        let json = r#"{"reports":[{"provider":"anthropic","metadata":{"plan":"Pro\u001b[2J"},
            "limits":[{"id":"anthropic:x","scope":{"tier":"a\nb"},"window":{"label":"line1\nline2"},
            "amount":{"usedFraction":0.5,"unit":"percent"}}]}]}"#;
        let b = &parse_omp_usage_json(json, now()).unwrap()[0];
        assert_eq!(b.window_label, r"line1\u{a}line2");
        assert_eq!(b.plan_type.as_deref(), Some(r"Pro\u{1b}[2J"));
        assert!(!b.window_label.chars().any(char::is_control));
        // Escaping is injective: a literal `\u{a}` stays apart from a newline.
        assert_eq!(escape_controls("a\nb"), r"a\u{a}b");
        assert_eq!(escape_controls(r"a\u{a}b"), r"a\\u{a}b");
    }

    #[test]
    fn huge_numeric_credential_ids_stay_distinct() {
        let json = r#"{"reports":[
          {"provider":"anthropic","metadata":{"credentialId":18446744073709551616},"limits":[{"id":"anthropic:5h","amount":{"usedFraction":0.2,"unit":"percent"}}]},
          {"provider":"anthropic","metadata":{"credentialId":18446744073709551617},"limits":[{"id":"anthropic:5h","amount":{"usedFraction":0.3,"unit":"percent"}}]}]}"#;
        let buckets = parse_omp_usage_json(json, now()).unwrap();
        assert_eq!(buckets.len(), 2);
        assert_ne!(buckets[0].account, buckets[1].account);
        assert_ne!(buckets[0].id, buckets[1].id);
    }

    #[test]
    fn window_bound_is_checked_before_rounding() {
        let parse = |ms: u64| {
            let json = format!(
                r#"{{"reports":[{{"provider":"anthropic","limits":[{{"id":"anthropic:x",
                "window":{{"id":"x","durationMs":{ms}}},"amount":{{"usedFraction":0.5,"unit":"percent"}}}}]}}]}}"#
            );
            parse_omp_usage_json(&json, now()).unwrap()[0].window_minutes
        };
        assert_eq!(parse(MAX_WINDOW_MS), Some(MAX_WINDOW_MS / 60_000));
        // Rounds down to the maximum minute count, but the raw duration is over the bound.
        assert_eq!(parse(MAX_WINDOW_MS + 59_999), None);
        assert_eq!(parse(59_999), None);

        // A rejected duration does not let a `7d` text label pass as a weekly window.
        let json = format!(
            r#"{{"reports":[{{"provider":"anthropic","limits":[{{"id":"anthropic:7d",
            "window":{{"id":"7d","durationMs":{}}},"amount":{{"usedFraction":1,"unit":"percent"}}}}]}}]}}"#,
            MAX_WINDOW_MS + 1
        );
        let b = &parse_omp_usage_json(&json, now()).unwrap()[0];
        assert_eq!(b.window_minutes, None);
        // `QuotaBucket::is_weekly` matches 10 080 minutes or the exact label `7d`.
        assert_eq!(b.window_label, "7d (?)");

        // A real and a rejected `7d` window without ids keep distinct bucket ids.
        let json = format!(
            r#"{{"reports":[{{"provider":"anthropic","limits":[
              {{"window":{{"label":"7d","durationMs":604800000}},"amount":{{"usedFraction":0.1,"unit":"percent"}}}},
              {{"window":{{"label":"7d","durationMs":{}}},"amount":{{"usedFraction":0.2,"unit":"percent"}}}}]}}]}}"#,
            MAX_WINDOW_MS + 1
        );
        let both = parse_omp_usage_json(&json, now()).unwrap();
        assert_eq!(both.len(), 2);
        assert_ne!(both[0].id, both[1].id);

        // The rejected mark still fits the label cap.
        let label = "L".repeat(MAX_TEXT_CHARS);
        let json = format!(
            r#"{{"reports":[{{"provider":"anthropic","limits":[{{"id":"anthropic:z",
            "window":{{"label":"{label}","durationMs":{}}},"amount":{{"usedFraction":1,"unit":"percent"}}}}]}}]}}"#,
            MAX_WINDOW_MS + 1
        );
        let b = &parse_omp_usage_json(&json, now()).unwrap()[0];
        assert_eq!(b.window_label.chars().count(), MAX_TEXT_CHARS);
        assert!(b.window_label.ends_with(REJECTED_MARK));
    }

    #[test]
    fn credential_suffix_contract() {
        use serde_json::{Value, json};
        let s =
            |v: Value| credential_suffix(Some(&serde_json::value::to_raw_value(&v).unwrap()), 7);
        let lit =
            |t: &str| credential_suffix(Some(&RawValue::from_string(t.to_string()).unwrap()), 7);

        assert_eq!(s(json!(98)), "98");
        assert_eq!(s(json!("abc_123")), "abc_123");
        assert_eq!(credential_suffix(None, 7), "o7");
        assert_eq!(s(Value::Null), "o7");
        assert_eq!(s(json!(true)), "o7");

        // Over-long word ids are hashed rather than copied into every label.
        let long = "a".repeat(MAX_CREDENTIAL_ID_CHARS + 1);
        let hashed = s(json!(long));
        assert!(hashed.starts_with('h') && hashed.len() == 17, "{hashed}");
        let max = "a".repeat(MAX_CREDENTIAL_ID_CHARS);
        assert_eq!(s(json!(max.clone())), max);

        // Classes are disjoint: strings shaped like a numeric, ordinal or hashed suffix are
        // hashed, so they cannot equal one.
        for reserved in ["98", "o2", "o7", "h0123456789abcdef", "n0123456789abcdef"] {
            let out = s(json!(reserved));
            assert_ne!(out, reserved);
            assert!(out.starts_with('h') && out.len() == 17, "{out}");
        }
        assert_ne!(s(json!("98")), s(json!(98)));
        assert_ne!(s(json!("o7")), credential_suffix(None, 7));
        // Near-misses stay verbatim.
        for kept in [
            "o",
            "h",
            "o2x",
            "habc",
            "h0123abcd",
            "h0123456789abcdez",
            "n1",
            "work_1",
        ] {
            assert_eq!(s(json!(kept)), kept);
        }

        // Pin the hash: FNV-1a 64 of "a" is af63dc4c8601ec8c; of "" is the offset basis.
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(s(json!("")), "hcbf29ce484222325");
        // The JSON type is part of the hash: the number -5 and the string "-5" differ.
        // The JSON type is the prefix, outside the digest: the number -5 and the string "-5"
        // share a digest but never a suffix.
        assert_eq!(s(json!(-5)), format!("n{:016x}", fnv1a64(b"-5")));
        assert_eq!(s(json!("-5")), format!("h{:016x}", fnv1a64(b"-5")));
        // A pair whose 32-bit prefixes collided under the old 8-digit form.
        assert_ne!(s(json!(-143773)), s(json!("22382")));
        // Numbers are classified from the literal: integers past u64::MAX, which an f64
        // would round together, stay distinct; u64::MAX itself stays decimal.
        assert_eq!(lit("18446744073709551615"), "18446744073709551615");
        let (a, b) = (lit("18446744073709551616"), lit("18446744073709551617"));
        assert!(
            a.starts_with('n') && b.starts_with('n') && a.len() == 17,
            "{a}"
        );
        assert_ne!(a, b);
        assert_eq!(lit(" 98 "), "98");
        assert_ne!(lit("-0"), lit("0"));
        assert_ne!(lit("1e2"), lit("100"));

        // Ids that sanitization would alter are hashed, so `a-b` cannot collide with `ab`
        // or `a_b`, and no suffix ever contains a dash.
        let dashed = s(json!("a-b"));
        assert!(dashed.starts_with('h') && dashed.len() == 17);
        assert_ne!(dashed, s(json!("ab")));
        assert_ne!(dashed, s(json!("a_b")));
        assert_eq!(s(json!("a_b")), "a_b");
        assert_ne!(s(json!("a-b")), s(json!("a.b")));
        assert_eq!(s(json!("a-b")), s(json!("a-b")), "deterministic");
        for v in [
            json!("a-b"),
            json!(" x "),
            json!("é"),
            json!(-5),
            json!(1.5),
        ] {
            let out = s(v);
            assert!(!out.contains('-') && !out.is_empty(), "{out}");
        }

        // End to end: a dashed id still yields a label that splits at the last dash.
        let json = r#"{"reports":[{"provider":"github-copilot","metadata":{"credentialId":"x-y"},
          "limits":[{"id":"c:m","amount":{"usedFraction":0.1,"unit":"percent"}}]}]}"#;
        let buckets = parse_omp_usage_json(json, now()).unwrap();
        let (upstream, suffix) = buckets[0].account.rsplit_once('-').unwrap();
        assert_eq!(upstream, "github-copilot");
        assert_eq!(suffix, s(json!("x-y")));
    }

    #[test]
    fn parse_errors_do_not_quote_payload_values() {
        for bad in [
            r#"{"reports":"SECRET-VALUE-1"}"#,
            r#"{"reports":[{"provider":"a","limits":[{"amount":{"used":"SECRET-VALUE-2"}}]}]}"#,
            r#"{"reports":[{"provider":SECRET-VALUE-3}]}"#,
        ] {
            let err = parse_omp_usage_json(bad, now()).unwrap_err();
            assert!(!err.message.contains("SECRET"), "{}", err.message);
            assert!(err.message.contains("line 1"), "{}", err.message);
        }
    }

    #[test]
    fn rejects_empty_and_bad_json() {
        assert!(parse_omp_usage_json("   ", now()).is_err());
        let err = parse_omp_usage_json("not json", now()).unwrap_err();
        assert_eq!(err.provider, "omp");
        assert!(err.message.contains("parse"));
        // Valid JSON that is not a usage payload is also an error.
        assert!(parse_omp_usage_json(r#"{"foo":1}"#, now()).is_err());
    }

    #[test]
    fn oversized_window_duration_does_not_panic_in_parse_or_pacing() {
        use crate::pacing::PacingThresholds;
        use crate::pacing::compute_pacing;

        let huge = [
            u64::MAX.to_string(),
            (i64::MAX as u64).to_string(),
            // ~1000 years: inside chrono's TimeDelta range but beyond any real quota window.
            (1000u64 * 366 * 86_400_000).to_string(),
            (MAX_WINDOW_MS + 1).to_string(),
        ];
        for duration in huge {
            let json = format!(
                r#"{{"reports":[{{"provider":"anthropic","limits":[{{"id":"anthropic:x",
                "window":{{"id":"x","durationMs":{duration},"resetsAt":1797926400000}},
                "amount":{{"usedFraction":0.5,"unit":"percent"}}}}]}}]}}"#
            );
            let buckets = parse_omp_usage_json(&json, now()).unwrap();
            assert_eq!(buckets.len(), 1);
            let b = &buckets[0];
            assert_eq!(b.window_minutes, None, "durationMs={duration}");
            let _ = compute_pacing(
                b.used_pct,
                b.window_minutes,
                b.resets_at,
                now(),
                &b.provider,
                &b.window_label,
                &PacingThresholds::default(),
            );
        }
    }

    #[test]
    fn empty_reports_yield_no_buckets() {
        assert!(
            parse_omp_usage_json(r#"{"reports":[]}"#, now())
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn absent_binary_is_silent_and_empty() {
        let empty_path = TempDir::new().unwrap();
        let empty_home = TempDir::new().unwrap();
        let search = BinarySearch {
            env_bin: None,
            path: Some(empty_path.path().into()),
            home: Some(empty_home.path().to_path_buf()),
        };
        let provider = OmpQuotaProvider::new(OmpQuotaConfig::default());
        assert!(provider.resolve_binary(&search).unwrap().is_none());
        assert!(provider.fetch_with(&search).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn explicit_missing_binary_path_is_an_error() {
        let dir = TempDir::new().unwrap();
        let provider = OmpQuotaProvider::new(OmpQuotaConfig {
            binary_path: Some(dir.path().join("nope")),
            ..Default::default()
        });
        let err = provider.fetch().await.unwrap_err();
        assert_eq!(err.provider, "omp");
        assert!(!err.retryable);
        // Value-free: the configured path never appears in the error.
        let dir_text = dir.path().to_string_lossy().to_string();
        assert!(!err.message.contains("nope"), "{}", err.message);
        assert!(!err.message.contains(&dir_text), "{}", err.message);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_fetch_kills_wrapper_descendants() {
        let dir = TempDir::new().unwrap();
        let (script, mut reader) = fifo_wrapper(dir.path());
        let provider = OmpQuotaProvider::new(OmpQuotaConfig {
            binary_path: Some(script),
            // Far past the test: only the drop guard can stop the wrapper here.
            timeout_secs: 60,
            ..Default::default()
        });
        let task = tokio::spawn(async move { provider.fetch().await });
        let mut got = Vec::new();
        assert!(
            poll_fifo(&mut reader, &mut got, false).await,
            "descendant never started"
        );
        assert_writer_alive(&mut reader);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(
            poll_fifo(&mut reader, &mut got, true).await,
            "wrapper descendant survived cancellation"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_wrapper_descendants() {
        let dir = TempDir::new().unwrap();
        // Killing only the direct child would leave the backgrounded descendant running.
        let (script, mut reader) = fifo_wrapper(dir.path());
        let started = std::time::Instant::now();
        let provider = OmpQuotaProvider::new(OmpQuotaConfig {
            binary_path: Some(script),
            // Generous, so even a slow runner has started the descendant before the timeout.
            timeout_secs: 10,
            ..Default::default()
        });
        let task = tokio::spawn(async move { provider.fetch().await });
        let mut got = Vec::new();
        assert!(
            poll_fifo(&mut reader, &mut got, false).await,
            "wrapper descendant never started"
        );
        // The cleanup under test has not happened yet: the descendant is still running.
        assert!(
            !task.is_finished(),
            "timed out before the descendant started"
        );
        assert_writer_alive(&mut reader);
        let err = task.await.unwrap().unwrap_err();
        assert!(err.message.contains("timed out"), "{}", err.message);
        assert!(started.elapsed() < Duration::from_secs(40));
        assert!(
            poll_fifo(&mut reader, &mut got, true).await,
            "wrapper descendant survived the timeout"
        );
    }

    /// A wrapper whose backgrounded descendant opens a FIFO, writes `ready`, then blocks with
    /// the write end still open; the wrapper itself blocks too. The test holds the
    /// non-blocking read end, so EOF means every writer, the descendant included, has exited.
    /// No timing assumption is involved.
    #[cfg(unix)]
    fn fifo_wrapper(dir: &Path) -> (PathBuf, std::fs::File) {
        use std::os::unix::fs::OpenOptionsExt;
        let fifo = dir.join("ready.fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        // Opened first, so the descendant's blocking open for writing finds a reader.
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        let script = write_script(
            dir,
            "omp-wrapper",
            &format!(
                "(exec 3>'{}'; echo ready >&3; exec sleep 60) &\nsleep 60",
                fifo.display()
            ),
        );
        (script, reader)
    }

    /// The descendant still holds the FIFO's write end (a read would block, not hit EOF).
    #[cfg(unix)]
    fn assert_writer_alive(reader: &mut std::fs::File) {
        use std::io::Read;
        match reader.read(&mut [0u8; 16]) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok(0) => panic!("descendant exited before the cleanup under test"),
            Ok(_) => panic!("unexpected data on the readiness FIFO"),
            Err(e) => panic!("reading the readiness FIFO failed: {e}"),
        }
    }

    /// Polls the FIFO for up to 20 s. Without `want_eof`, true once `ready` arrived; with it,
    /// true once EOF follows `ready` (EOF before any writer connected does not count).
    #[cfg(unix)]
    async fn poll_fifo(reader: &mut std::fs::File, got: &mut Vec<u8>, want_eof: bool) -> bool {
        use std::io::Read;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut buf = [0u8; 64];
        while std::time::Instant::now() < deadline {
            let ready = got.windows(5).any(|w| w == b"ready");
            match reader.read(&mut buf) {
                Ok(0) if ready => return true,
                Ok(0) => {}
                Ok(n) => {
                    got.extend_from_slice(&buf[..n]);
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("reading the readiness FIFO failed: {e}"),
            }
            if ready && !want_eof {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_configured_binary_and_reports_failures() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();

        let ok = dir.path().join("omp-ok");
        std::fs::write(
            &ok,
            "#!/bin/sh\n[ \"$1 $2\" = \"usage --json\" ] && [ -z \"$3\" ] || exit 9\nprintf '%s' '{\"reports\":[{\"provider\":\"anthropic\",\"limits\":[{\"id\":\"anthropic:5h\",\"window\":{\"id\":\"5h\"},\"amount\":{\"usedFraction\":0.25,\"unit\":\"percent\"}}]}]}'\n",
        )
        .unwrap();
        let bad = dir.path().join("omp-bad");
        std::fs::write(&bad, "#!/bin/sh\necho boom >&2\nexit 3\n").unwrap();
        for p in [&ok, &bad] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let buckets = OmpQuotaProvider::new(OmpQuotaConfig {
            binary_path: Some(ok),
            ..Default::default()
        })
        .fetch()
        .await
        .unwrap();
        assert_eq!(buckets.len(), 1);
        assert!((buckets[0].used_pct - 25.0).abs() < 1e-9);

        let err = OmpQuotaProvider::new(OmpQuotaConfig {
            binary_path: Some(bad),
            ..Default::default()
        })
        .fetch()
        .await
        .unwrap_err();
        // Value-free: exit status and byte count only, never stderr text.
        assert!(!err.message.contains("boom"), "{}", err.message);
        assert!(err.message.contains("exit status"), "{}", err.message);
        assert!(err.message.contains("5 bytes on stderr"), "{}", err.message);
    }

    #[cfg(unix)]
    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    async fn fetch_script(path: PathBuf) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
        OmpQuotaProvider::new(OmpQuotaConfig {
            binary_path: Some(path),
            timeout_secs: 20,
            ..Default::default()
        })
        .fetch()
        .await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_bounded_and_overflow_kills_child() {
        let dir = TempDir::new().unwrap();

        // Endless stdout: must stop at the cap and kill, not wait for the timeout.
        let flood = write_script(dir.path(), "omp-flood", "exec yes SECRET-STDOUT");
        let started = std::time::Instant::now();
        let err = fetch_script(flood).await.unwrap_err();
        assert!(err.message.contains("stdout exceeded"), "{}", err.message);
        assert!(!err.message.contains("SECRET"), "{}", err.message);
        assert!(started.elapsed() < Duration::from_secs(15));

        // Oversized stderr with exit 0 is also rejected without echoing it.
        let noisy = write_script(
            dir.path(),
            "omp-noisy",
            "head -c 100000 /dev/zero | tr '\\0' S >&2\nprintf '{\"reports\":[]}'",
        );
        let err = fetch_script(noisy).await.unwrap_err();
        assert!(err.message.contains("stderr exceeded"), "{}", err.message);
        assert!(!err.message.contains("SSS"), "{}", err.message);

        // Normal output with a little stderr still succeeds.
        let ok = write_script(
            dir.path(),
            "omp-ok",
            "echo SECRET-NOTE >&2\nprintf '{\"reports\":[]}'",
        );
        assert!(fetch_script(ok).await.unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn discovery_requires_executable_regular_file() {
        use std::os::unix::fs::PermissionsExt;
        let path_dir = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let search = BinarySearch {
            env_bin: None,
            path: Some(path_dir.path().into()),
            home: Some(home.path().to_path_buf()),
        };
        let provider = OmpQuotaProvider::new(OmpQuotaConfig::default());

        // A directory named `omp` and a non-executable file are both ignored.
        std::fs::create_dir(path_dir.path().join("omp")).unwrap();
        let bun = home.path().join(".bun/bin");
        std::fs::create_dir_all(&bun).unwrap();
        let plain = bun.join("omp");
        std::fs::write(&plain, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(provider.resolve_binary(&search).unwrap().is_none());

        // Once executable it is found, as an absolute path.
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o755)).unwrap();
        let found = provider.resolve_binary(&search).unwrap().unwrap();
        assert!(found.is_absolute());
        assert!(found.ends_with(".bun/bin/omp"));
    }

    #[test]
    fn explicit_relative_binary_path_is_made_absolute() {
        // Tests run from the crate directory; its manifest is an existing file reached by a
        // relative path, with nothing written there.
        let search = BinarySearch {
            env_bin: None,
            path: None,
            home: None,
        };
        // A relative path to an existing file resolves to that same file, not a PATH lookup.
        let provider = OmpQuotaProvider::new(OmpQuotaConfig {
            binary_path: Some(PathBuf::from("Cargo.toml")),
            ..Default::default()
        });
        let resolved = provider.resolve_binary(&search).unwrap().unwrap();
        assert!(resolved.is_absolute());
        assert_eq!(
            std::fs::canonicalize(resolved).unwrap(),
            std::fs::canonicalize("Cargo.toml").unwrap()
        );
    }

    fn reset_report(provider: &str, credential_id: u32, reset_credits: &str) -> String {
        format!(
            r#"{{"reports":[{{"provider":"{provider}","metadata":{{"credentialId":{credential_id},"planType":"pro"}},
            "limits":[{{"id":"{provider}:5h","window":{{"id":"5h","durationMs":18000000,"resetsAt":1797926400000}},
            "amount":{{"usedFraction":0.1,"unit":"percent"}}}},
            {{"id":"{provider}:7d","window":{{"id":"7d","durationMs":604800000,"resetsAt":1797926400000}},
            "amount":{{"usedFraction":0.2,"unit":"percent"}}}}],
            "resetCredits":{reset_credits}}}]}}"#
        )
    }

    fn fixed_now() -> DateTime<Utc> {
        Utc.timestamp_millis_opt(1_797_700_000_000)
            .single()
            .unwrap()
    }

    #[test]
    fn codex_style_reset_credits_map_to_every_bucket() {
        let json = reset_report(
            "openai-codex",
            91,
            r#"{"availableCount":1,"credits":[
              {"grantedAt":"2026-11-26T06:25:42.581932Z","expiresAt":"2026-12-26T06:25:42.581932Z","status":"available"},
              {"grantedAt":"2026-10-01T06:25:42Z","expiresAt":"2026-11-01T06:25:42Z","status":"expired"}]}"#,
        );
        let buckets = parse_omp_usage_json(&json, fixed_now()).unwrap();
        assert_eq!(buckets.len(), 2);
        for b in &buckets {
            let rc = b.reset_credits.as_ref().expect("reset credits");
            assert_eq!(rc.usable, 1);
            assert_eq!(rc.saved, 1);
            assert_eq!(
                rc.expires_at.unwrap().to_rfc3339(),
                "2026-12-26T06:25:42+00:00"
            );
            assert!(rc.clears.is_empty());
        }
    }

    #[test]
    fn anthropic_style_reset_credits_use_usable_credit_and_normalize_clears() {
        let json = reset_report(
            "anthropic",
            98,
            r#"{"availableCount":4,"redeemableCount":1,"nextCreditId":"full-reset-2612","eligible":true,"credits":[
              {"id":"full-reset-2612","remainingCount":1,"usable":true,
               "clears":["anthropic:5h","anthropic:7d","anthropic:7d:fable","anthropic:reset:seven_day_cowork"],
               "expiresAt":"2026-12-25T07:59:00.000Z","status":"available"},
              {"id":"launch-fable","remainingCount":1,"usable":false,
               "clears":["anthropic:5h","anthropic:7d:fable"],
               "expiresAt":"2026-12-24T07:59:00.000Z","status":"unavailable"}]}"#,
        );
        let buckets = parse_omp_usage_json(&json, fixed_now()).unwrap();
        assert_eq!(buckets.len(), 2);
        let rc = buckets[0].reset_credits.as_ref().unwrap();
        assert_eq!(buckets[0].reset_credits, buckets[1].reset_credits);
        assert_eq!((rc.usable, rc.saved), (1, 4));
        assert_eq!(rc.clears, vec!["5h".to_string(), "7d".to_string()]);
        assert_eq!(
            rc.expires_at.unwrap().to_rfc3339(),
            "2026-12-25T07:59:00+00:00"
        );
        let out = serde_json::to_value(rc).unwrap();
        assert_eq!(out["expires_at"], "2026-12-25T07:59:00Z");
    }

    #[test]
    fn reports_without_saved_resets_have_no_reset_credits() {
        for rc in ["null", r#"{"availableCount":0,"credits":[]}"#] {
            let json = reset_report("anthropic", 98, rc);
            let buckets = parse_omp_usage_json(&json, fixed_now()).unwrap();
            assert!(!buckets.is_empty());
            assert!(buckets.iter().all(|b| b.reset_credits.is_none()));
        }
    }
}
