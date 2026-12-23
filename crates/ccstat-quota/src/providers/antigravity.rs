//! Antigravity quota provider backed by `agy usage --json`.

use crate::config::AntigravityQuotaConfig;
use crate::provider::{QuotaProvider, RawQuotaBucket};
use crate::types::{ProviderQuotaError, QuotaProviderKind, format_window_label};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const AGY_SOURCE: &str = "antigravity_agy_cli";
const MAX_ERR_LEN: usize = 200;

/// Collects Gemini and 3P (Claude/GPT) quota buckets from the local `agy` CLI.
#[derive(Debug, Clone)]
pub struct AntigravityQuotaProvider {
    config: AntigravityQuotaConfig,
}

impl AntigravityQuotaProvider {
    /// Create an Antigravity quota provider with the given configuration.
    pub fn new(config: AntigravityQuotaConfig) -> Self {
        Self { config }
    }

    fn resolve_binary(&self) -> Result<PathBuf, ProviderQuotaError> {
        if let Some(ref explicit) = self.config.binary_path {
            if explicit.is_file() {
                return Ok(explicit.clone());
            }
            return Err(ProviderQuotaError {
                provider: QuotaProviderKind::Antigravity.as_str().to_string(),
                message: format!("Antigravity binary not found at {}", explicit.display()),
                retryable: false,
            });
        }

        if let Ok(env_bin) = std::env::var("CCSTAT_AGY_BIN") {
            let trimmed = env_bin.trim();
            if !trimmed.is_empty() {
                let candidate = PathBuf::from(trimmed);
                if candidate.is_file() {
                    return Ok(candidate);
                }
                return Err(ProviderQuotaError {
                    provider: QuotaProviderKind::Antigravity.as_str().to_string(),
                    message: format!(
                        "Antigravity binary from CCSTAT_AGY_BIN not found at {}",
                        candidate.display()
                    ),
                    retryable: false,
                });
            }
        }

        if let Some(path_os) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_os) {
                if let Some(found) = find_agy_in_dir(&dir) {
                    return Ok(found);
                }
            }
        }

        if let Some(home) = dirs::home_dir() {
            let fallback_dir = home.join(".local").join("bin");
            if let Some(found) = find_agy_in_dir(&fallback_dir) {
                return Ok(found);
            }
        }

        Err(ProviderQuotaError {
            provider: QuotaProviderKind::Antigravity.as_str().to_string(),
            message: "Antigravity CLI (`agy`) not found in PATH or ~/.local/bin/agy".to_string(),
            retryable: false,
        })
    }
}

fn find_agy_in_dir(dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let names = ["agy.exe", "agy.cmd", "agy"];
    #[cfg(not(windows))]
    let names = ["agy"];

    for name in names {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[async_trait]
impl QuotaProvider for AntigravityQuotaProvider {
    fn kind(&self) -> QuotaProviderKind {
        QuotaProviderKind::Antigravity
    }

    async fn fetch(&self) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
        let binary = self.resolve_binary()?;
        let timeout_secs = self.config.timeout_secs.max(1);
        let timeout = Duration::from_secs(timeout_secs);

        let mut cmd = Command::new(&binary);
        cmd.arg("usage")
            .arg("--json")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let output = match tokio::time::timeout(timeout, cmd.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(err)) => {
                let retryable = err.kind() != std::io::ErrorKind::NotFound;
                return Err(ProviderQuotaError {
                    provider: QuotaProviderKind::Antigravity.as_str().to_string(),
                    message: format!("Failed to execute `{}`: {err}", binary.display()),
                    retryable,
                });
            }
            Err(_) => {
                return Err(ProviderQuotaError {
                    provider: QuotaProviderKind::Antigravity.as_str().to_string(),
                    message: format!(
                        "Antigravity CLI (`agy usage --json`) timed out after {timeout_secs}s"
                    ),
                    retryable: true,
                });
            }
        };

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let snippet = sanitize_snippet(&stderr);
            let detail = if snippet.is_empty() {
                format!("exit status {}", output.status)
            } else {
                format!("exit status {}: {snippet}", output.status)
            };
            return Err(ProviderQuotaError {
                provider: QuotaProviderKind::Antigravity.as_str().to_string(),
                message: format!("Antigravity CLI failed ({detail})"),
                retryable: true,
            });
        }

        let stdout = String::from_utf8(output.stdout).map_err(|err| ProviderQuotaError {
            provider: QuotaProviderKind::Antigravity.as_str().to_string(),
            message: format!("Invalid UTF-8 from Antigravity CLI: {err}"),
            retryable: false,
        })?;

        parse_agy_usage_json(&stdout, Utc::now())
    }
}

