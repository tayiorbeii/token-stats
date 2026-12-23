//! Stateful alert deduplication, escalation detection, and webhook dispatch.

use crate::config::AlertConfig;
use crate::providers::zai::redact_secrets;
use crate::types::{PacingState, ProviderQuotaError, QuotaBucket, TokenmaxxAlert};
use ccstat_core::error::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tracing::debug;

/// Current JSON schema version for persisted alert deduplication state and webhooks.
pub const ALERT_STATE_SCHEMA_VERSION: u32 = 1;

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Persisted cooldown and escalation record for a single quota bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertBucketRecord {
    pub bucket_id: String,
    pub last_state: PacingState,
    pub last_urgency: u8,
    pub last_emitted_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_resets_at: Option<DateTime<Utc>>,
}

/// On-disk alert state file stored at `~/.cache/ccstat/quota-alerts-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertStateFile {
    pub schema_version: u32,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub records: BTreeMap<String, AlertBucketRecord>,
}

impl AlertStateFile {
    fn empty(now: DateTime<Utc>) -> Self {
        Self {
            schema_version: ALERT_STATE_SCHEMA_VERSION,
            updated_at: now,
            records: BTreeMap::new(),
        }
    }
}

/// File-backed deduplication store for [`TokenmaxxAlert`] events.
#[derive(Debug, Clone)]
pub struct AlertStore {
    path: PathBuf,
}

impl AlertStore {
    /// Create an alert state store backed by `path`.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Return the configured alert state path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read persisted alert records, falling back to an empty state on missing or corrupt files.
    pub fn read(&self) -> AlertStateFile {
        self.read_at(Utc::now())
    }

    fn read_at(&self, now: DateTime<Utc>) -> AlertStateFile {
        if !self.path.exists() {
            return AlertStateFile::empty(now);
        }
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return AlertStateFile::empty(now);
        };
        let parsed: AlertStateFile = match serde_json::from_str(&raw) {
            Ok(state) => state,
            Err(err) => {
                debug!(
                    "Ignoring corrupt quota alert state {}: {err}",
                    self.path.display()
                );
                return AlertStateFile::empty(now);
            }
        };
        if parsed.schema_version != ALERT_STATE_SCHEMA_VERSION {
            return AlertStateFile::empty(now);
        }
        parsed
    }

    /// Persist `state` atomically to disk.
    pub fn write(&self, state: &AlertStateFile) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let payload = serde_json::to_string_pretty(state)?;
        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("quota-alerts-state.json");
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path =
            self.path
                .with_file_name(format!("{file_name}.tmp.{}.{}", std::process::id(), seq));
        std::fs::write(&tmp_path, payload)?;
        std::fs::rename(&tmp_path, &self.path)?;
        Ok(())
    }

    /// Filter `alerts` against cooldown/escalation history and update persisted state.
    pub fn evaluate_and_record(
        &self,
        buckets: &[QuotaBucket],
        alerts: &[TokenmaxxAlert],
        cooldown_secs: u64,
        now: DateTime<Utc>,
    ) -> Result<Vec<TokenmaxxAlert>> {
        let mut state = self.read_at(now);
        let mut dirty = false;

        // Recovering to a non-actionable state clears cooldown history for future alerts.
        for bucket in buckets {
            if !bucket.pacing.state.is_actionable() && state.records.remove(&bucket.id).is_some() {
                dirty = true;
            }
        }

        let mut emitted = Vec::new();
        for alert in alerts {
            if !alert.state.is_actionable() {
                continue;
            }

            let should_emit = match state.records.get(&alert.bucket_id) {
                None => true,
                Some(prev) => {
                    resets_at_changed(prev.last_resets_at, alert.resets_at)
                        || is_escalation(prev.last_state, prev.last_urgency, alert.state)
                        || cooldown_secs == 0
                        || (now - prev.last_emitted_at).num_seconds() >= cooldown_secs as i64
                }
            };

            if should_emit {
                emitted.push(alert.clone());
                state.records.insert(
                    alert.bucket_id.clone(),
                    AlertBucketRecord {
                        bucket_id: alert.bucket_id.clone(),
                        last_state: alert.state,
                        last_urgency: alert.state.urgency_rank(),
                        last_emitted_at: now,
                        last_resets_at: alert.resets_at,
                    },
                );
                dirty = true;
            }
        }

        if dirty {
            state.updated_at = now;
            self.write(&state)?;
        }

        Ok(emitted)
    }
}

