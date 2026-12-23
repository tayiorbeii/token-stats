//! Codex local session quota provider (`~/.codex/sessions/**/*.jsonl`).

use crate::config::CodexQuotaConfig;
use crate::provider::{QuotaProvider, RawQuotaBucket};
use crate::types::{ProviderQuotaError, QuotaProviderKind, format_window_label};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tracing::debug;

/// Reads Codex `rate_limits` from local rollout session JSONL files without network calls.
#[derive(Debug, Clone)]
pub struct CodexQuotaProvider {
    config: CodexQuotaConfig,
}

impl CodexQuotaProvider {
    /// Create a Codex quota provider using the supplied configuration.
    pub fn new(config: CodexQuotaConfig) -> Self {
        Self { config }
    }

    fn resolve_sessions_dir(&self) -> Option<PathBuf> {
        if let Some(ref dir) = self.config.sessions_dir {
            return Some(dir.clone());
        }
        if let Ok(codex_home) = std::env::var("CODEX_HOME") {
            return Some(PathBuf::from(codex_home).join("sessions"));
        }
        dirs::home_dir().map(|h| h.join(".codex").join("sessions"))
    }
}

#[async_trait]
impl QuotaProvider for CodexQuotaProvider {
    fn kind(&self) -> QuotaProviderKind {
        QuotaProviderKind::Codex
    }

    async fn fetch(&self) -> std::result::Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
        let Some(sessions_dir) = self.resolve_sessions_dir() else {
            return Ok(Vec::new());
        };
        let max_files = self.config.max_files_to_scan.max(1);

        tokio::task::spawn_blocking(move || scan_codex_sessions(&sessions_dir, max_files))
            .await
            .map_err(|e| ProviderQuotaError {
                provider: QuotaProviderKind::Codex.as_str().to_string(),
                message: format!("Codex quota task failed: {e}"),
                retryable: true,
            })?
    }
}

#[derive(Deserialize)]
struct RawEventLine {
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(default)]
    payload: Option<RawPayload>,
}

#[derive(Deserialize)]
struct RawPayload {
    #[serde(default)]
    rate_limits: Option<RawRateLimits>,
}

#[derive(Deserialize, Clone)]
struct RawRateLimits {
    #[serde(default)]
    limit_id: Option<String>,
    #[serde(default)]
    limit_name: Option<String>,
    #[serde(default)]
    primary: Option<RawWindowLimit>,
    #[serde(default)]
    secondary: Option<RawWindowLimit>,
    #[serde(default)]
    credits: Option<RawCredits>,
    #[serde(default)]
    plan_type: Option<String>,
}

#[derive(Deserialize, Clone)]
struct RawWindowLimit {
    used_percent: f64,
    #[serde(default)]
    window_minutes: Option<u64>,
    #[serde(default)]
    resets_at: Option<i64>,
}

#[derive(Deserialize, Clone)]
struct RawCredits {
    #[serde(default)]
    has_credits: Option<bool>,
    #[serde(default)]
    balance: Option<serde_json::Value>,
}

struct LatestRateLimit {
    observed_at: DateTime<Utc>,
    file_mtime: SystemTime,
    seq: u64,
    limits: RawRateLimits,
}