#[derive(Deserialize)]
struct AgyUsageResponse {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    response: Option<String>,
    #[serde(default)]
    command: Option<AgyCommand>,
}

#[derive(Deserialize)]
struct AgyCommand {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    data: Option<AgyCommandData>,
}

#[derive(Deserialize)]
struct AgyCommandData {
    #[serde(default)]
    groups: Vec<AgyQuotaGroup>,
}

#[derive(Deserialize)]
struct AgyQuotaGroup {
    name: String,
    #[serde(default)]
    buckets: Vec<AgyQuotaBucket>,
}

#[derive(Deserialize)]
struct AgyQuotaBucket {
    id: String,
    #[serde(default)]
    window: Option<String>,
    remaining_fraction: f64,
    #[serde(default)]
    reset_time: Option<String>,
}

/// Parse raw stdout from `agy usage --json` into normalized quota buckets.
pub fn parse_agy_usage_json(
    stdout: &str,
    now: DateTime<Utc>,
) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
    let provider_name = QuotaProviderKind::Antigravity.as_str().to_string();
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(ProviderQuotaError {
            provider: provider_name,
            message: "Antigravity CLI returned empty output".to_string(),
            retryable: true,
        });
    }

    let parsed: AgyUsageResponse =
        serde_json::from_str(trimmed).map_err(|err| ProviderQuotaError {
            provider: provider_name.clone(),
            message: format!("Failed to parse `agy usage --json` output: {err}"),
            retryable: false,
        })?;

    if let Some(ref status) = parsed.status
        && !status.eq_ignore_ascii_case("SUCCESS")
    {
        let detail = parsed
            .response
            .as_deref()
            .map(sanitize_snippet)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| sanitize_snippet(status));
        return Err(ProviderQuotaError {
            provider: provider_name,
            message: format!("Antigravity CLI returned status `{status}`: {detail}"),
            retryable: true,
        });
    }

    let command = parsed.command.ok_or_else(|| ProviderQuotaError {
        provider: provider_name.clone(),
        message: "Missing `command` field in `agy usage --json` output".to_string(),
        retryable: false,
    })?;

    if let Some(ref cmd_name) = command.name
        && cmd_name != "usage"
    {
        return Err(ProviderQuotaError {
            provider: provider_name,
            message: format!("Unexpected `agy` command payload: `{cmd_name}`"),
            retryable: false,
        });
    }

    let data = command.data.ok_or_else(|| ProviderQuotaError {
        provider: provider_name.clone(),
        message: "Missing `command.data` field in `agy usage --json` output".to_string(),
        retryable: false,
    })?;

    let mut buckets = Vec::new();
    for group in data.groups {
        let group_name = Some(group.name.trim().to_string()).filter(|s| !s.is_empty());

        for bucket in group.buckets {
            let raw_id = bucket.id.trim();
            if raw_id.is_empty() {
                continue;
            }

            let window_minutes = parse_agy_window_minutes(bucket.window.as_deref());
            let window_label = window_minutes
                .map(format_window_label)
                .or_else(|| {
                    bucket
                        .window
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| raw_id.to_string());

            let remaining = if bucket.remaining_fraction.is_finite() {
                bucket.remaining_fraction.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let used_pct = ((1.0 - remaining) * 100.0).clamp(0.0, 100.0);

            let resets_at = bucket
                .reset_time
                .as_deref()
                .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
                .map(|dt| dt.with_timezone(&Utc));

            buckets.push(RawQuotaBucket {
                id: format!("antigravity:{raw_id}"),
                provider: provider_name.clone(),
                account: "default".to_string(),
                group: group_name.clone(),
                window_label,
                window_minutes,
                used_pct,
                resets_at,
                credits_balance: None,
                plan_type: None,
                source: AGY_SOURCE.to_string(),
                observed_at: now,
                upstream_provider: None,
                account_key: None,
                reset_credits: None,
            });
        }
    }

    Ok(buckets)
}

/// Map Antigravity `window` labels (e.g. `"5h"`, `"weekly"`) to window duration in minutes.
pub fn parse_agy_window_minutes(window: Option<&str>) -> Option<u64> {
    let raw = window?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }

    match raw.as_str() {
        "weekly" | "week" | "1w" => return Some(10_080),
        "daily" | "day" | "1d" => return Some(1_440),
        "monthly" | "month" | "1mo" => return Some(43_200),
        "hourly" | "hour" | "1h" => return Some(60),
        "five-hour" | "five_hour" | "5hr" => return Some(300),
        _ => {}
    }

    if let Some(num) = raw.strip_suffix('h')
        && let Ok(hours) = num.parse::<u64>()
        && hours > 0
    {
        return hours.checked_mul(60);
    }
    if let Some(num) = raw.strip_suffix('d')
        && let Ok(days) = num.parse::<u64>()
        && days > 0
    {
        return days.checked_mul(1_440);
    }
    if let Some(num) = raw.strip_suffix('w')
        && let Ok(weeks) = num.parse::<u64>()
        && weeks > 0
    {
        return weeks.checked_mul(10_080);
    }
    if let Some(num) = raw.strip_suffix("min").or_else(|| raw.strip_suffix('m'))
        && let Ok(mins) = num.parse::<u64>()
        && mins > 0
    {
        return Some(mins);
    }

    None
}