fn resets_at_changed(prev: Option<DateTime<Utc>>, curr: Option<DateTime<Utc>>) -> bool {
    match (prev, curr) {
        (None, Some(_)) => true,
        (Some(p), Some(c)) => (c - p).num_seconds().abs() > 120,
        _ => false,
    }
}

fn is_escalation(prev_state: PacingState, prev_urgency: u8, curr_state: PacingState) -> bool {
    if curr_state.urgency_rank() > prev_urgency {
        return true;
    }
    matches!(curr_state, PacingState::Throttle | PacingState::Exhausted)
        && !matches!(prev_state, PacingState::Throttle | PacingState::Exhausted)
}

/// Structured webhook JSON body posted when tokenmaxx alerts fire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebhookAlertPayload {
    pub schema_version: u32,
    pub event: String,
    pub emitted_at: DateTime<Utc>,
    pub alert_count: usize,
    pub alerts: Vec<TokenmaxxAlert>,
}

/// Dispatch newly emitted tokenmaxx alerts to a configured webhook endpoint.
pub async fn dispatch_alert_webhook(
    config: &AlertConfig,
    alerts: &[TokenmaxxAlert],
    now: DateTime<Utc>,
) -> std::result::Result<bool, ProviderQuotaError> {
    dispatch_alert_webhook_with_env(config, alerts, now, |key| std::env::var(key).ok()).await
}

/// Dispatch alerts to a configured webhook using a custom env-var resolver (for tests).
pub async fn dispatch_alert_webhook_with_env<F>(
    config: &AlertConfig,
    alerts: &[TokenmaxxAlert],
    now: DateTime<Utc>,
    env_lookup: F,
) -> std::result::Result<bool, ProviderQuotaError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some(webhook_url) = config
        .webhook_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };

    if alerts.is_empty() {
        return Ok(false);
    }

    let secret = resolve_webhook_secret(config, &env_lookup)?;
    let secret_slice: Vec<&str> = secret.as_deref().into_iter().collect();

    let payload = WebhookAlertPayload {
        schema_version: ALERT_STATE_SCHEMA_VERSION,
        event: "ccstat.quota.alerts".to_string(),
        emitted_at: now,
        alert_count: alerts.len(),
        alerts: alerts.to_vec(),
    };

    let client = reqwest::Client::new();
    let timeout = Duration::from_secs(config.webhook_timeout_secs.max(1));
    let mut req = client
        .post(webhook_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::USER_AGENT,
            concat!("ccstat-quota/", env!("CARGO_PKG_VERSION")),
        )
        .timeout(timeout)
        .json(&payload);

    if let Some(ref sec) = secret {
        req = req
            .bearer_auth(sec)
            .header("X-Webhook-Secret", sec.as_str());
    }

    let resp = req.send().await.map_err(|err| ProviderQuotaError {
        provider: "alerts".to_string(),
        message: format!(
            "Alert webhook request failed: {}",
            redact_secrets(&err.to_string(), &secret_slice)
        ),
        retryable: true,
    })?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let snippet = redact_secrets(&body, &secret_slice);
        let retryable =
            status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
        let message = if snippet.is_empty() {
            format!("Alert webhook returned HTTP {status}")
        } else {
            format!("Alert webhook returned HTTP {status}: {snippet}")
        };
        return Err(ProviderQuotaError {
            provider: "alerts".to_string(),
            message,
            retryable,
        });
    }

    Ok(true)
}