fn parse_balance(credits: &Option<RawCredits>) -> Option<f64> {
    let credits = credits.as_ref()?;
    if credits.has_credits == Some(false) {
        return None;
    }
    match credits.balance.as_ref()? {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn scan_codex_sessions(
    sessions_dir: &Path,
    max_files: usize,
) -> std::result::Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
    if !sessions_dir.exists() {
        debug!(
            "Codex sessions directory not found: {}",
            sessions_dir.display()
        );
        return Ok(Vec::new());
    }

    let mut files: Vec<(SystemTime, PathBuf)> = walkdir::WalkDir::new(sessions_dir)
        .min_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "jsonl"))
        .map(|e| {
            let mtime = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (mtime, e.into_path())
        })
        .collect();

    // Scan newest files first
    files.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    files.truncate(max_files);

    let mut latest_by_limit: HashMap<String, LatestRateLimit> = HashMap::new();
    let mut seq = 0u64;

    for (file_mtime, path) in files {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(|l| l.ok()) {
            if !line.contains("\"rate_limits\"") {
                continue;
            }
            let Ok(event) = serde_json::from_str::<RawEventLine>(&line) else {
                continue;
            };
            let Some(limits) = event.payload.and_then(|p| p.rate_limits) else {
                continue;
            };

            seq += 1;
            let observed_at = event
                .timestamp
                .as_deref()
                .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|| DateTime::<Utc>::from(file_mtime));

            let limit_id = limits
                .limit_id
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "codex".to_string());

            let should_replace = match latest_by_limit.get(&limit_id) {
                Some(existing) => {
                    (observed_at, file_mtime, seq)
                        > (existing.observed_at, existing.file_mtime, existing.seq)
                }
                None => true,
            };

            if should_replace {
                latest_by_limit.insert(
                    limit_id,
                    LatestRateLimit {
                        observed_at,
                        file_mtime,
                        seq,
                        limits,
                    },
                );
            }
        }
    }

    let mut buckets = Vec::new();
    for (limit_id, entry) in latest_by_limit {
        let credits_balance = parse_balance(&entry.limits.credits);
        let plan_type = entry.limits.plan_type.clone();
        let group = entry.limits.limit_name.clone();

        let primary_label = entry
            .limits
            .primary
            .as_ref()
            .and_then(|w| w.window_minutes)
            .map(format_window_label);
        let secondary_label = entry
            .limits
            .secondary
            .as_ref()
            .and_then(|w| w.window_minutes)
            .map(format_window_label);
        let labels_collide = primary_label.is_some() && primary_label == secondary_label;

        for (slot, maybe_win) in [
            ("primary", entry.limits.primary),
            ("secondary", entry.limits.secondary),
        ] {
            let Some(win) = maybe_win else {
                continue;
            };
            let window_label = win
                .window_minutes
                .map(format_window_label)
                .unwrap_or_else(|| slot.to_string());
            let id = if labels_collide {
                format!("codex:{limit_id}:{slot}:{window_label}")
            } else {
                format!("codex:{limit_id}:{window_label}")
            };
            let resets_at = win
                .resets_at
                .and_then(|secs| DateTime::from_timestamp(secs, 0));

            buckets.push(RawQuotaBucket {
                id,
                provider: QuotaProviderKind::Codex.as_str().to_string(),
                account: limit_id.clone(),
                group: group.clone(),
                window_label,
                window_minutes: win.window_minutes,
                used_pct: win.used_percent,
                resets_at,
                credits_balance,
                plan_type: plan_type.clone(),
                source: "local_codex_jsonl".to_string(),
                observed_at: entry.observed_at,
                upstream_provider: None,
                account_key: None,
                reset_credits: None,
            });
        }
    }

    Ok(buckets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_missing_sessions_dir_returns_empty() {
        let provider = CodexQuotaProvider::new(CodexQuotaConfig {
            enabled: true,
            sessions_dir: Some(PathBuf::from("/nonexistent/codex/sessions")),
            max_files_to_scan: 10,
        });
        let buckets = provider.fetch().await.unwrap();
        assert!(buckets.is_empty());
    }

    #[tokio::test]
    async fn test_parses_primary_secondary_and_string_or_float_credits() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("2026/12/11");
        std::fs::create_dir_all(&sub).unwrap();

        let older = sub.join("rollout-old.jsonl");
        let newer = sub.join("rollout-new.jsonl");

        // Older event (plus malformed line that must be skipped cleanly)
        std::fs::write(
            &older,
            concat!(
                "not json\n",
                r#"{"timestamp":"2026-12-10T10:00:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1797492547},"credits":{"has_credits":true,"balance":900.5},"plan_type":"pro"}}}"#,
                "\n"
            ),
        )
        .unwrap();

        // Newer event with both primary + secondary and string credits
        std::fs::write(
            &newer,
            concat!(
                r#"{"timestamp":"2026-12-10T19:09:36.757Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","limit_name":"Main","primary":{"used_percent":5.0,"window_minutes":10080,"resets_at":1797492547},"secondary":{"used_percent":22.5,"window_minutes":300,"resets_at":1796900000},"credits":{"has_credits":true,"balance":"12307.8017055000"},"plan_type":"pro"}}}"#,
                "\n"
            ),
        )
        .unwrap();

        let provider = CodexQuotaProvider::new(CodexQuotaConfig {
            enabled: true,
            sessions_dir: Some(dir.path().to_path_buf()),
            max_files_to_scan: 10,
        });
        let mut buckets = provider.fetch().await.unwrap();
        buckets.sort_by(|a, b| a.window_label.cmp(&b.window_label));

        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0].window_label, "5h");
        assert_eq!(buckets[0].used_pct, 22.5);
        assert_eq!(buckets[1].window_label, "7d");
        assert_eq!(buckets[1].used_pct, 5.0);
        assert_eq!(buckets[1].group.as_deref(), Some("Main"));
        assert_eq!(buckets[1].plan_type.as_deref(), Some("pro"));
        assert!((buckets[1].credits_balance.unwrap() - 12307.8017055).abs() < 1e-6);
    }
}