fn sanitize_snippet(raw: &str) -> String {
    let collapsed: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = collapsed.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = trimmed.chars().count();
    if count <= MAX_ERR_LEN {
        return trimmed;
    }
    let mut out: String = trimmed.chars().take(MAX_ERR_LEN - 3).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuotaEngine;
    use crate::config::QuotaConfig;
    use crate::types::{PacingState, QuotaProviderKind};
    use tempfile::TempDir;

    const SAMPLE_AGY_JSON: &str = r#"{
      "conversation_id": "",
      "status": "SUCCESS",
      "response": "ok",
      "duration_seconds": 0,
      "num_turns": 0,
      "command": {
        "name": "usage",
        "data": {
          "description": "Usage limits",
          "groups": [
            {
              "name": "Gemini Models",
              "description": "Models within this group: Gemini 4",
              "buckets": [
                {
                  "id": "gemini-weekly",
                  "name": "Weekly Limit Remaining",
                  "window": "weekly",
                  "remaining_fraction": 0.8292394876480103,
                  "reset_time": "2026-12-17T07:18:59Z"
                },
                {
                  "id": "gemini-5h",
                  "name": "Five Hour Limit Remaining",
                  "window": "5h",
                  "remaining_fraction": 0.9510968327522278,
                  "reset_time": "2026-12-11T10:59:56Z"
                }
              ]
            },
            {
              "name": "Claude and GPT models",
              "description": "Models within this group: Claude Opus 5.5, Claude Sonnet 5.5",
              "buckets": [
                {
                  "id": "3p-weekly",
                  "name": "Weekly Limit Remaining",
                  "window": "weekly",
                  "remaining_fraction": 1
                },
                {
                  "id": "3p-5h",
                  "name": "Five Hour Limit Remaining",
                  "window": "5h",
                  "remaining_fraction": 1
                }
              ]
            }
          ]
        }
      }
    }"#;

    #[test]
    fn test_parse_agy_usage_json_extracts_gemini_and_3p_buckets() {
        let now = DateTime::parse_from_rfc3339("2026-12-11T06:40:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let buckets = parse_agy_usage_json(SAMPLE_AGY_JSON, now).unwrap();
        assert_eq!(buckets.len(), 4);

        let gem_weekly = &buckets[0];
        assert_eq!(gem_weekly.id, "antigravity:gemini-weekly");
        assert_eq!(gem_weekly.provider, "antigravity");
        assert_eq!(gem_weekly.account, "default");
        assert_eq!(gem_weekly.group.as_deref(), Some("Gemini Models"));
        assert_eq!(gem_weekly.window_label, "7d");
        assert_eq!(gem_weekly.window_minutes, Some(10_080));
        assert!((gem_weekly.used_pct - 17.07605123519897).abs() < 1e-6);
        assert!(gem_weekly.resets_at.is_some());
        assert_eq!(gem_weekly.source, AGY_SOURCE);

        let gem_5h = &buckets[1];
        assert_eq!(gem_5h.id, "antigravity:gemini-5h");
        assert_eq!(gem_5h.window_label, "5h");
        assert_eq!(gem_5h.window_minutes, Some(300));
        assert!((gem_5h.used_pct - 4.890316724777222).abs() < 1e-6);

        let claude_weekly = &buckets[2];
        assert_eq!(claude_weekly.id, "antigravity:3p-weekly");
        assert_eq!(
            claude_weekly.group.as_deref(),
            Some("Claude and GPT models")
        );
        assert_eq!(claude_weekly.window_label, "7d");
        assert_eq!(claude_weekly.window_minutes, Some(10_080));
        assert!((claude_weekly.used_pct - 0.0).abs() < 1e-9);
        assert_eq!(claude_weekly.resets_at, None);

        let claude_5h = &buckets[3];
        assert_eq!(claude_5h.id, "antigravity:3p-5h");
        assert_eq!(claude_5h.window_label, "5h");
        assert_eq!(claude_5h.window_minutes, Some(300));
        assert!((claude_5h.used_pct - 0.0).abs() < 1e-9);
        assert_eq!(claude_5h.resets_at, None);
    }

    #[test]
    fn test_parse_agy_window_minutes_variants() {
        assert_eq!(parse_agy_window_minutes(Some("5h")), Some(300));
        assert_eq!(parse_agy_window_minutes(Some("weekly")), Some(10_080));
        assert_eq!(parse_agy_window_minutes(Some("7d")), Some(10_080));
        assert_eq!(parse_agy_window_minutes(Some("daily")), Some(1_440));
        assert_eq!(parse_agy_window_minutes(Some("30m")), Some(30));
        assert_eq!(parse_agy_window_minutes(Some("unknown")), None);
        assert_eq!(parse_agy_window_minutes(None), None);
    }

    #[tokio::test]
    async fn test_missing_explicit_binary_returns_non_retryable_error() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("does-not-exist-agy");
        let provider = AntigravityQuotaProvider::new(AntigravityQuotaConfig {
            enabled: true,
            binary_path: Some(missing),
            timeout_secs: 5,
        });

        let err = provider.fetch().await.unwrap_err();
        assert_eq!(err.provider, "antigravity");
        assert!(!err.retryable);
        assert!(err.message.contains("not found"));
    }

    #[cfg(unix)]
    fn write_executable_script(dir: &Path, name: &str, script: &str) -> PathBuf {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(name);
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(script.as_bytes()).unwrap();
        file.sync_all().unwrap();
        drop(file);

        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_fake_cli_success_and_engine_pacing() {
        let dir = TempDir::new().unwrap();
        let script = format!("#!/bin/sh\ncat <<'EOF'\n{SAMPLE_AGY_JSON}\nEOF\n");
        let bin = write_executable_script(dir.path(), "agy", &script);

        let cache_dir = TempDir::new().unwrap();
        let cfg = QuotaConfig {
            cache_path: Some(cache_dir.path().join("snapshot.json")),
            codex: crate::config::CodexQuotaConfig {
                enabled: false,
                ..Default::default()
            },
            antigravity: AntigravityQuotaConfig {
                enabled: true,
                binary_path: Some(bin),
                timeout_secs: 5,
            },
            ..Default::default()
        };

        let engine = QuotaEngine::with_default_providers(cfg);
        let snap = engine
            .collect_at(
                Some(QuotaProviderKind::Antigravity),
                true,
                DateTime::parse_from_rfc3339("2026-12-11T06:40:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
            )
            .await
            .unwrap();

        assert!(snap.provider_errors.is_empty());
        assert_eq!(snap.buckets.len(), 4);

        let claude_3p = snap
            .buckets
            .iter()
            .find(|b| b.id == "antigravity:3p-weekly")
            .unwrap();
        assert_eq!(claude_3p.pacing.state, PacingState::Unknown);
        assert_eq!(claude_3p.resets_at, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_fake_cli_timeout_isolated_in_engine() {
        let dir = TempDir::new().unwrap();
        let bin = write_executable_script(dir.path(), "agy-slow", "#!/bin/sh\nsleep 3\n");

        let cache_dir = TempDir::new().unwrap();
        let cfg = QuotaConfig {
            cache_path: Some(cache_dir.path().join("snapshot.json")),
            codex: crate::config::CodexQuotaConfig {
                enabled: false,
                ..Default::default()
            },
            antigravity: AntigravityQuotaConfig {
                enabled: true,
                binary_path: Some(bin),
                timeout_secs: 1,
            },
            ..Default::default()
        };

        let engine = QuotaEngine::with_default_providers(cfg);
        let snap = engine
            .collect(Some(QuotaProviderKind::Antigravity), true)
            .await
            .unwrap();

        assert!(snap.buckets.is_empty());
        assert_eq!(snap.provider_errors.len(), 1);
        assert_eq!(snap.provider_errors[0].provider, "antigravity");
        assert!(snap.provider_errors[0].retryable);
        assert!(snap.provider_errors[0].message.contains("timed out"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_fake_cli_nonzero_exit_sanitizes_stderr() {
        let dir = TempDir::new().unwrap();
        let long_err = "x".repeat(260);
        let script = format!("#!/bin/sh\necho \"auth failed: {long_err}\" >&2\nexit 2\n");
        let bin = write_executable_script(dir.path(), "agy-fail", &script);

        let provider = AntigravityQuotaProvider::new(AntigravityQuotaConfig {
            enabled: true,
            binary_path: Some(bin),
            timeout_secs: 5,
        });

        let err = provider.fetch().await.unwrap_err();
        assert_eq!(err.provider, "antigravity");
        assert!(err.retryable);
        assert!(err.message.contains("exit status"));
        assert!(err.message.len() < 260);
    }
}