fn resolve_webhook_secret<F>(
    config: &AlertConfig,
    env_lookup: &F,
) -> std::result::Result<Option<String>, ProviderQuotaError>
where
    F: Fn(&str) -> Option<String>,
{
    let inline = config
        .webhook_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(env_name) = config
        .webhook_secret_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(val) = env_lookup(env_name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .or(inline)
        {
            return Ok(Some(val));
        }
        return Err(ProviderQuotaError {
            provider: "alerts".to_string(),
            message: format!("Webhook secret env var `{env_name}` is not set"),
            retryable: false,
        });
    }

    Ok(inline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacing::{PacingThresholds, build_alerts, compute_pacing};
    use chrono::{Duration, TimeZone};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn make_bucket_with_state(
        bucket_id: &str,
        used_pct: f64,
        elapsed_mins: i64,
        total_mins: u64,
        now: DateTime<Utc>,
    ) -> QuotaBucket {
        let resets_at = now + Duration::minutes(total_mins as i64 - elapsed_mins);
        let pacing = compute_pacing(
            used_pct,
            Some(total_mins),
            Some(resets_at),
            now,
            "zai",
            "5h",
            &PacingThresholds::default(),
        );
        QuotaBucket {
            id: bucket_id.to_string(),
            provider: "zai".to_string(),
            account: "default".to_string(),
            group: None,
            window_label: "5h".to_string(),
            window_minutes: Some(total_mins),
            used_pct,
            remaining_pct: 100.0 - used_pct,
            resets_at: Some(resets_at),
            resets_in_secs: Some((resets_at - now).num_seconds()),
            credits_balance: None,
            plan_type: None,
            source: "mock".to_string(),
            fetched_at: now,
            account_name: None,
            account_short: None,
            account_order: None,
            upstream_provider: None,
            account_key: None,
            reset_credits: None,
            pacing,
        }
    }

    async fn spawn_webhook_server(
        status_line: &'static str,
        resp_body: String,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;

            loop {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let end = pos + 4;
                    header_end = Some(end);
                    let hdr = String::from_utf8_lossy(&raw[..end]);
                    for line in hdr.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && raw.len() >= end + content_len
                {
                    break;
                }
            }

            let reply = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
            String::from_utf8_lossy(&raw).to_string()
        });
        (format!("http://{addr}/webhook"), handle)
    }

    #[test]
    fn test_cooldown_suppresses_duplicates_and_emits_after_expiry() {
        let dir = TempDir::new().unwrap();
        let store = AlertStore::new(dir.path().join("quota-alerts-state.json"));
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 10, 0, 0).unwrap();

        let b1 = make_bucket_with_state("zai:tokens:5h", 10.0, 240, 300, now);
        assert_eq!(b1.pacing.state, PacingState::PushHard);
        let a1 = build_alerts(std::slice::from_ref(&b1), now);
        assert_eq!(a1.len(), 1);

        // First evaluation emits
        let out1 = store.evaluate_and_record(&[b1], &a1, 1800, now).unwrap();
        assert_eq!(out1.len(), 1);

        // 10 minutes later (within 30m cooldown, same reset time & state) -> suppressed
        let t2 = now + Duration::minutes(10);
        let resets_same = now + Duration::minutes(60);
        let b2 = QuotaBucket {
            resets_at: Some(resets_same),
            resets_in_secs: Some((resets_same - t2).num_seconds()),
            pacing: compute_pacing(
                10.0,
                Some(300),
                Some(resets_same),
                t2,
                "zai",
                "5h",
                &PacingThresholds::default(),
            ),
            ..make_bucket_with_state("zai:tokens:5h", 10.0, 240, 300, now)
        };
        assert_eq!(b2.pacing.state, PacingState::PushHard);
        let a2 = build_alerts(std::slice::from_ref(&b2), t2);
        let out2 = store.evaluate_and_record(&[b2], &a2, 1800, t2).unwrap();
        assert!(out2.is_empty());

        // 31 minutes later (>= 1800s cooldown) -> emits again
        let t3 = now + Duration::minutes(31);
        let b3 = QuotaBucket {
            resets_at: Some(resets_same),
            resets_in_secs: Some((resets_same - t3).num_seconds()),
            pacing: compute_pacing(
                10.0,
                Some(300),
                Some(resets_same),
                t3,
                "zai",
                "5h",
                &PacingThresholds::default(),
            ),
            ..make_bucket_with_state("zai:tokens:5h", 10.0, 240, 300, now)
        };
        let a3 = build_alerts(std::slice::from_ref(&b3), t3);
        let out3 = store.evaluate_and_record(&[b3], &a3, 1800, t3).unwrap();
        assert_eq!(out3.len(), 1);
    }

    #[test]
    fn test_escalation_and_scarcity_flip_bypass_cooldown() {
        let dir = TempDir::new().unwrap();
        let store = AlertStore::new(dir.path().join("quota-alerts-state.json"));
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 10, 0, 0).unwrap();
        let fixed_reset = now + Duration::minutes(150);

        let make_fixed = |id: &str, used: f64, reset: DateTime<Utc>, ts: DateTime<Utc>| {
            let pacing = compute_pacing(
                used,
                Some(300),
                Some(reset),
                ts,
                "zai",
                "5h",
                &PacingThresholds::default(),
            );
            QuotaBucket {
                id: id.to_string(),
                provider: "zai".to_string(),
                account: "default".to_string(),
                group: None,
                window_label: "5h".to_string(),
                window_minutes: Some(300),
                used_pct: used,
                remaining_pct: 100.0 - used,
                resets_at: Some(reset),
                resets_in_secs: Some((reset - ts).num_seconds()),
                credits_balance: None,
                plan_type: None,
                source: "mock".to_string(),
                fetched_at: ts,
                account_name: None,
                account_short: None,
                account_order: None,
                upstream_provider: None,
                account_key: None,
                reset_credits: None,
                pacing,
            }
        };

        // 1. UpgradeTier (urgency 2) with 2h cooldown
        let b1 = make_fixed("zai:tokens:5h", 10.0, fixed_reset, now);
        assert_eq!(b1.pacing.state, PacingState::UpgradeTier);
        let a1 = build_alerts(std::slice::from_ref(&b1), now);
        assert_eq!(
            store
                .evaluate_and_record(&[b1], &a1, 7200, now)
                .unwrap()
                .len(),
            1
        );

        // 2. Escalation UpgradeTier -> PushHard (urgency 2 -> 5) within 2h cooldown -> immediate fire
        let t2 = now + Duration::minutes(80);
        let b_push_escalated = make_fixed("zai:tokens:5h", 10.0, fixed_reset, t2);
        assert_eq!(b_push_escalated.pacing.state, PacingState::PushHard);
        let a_push_escalated = build_alerts(std::slice::from_ref(&b_push_escalated), t2);
        assert_eq!(
            store
                .evaluate_and_record(&[b_push_escalated], &a_push_escalated, 7200, t2)
                .unwrap()
                .len(),
            1
        );

        // 3. Transition PushHard -> Exhausted (scarcity flip) within cooldown -> immediate fire
        let t3 = t2 + Duration::minutes(2);
        let b_exhausted = make_fixed("zai:tokens:5h", 100.0, fixed_reset, t3);
        assert_eq!(b_exhausted.pacing.state, PacingState::Exhausted);
        let a_exhausted = build_alerts(std::slice::from_ref(&b_exhausted), t3);
        assert_eq!(
            store
                .evaluate_and_record(&[b_exhausted], &a_exhausted, 7200, t3)
                .unwrap()
                .len(),
            1
        );

        // 4. Separate window: PushHard (5) -> Throttle (3) scarcity flip bypasses cooldown
        let store2 = AlertStore::new(dir.path().join("alerts-flip.json"));
        let r2 = now + Duration::minutes(90); // 30% time remaining (>= 25%), 70% elapsed
        let b_push = make_fixed("codex:default:5h", 30.0, r2, now);
        assert_eq!(b_push.pacing.state, PacingState::PushHard);
        let a_push = build_alerts(std::slice::from_ref(&b_push), now);
        assert_eq!(
            store2
                .evaluate_and_record(&[b_push], &a_push, 1800, now)
                .unwrap()
                .len(),
            1
        );

        let t_flip = now + Duration::minutes(5);
        let b_flip = make_fixed("codex:default:5h", 90.0, r2, t_flip);
        assert_eq!(b_flip.pacing.state, PacingState::Throttle);
        let a_flip = build_alerts(std::slice::from_ref(&b_flip), t_flip);
        assert_eq!(
            store2
                .evaluate_and_record(&[b_flip], &a_flip, 1800, t_flip)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn test_window_reset_rollover_and_recovery_reset_cooldown() {
        let dir = TempDir::new().unwrap();
        let store = AlertStore::new(dir.path().join("quota-alerts-state.json"));
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 10, 0, 0).unwrap();

        let b1 = make_bucket_with_state("zai:tokens:5h", 10.0, 240, 300, now);
        let a1 = build_alerts(std::slice::from_ref(&b1), now);
        assert_eq!(
            store
                .evaluate_and_record(&[b1], &a1, 1800, now)
                .unwrap()
                .len(),
            1
        );

        // Window rolled over -> new resets_at triggers immediate alert even within 5m
        let t2 = now + Duration::minutes(5);
        let b_rolled = make_bucket_with_state("zai:tokens:5h", 10.0, 240, 300, t2);
        let a_rolled = build_alerts(std::slice::from_ref(&b_rolled), t2);
        assert_eq!(
            store
                .evaluate_and_record(&[b_rolled], &a_rolled, 1800, t2)
                .unwrap()
                .len(),
            1
        );

        // Recovering to OnPace clears persisted record
        let t3 = t2 + Duration::minutes(1);
        let b_ok = QuotaBucket {
            pacing: compute_pacing(
                80.0,
                Some(300),
                Some(t2 + Duration::minutes(60)),
                t3,
                "zai",
                "5h",
                &PacingThresholds::default(),
            ),
            ..make_bucket_with_state("zai:tokens:5h", 80.0, 240, 300, t2)
        };
        assert_eq!(b_ok.pacing.state, PacingState::OnPace);
        let a_ok = build_alerts(std::slice::from_ref(&b_ok), t3);
        assert!(a_ok.is_empty());
        assert!(
            store
                .evaluate_and_record(&[b_ok], &a_ok, 1800, t3)
                .unwrap()
                .is_empty()
        );
        assert!(store.read().records.is_empty());
    }

    #[test]
    fn test_corrupt_alert_state_recovers_cleanly() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("quota-alerts-state.json");
        std::fs::write(&path, "{not-valid-json").unwrap();

        let store = AlertStore::new(path);
        let now = Utc::now();
        let b1 = make_bucket_with_state("zai:tokens:5h", 10.0, 240, 300, now);
        let a1 = build_alerts(std::slice::from_ref(&b1), now);

        let out = store.evaluate_and_record(&[b1], &a1, 1800, now).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(store.read().records.len(), 1);
    }

    #[tokio::test]
    async fn test_webhook_dispatch_posts_structured_json_and_headers() {
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let b1 = make_bucket_with_state("zai:tokens:5h", 10.0, 240, 300, now);
        let alerts = build_alerts(&[b1], now);

        let (url, handle) = spawn_webhook_server("200 OK", r#"{"ok":true}"#.to_string()).await;
        let secret = "whsec_mock_token_abc123";
        let cfg = AlertConfig {
            cooldown_secs: 1800,
            state_path: None,
            webhook_url: Some(url),
            webhook_secret_env: Some("TEST_WEBHOOK_SECRET".to_string()),
            webhook_secret: None,
            webhook_timeout_secs: 5,
        };

        let sent = dispatch_alert_webhook_with_env(&cfg, &alerts, now, move |k| {
            if k == "TEST_WEBHOOK_SECRET" {
                Some(secret.to_string())
            } else {
                None
            }
        })
        .await
        .unwrap();
        assert!(sent);

        let raw_req = handle.await.unwrap();
        let lower = raw_req.to_ascii_lowercase();
        assert!(raw_req.starts_with("POST /webhook "));
        assert!(lower.contains(&format!("authorization: bearer {secret}")));
        assert!(lower.contains(&format!("x-webhook-secret: {secret}")));

        let body = raw_req.split("\r\n\r\n").nth(1).unwrap();
        let decoded: WebhookAlertPayload = serde_json::from_str(body).unwrap();
        assert_eq!(decoded.schema_version, ALERT_STATE_SCHEMA_VERSION);
        assert_eq!(decoded.event, "ccstat.quota.alerts");
        assert_eq!(decoded.alert_count, 1);
        assert_eq!(decoded.alerts, alerts);
    }

    #[tokio::test]
    async fn test_webhook_dispatch_error_redacts_secret() {
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let b1 = make_bucket_with_state("zai:tokens:5h", 10.0, 240, 300, now);
        let alerts = build_alerts(&[b1], now);
        let secret = "whsec_secret_never_leak_999";

        let (url, handle) = spawn_webhook_server(
            "500 Internal Server Error",
            format!(r#"{{"error":"rejected Bearer {secret} ({secret})"}}"#),
        )
        .await;

        let cfg = AlertConfig {
            webhook_url: Some(url),
            webhook_secret: Some(secret.to_string()),
            webhook_timeout_secs: 5,
            ..Default::default()
        };

        let err = dispatch_alert_webhook_with_env(&cfg, &alerts, now, |_| None)
            .await
            .unwrap_err();
        assert_eq!(err.provider, "alerts");
        assert!(err.retryable);
        assert!(err.message.contains("[REDACTED]"));
        assert!(!err.message.contains(secret));

        let _ = handle.await.unwrap();
    }
}
