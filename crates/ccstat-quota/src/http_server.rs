//! Loopback HTTP server for T3 Code `usageLimitSources` (`kind: "http"`) and quota endpoints.

use crate::config::QuotaConfig;
use crate::engine::QuotaEngine;
use crate::types::{PacingState, QuotaBucket, QuotaProviderKind, QuotaSnapshot};
use ccstat_core::error::{CcstatError, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, warn};

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Native T3 Code HTTP quota source response schema (`version: 1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct T3HttpQuotaResponse {
    pub version: u32,
    pub accounts: Vec<T3HttpQuotaAccount>,
}

/// Account entry mapped to T3 Code's `HttpQuotaAccount` schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3HttpQuotaAccount {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_instance_id: Option<String>,
    pub windows: Vec<T3HttpQuotaWindow>,
}

/// Individual quota window entry mapped to T3 Code's `HttpQuotaAccount.windows[]` schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3HttpQuotaWindow {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub used_percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// Convert a [`QuotaSnapshot`] into T3 Code Nightly's native `HttpQuotaResponse` payload.
pub fn snapshot_to_t3_http_quota(
    snapshot: &QuotaSnapshot,
    provider_instance_map: &BTreeMap<String, String>,
) -> T3HttpQuotaResponse {
    let mut grouped: BTreeMap<(String, String), Vec<&QuotaBucket>> = BTreeMap::new();
    for bucket in &snapshot.buckets {
        grouped
            .entry((bucket.provider.clone(), bucket.account.clone()))
            .or_default()
            .push(bucket);
    }

    let accounts = grouped
        .into_iter()
        .map(|((provider, account), group_buckets)| {
            // Heuristic estimates never drive tokenmaxx badges.
            let max_urgency = group_buckets
                .iter()
                .filter(|b| !b.is_estimate())
                .map(|b| (b.pacing.state.urgency_rank(), b.pacing.state))
                .max_by_key(|(rank, _)| *rank)
                .map(|(_, state)| state)
                .unwrap_or(PacingState::Unknown);

            let display_base = if account.is_empty() || account == "default" || account == provider
            {
                provider.clone()
            } else {
                format!("{provider}:{account}")
            };

            let weekly_blocked = group_buckets
                .iter()
                .any(|bucket| bucket.pacing.state == PacingState::Blocked);
            let state_badge = match max_urgency {
                _ if weekly_blocked => " [WEEKLY LIMIT]",
                PacingState::PushHard => " [PUSH! · tokenmaxx]",
                PacingState::UpgradeTier => " [UPGRADE]",
                PacingState::Throttle => " [THROTTLE]",
                PacingState::Exhausted => " [EMPTY]",
                PacingState::OnPace
                | PacingState::Blocked
                | PacingState::Stale
                | PacingState::Unknown => "",
            };

            let provider_instance_id = provider_instance_map
                .get(&provider)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);

            let windows = group_buckets
                .into_iter()
                .map(|b| {
                    let kind = map_window_kind(b.window_minutes);
                    let mut win_label = if kind == "weekly" {
                        format!("Weekly ({})", b.window_label)
                    } else {
                        b.window_label.clone()
                    };
                    if let Some(ref grp) = b.group {
                        let trimmed = grp.trim();
                        if !trimmed.is_empty() && trimmed != account && trimmed != provider {
                            win_label = format!("{win_label} ({trimmed})");
                        }
                    }
                    let cue = match b.pacing.state {
                        _ if b.is_estimate() => "",
                        PacingState::PushHard => " · PUSH! flagship/fast",
                        PacingState::UpgradeTier => " · UPGRADE tier",
                        PacingState::Throttle => " · THROTTLE",
                        PacingState::Exhausted => " · EMPTY",
                        PacingState::Blocked => " · BLOCKED BY WEEKLY LIMIT",
                        PacingState::OnPace | PacingState::Stale | PacingState::Unknown => "",
                    };
                    if !cue.is_empty() {
                        win_label.push_str(cue);
                    }

                    let used_percent = if b.used_pct.is_finite() {
                        b.used_pct.clamp(0.0, 100.0)
                    } else {
                        0.0
                    };

                    T3HttpQuotaWindow {
                        id: b.id.clone(),
                        kind: kind.to_string(),
                        label: win_label,
                        used_percent,
                        resets_at: b.resets_at.map(|dt| dt.to_rfc3339()),
                    }
                })
                .collect();

            T3HttpQuotaAccount {
                id: format!("ccstat:{provider}:{account}"),
                label: format!("{display_base}{state_badge}"),
                provider_instance_id,
                windows,
            }
        })
        .collect();

    T3HttpQuotaResponse {
        version: 1,
        accounts,
    }
}

fn map_window_kind(window_minutes: Option<u64>) -> &'static str {
    match window_minutes {
        Some(m) if m <= 360 => "session",
        Some(m) if (5_760..=14_400).contains(&m) => "weekly",
        Some(m) if m >= 40_320 => "monthly",
        _ => "other",
    }
}

/// Loopback HTTP server exposing normalized quota endpoints and optional background webhook evaluation.
pub struct QuotaHttpServer {
    listener: TcpListener,
    engine: Arc<QuotaEngine>,
    config: QuotaConfig,
    bearer_token: Option<String>,
    alert_interval_secs: Option<u64>,
}

impl std::fmt::Debug for QuotaHttpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuotaHttpServer")
            .field("local_addr", &self.listener.local_addr().ok())
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("alert_interval_secs", &self.alert_interval_secs)
            .finish()
    }
}

impl QuotaHttpServer {
    /// Bind an HTTP server on `bind_addr` (e.g. `"127.0.0.1:8787"`).
    pub async fn bind(
        bind_addr: &str,
        engine: QuotaEngine,
        config: QuotaConfig,
        bearer_token: Option<String>,
        alert_interval_secs: Option<u64>,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr).await.map_err(|err| {
            CcstatError::Io(std::io::Error::new(
                err.kind(),
                format!("Failed to bind quota HTTP server on {bind_addr}: {err}"),
            ))
        })?;
        let token = bearer_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());

        Ok(Self {
            listener,
            engine: Arc::new(engine),
            config,
            bearer_token: token,
            alert_interval_secs: alert_interval_secs.filter(|s| *s > 0),
        })
    }

    /// Resolved bound socket address (useful when binding to `127.0.0.1:0`).
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    /// Run accept loop (and optional alert webhook poller) until `shutdown` resolves.
    pub async fn serve_until<F>(self, shutdown: F) -> Result<()>
    where
        F: Future<Output = ()>,
    {
        let engine = self.engine;
        let config = Arc::new(self.config);
        let bearer = self.bearer_token.map(Arc::new);

        let alert_handle = self.alert_interval_secs.map(|interval_secs| {
            let alert_engine = Arc::clone(&engine);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs.max(5)));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    ticker.tick().await;
                    match alert_engine.collect(None, false).await {
                        Ok(snapshot) => {
                            if let Err(err) = alert_engine
                                .dispatch_new_alerts_for_snapshot(&snapshot, true, Utc::now())
                                .await
                            {
                                warn!("Background quota alert dispatch failed: {err}");
                            }
                        }
                        Err(err) => {
                            warn!("Background quota refresh failed: {err}");
                        }
                    }
                }
            })
        });

        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => {
                    break;
                }
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            let req_engine = Arc::clone(&engine);
                            let req_config = Arc::clone(&config);
                            let req_bearer = bearer.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_connection(stream, req_engine, req_config, req_bearer).await {
                                    debug!("HTTP quota connection closed with error: {err}");
                                }
                            });
                        }
                        Err(err) => {
                            warn!("TCP accept error on quota HTTP server: {err}");
                        }
                    }
                }
            }
        }

        if let Some(handle) = alert_handle {
            handle.abort();
        }
        Ok(())
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    engine: Arc<QuotaEngine>,
    config: Arc<QuotaConfig>,
    bearer: Option<Arc<String>>,
) -> Result<()> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];

    let header_end = match tokio::time::timeout(READ_TIMEOUT, async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Ok::<Option<usize>, CcstatError>(None);
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = find_header_end(&buf) {
                return Ok(Some(pos));
            }
            if buf.len() >= MAX_REQUEST_BYTES {
                return Ok(Some(usize::MAX));
            }
        }
    })
    .await
    {
        Ok(res) => res?,
        Err(_) => {
            write_json_response(
                &mut stream,
                408,
                "Request Timeout",
                &json!({"error": "request_timeout"}),
            )
            .await?;
            return Ok(());
        }
    };

    let Some(header_len) = header_end else {
        return Ok(());
    };
    if header_len == usize::MAX {
        write_json_response(
            &mut stream,
            431,
            "Request Header Fields Too Large",
            &json!({"error": "headers_too_large"}),
        )
        .await?;
        return Ok(());
    }

    let raw_head = String::from_utf8_lossy(&buf[..header_len]);
    let mut lines = raw_head.split("\r\n");
    let Some(request_line) = lines.next() else {
        write_json_response(
            &mut stream,
            400,
            "Bad Request",
            &json!({"error": "empty_request"}),
        )
        .await?;
        return Ok(());
    };

    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(_version)) = (parts.next(), parts.next(), parts.next())
    else {
        write_json_response(
            &mut stream,
            400,
            "Bad Request",
            &json!({"error": "malformed_request_line"}),
        )
        .await?;
        return Ok(());
    };

    if method != "GET" {
        write_json_response(
            &mut stream,
            405,
            "Method Not Allowed",
            &json!({"error": "method_not_allowed", "allowed": ["GET"]}),
        )
        .await?;
        return Ok(());
    }

    let mut auth_header: Option<&str> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("authorization")
        {
            auth_header = Some(value.trim());
            break;
        }
    }

    let (path, query_raw) = target.split_once('?').unwrap_or((target, ""));
    if path == "/health" {
        write_json_response(
            &mut stream,
            200,
            "OK",
            &json!({
                "status": "ok",
                "schema_version": crate::types::QUOTA_SCHEMA_VERSION
            }),
        )
        .await?;
        return Ok(());
    }

    if let Some(expected_token) = bearer.as_deref()
        && !is_valid_bearer(auth_header, expected_token)
    {
        write_json_response(
            &mut stream,
            401,
            "Unauthorized",
            &json!({"error": "unauthorized"}),
        )
        .await?;
        return Ok(());
    }

    let params = parse_query_params(query_raw);
    let provider_filter = match params.get("provider").map(String::as_str) {
        None | Some("") | Some("all") => None,
        Some(raw_provider) => match raw_provider.parse::<QuotaProviderKind>() {
            Ok(kind) => Some(kind),
            Err(msg) => {
                write_json_response(&mut stream, 400, "Bad Request", &json!({ "error": msg }))
                    .await?;
                return Ok(());
            }
        },
    };
    let no_cache = matches!(
        params.get("no_cache").map(String::as_str),
        Some("1") | Some("true") | Some("yes")
    );
    let deduplicate = matches!(
        params.get("deduplicate").map(String::as_str),
        Some("1") | Some("true") | Some("yes")
    );

    match path {
        "/v1/quota-accounts" => match engine.collect(provider_filter, no_cache).await {
            Ok(snapshot) => {
                let body =
                    snapshot_to_t3_http_quota(&snapshot, &config.t3code.provider_instance_map);
                write_json_response(&mut stream, 200, "OK", &body).await?;
            }
            Err(err) => {
                write_json_response(
                    &mut stream,
                    500,
                    "Internal Server Error",
                    &json!({"error": format!("quota collection failed: {err}")}),
                )
                .await?;
            }
        },
        "/v1/quota" => match engine.collect(provider_filter, no_cache).await {
            Ok(snapshot) => {
                write_json_response(&mut stream, 200, "OK", &snapshot).await?;
            }
            Err(err) => {
                write_json_response(
                    &mut stream,
                    500,
                    "Internal Server Error",
                    &json!({"error": format!("quota collection failed: {err}")}),
                )
                .await?;
            }
        },
        "/v1/alerts" => {
            let outcome = if deduplicate {
                engine
                    .collect_alerts(provider_filter, no_cache, false)
                    .await
            } else {
                engine.collect(provider_filter, no_cache).await
            };
            match outcome {
                Ok(snapshot) => {
                    write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        &json!({
                            "schema_version": snapshot.schema_version,
                            "generated_at": snapshot.generated_at,
                            "from_cache": snapshot.from_cache,
                            "deduplicated": deduplicate,
                            "alert_count": snapshot.alerts.len(),
                            "alerts": snapshot.alerts,
                            "provider_errors": snapshot.provider_errors,
                        }),
                    )
                    .await?;
                }
                Err(err) => {
                    write_json_response(
                        &mut stream,
                        500,
                        "Internal Server Error",
                        &json!({"error": format!("alert collection failed: {err}")}),
                    )
                    .await?;
                }
            }
        }
        _ => {
            write_json_response(
                &mut stream,
                404,
                "Not Found",
                &json!({"error": "not_found", "path": path}),
            )
            .await?;
        }
    }

    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

fn parse_query_params(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
    }
    map
}

fn is_valid_bearer(header_value: Option<&str>, expected: &str) -> bool {
    let Some(raw) = header_value else {
        return false;
    };
    let Some((scheme, token)) = raw.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    constant_time_eq(token.trim().as_bytes(), expected.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn write_json_response<T: Serialize>(
    stream: &mut TcpStream,
    status_code: u16,
    reason_phrase: &str,
    body: &T,
) -> Result<()> {
    let json_bytes = serde_json::to_vec(body)?;
    let headers = format!(
        "HTTP/1.1 {status_code} {reason_phrase}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        json_bytes.len()
    );
    stream.write_all(headers.as_bytes()).await?;
    stream.write_all(&json_bytes).await?;
    stream.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{QuotaProvider, RawQuotaBucket};
    use crate::types::{PacingMetrics, ProviderQuotaError, QUOTA_SCHEMA_VERSION, SuggestedAction};
    use chrono::Duration;
    use tempfile::TempDir;
    use tokio::sync::oneshot;

    struct MockHttpQuotaProvider;

    #[async_trait::async_trait]
    impl QuotaProvider for MockHttpQuotaProvider {
        fn kind(&self) -> QuotaProviderKind {
            QuotaProviderKind::Codex
        }

        async fn fetch(&self) -> std::result::Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
            let now = Utc::now();
            Ok(vec![
                RawQuotaBucket {
                    id: "codex:default:5h".to_string(),
                    provider: "codex".to_string(),
                    account: "default".to_string(),
                    group: None,
                    window_label: "5h".to_string(),
                    window_minutes: Some(300),
                    used_pct: 12.0,
                    resets_at: Some(now + Duration::minutes(40)),
                    credits_balance: None,
                    plan_type: Some("pro".to_string()),
                    source: "mock".to_string(),
                    observed_at: now,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                },
                RawQuotaBucket {
                    id: "codex:default:7d".to_string(),
                    provider: "codex".to_string(),
                    account: "default".to_string(),
                    group: None,
                    window_label: "7d".to_string(),
                    window_minutes: Some(10_080),
                    used_pct: 55.0,
                    resets_at: Some(now + Duration::days(3)),
                    credits_balance: None,
                    plan_type: Some("pro".to_string()),
                    source: "mock".to_string(),
                    observed_at: now,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                },
            ])
        }
    }

    async fn raw_http_request(addr: SocketAddr, req: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        let status = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        (status, body.to_string())
    }

    #[test]
    fn test_snapshot_to_t3_http_quota_mapping_and_clamping() {
        let now = Utc::now();
        let snapshot = QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at: now,
            stale_after_secs: 60,
            from_cache: false,
            buckets: vec![
                QuotaBucket {
                    id: "codex:default:5h".to_string(),
                    provider: "codex".to_string(),
                    account: "default".to_string(),
                    group: None,
                    window_label: "5h".to_string(),
                    window_minutes: Some(300),
                    used_pct: 120.0, // out-of-range test clamp
                    remaining_pct: 0.0,
                    resets_at: Some(now + Duration::minutes(40)),
                    resets_in_secs: Some(2400),
                    credits_balance: None,
                    plan_type: Some("pro".to_string()),
                    source: "mock".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(85.0),
                        time_remaining_pct: Some(15.0),
                        surplus_pct: Some(70.0),
                        burn_multiplier_needed: Some(3.0),
                        state: PacingState::PushHard,
                        recommendation: "push hard".to_string(),
                        suggested_action: SuggestedAction::PushFlagshipFast,
                    },
                },
                QuotaBucket {
                    id: "zai:team:monthly".to_string(),
                    provider: "zai".to_string(),
                    account: "team".to_string(),
                    group: Some("Coding Plan".to_string()),
                    window_label: "1M".to_string(),
                    window_minutes: Some(43_200),
                    used_pct: 40.0,
                    remaining_pct: 60.0,
                    resets_at: None,
                    resets_in_secs: None,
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
                    pacing: PacingMetrics {
                        time_elapsed_pct: None,
                        time_remaining_pct: None,
                        surplus_pct: None,
                        burn_multiplier_needed: None,
                        state: PacingState::OnPace,
                        recommendation: "ok".to_string(),
                        suggested_action: SuggestedAction::Maintain,
                    },
                },
            ],
            alerts: vec![],
            provider_errors: vec![],
        };

        let mut map = BTreeMap::new();
        map.insert("codex".to_string(), "codex".to_string());
        map.insert("zai".to_string(), String::new()); // empty string -> omitted

        let converted = snapshot_to_t3_http_quota(&snapshot, &map);
        assert_eq!(converted.version, 1);
        assert_eq!(converted.accounts.len(), 2);

        let codex = &converted.accounts[0];
        assert_eq!(codex.id, "ccstat:codex:default");
        assert_eq!(codex.label, "codex [PUSH! · tokenmaxx]");
        assert_eq!(codex.provider_instance_id.as_deref(), Some("codex"));
        assert_eq!(codex.windows[0].kind, "session");
        assert!((codex.windows[0].used_percent - 100.0).abs() < f64::EPSILON);
        assert_eq!(codex.windows[0].label, "5h · PUSH! flagship/fast");
        assert!(codex.windows[0].resets_at.is_some());

        let zai = &converted.accounts[1];
        assert_eq!(zai.label, "zai:team");
        assert!(zai.provider_instance_id.is_none());
        assert_eq!(zai.windows[0].kind, "monthly");
        assert_eq!(zai.windows[0].label, "1M (Coding Plan)");

        // A heuristic estimate in a pushable state must not earn tokenmaxx badges.
        let mut est = snapshot.buckets[0].clone();
        est.id = "claude:local:5h".to_string();
        est.provider = "claude".to_string();
        est.group = Some("local-est".to_string());
        est.source = "claude_local_5h_block_estimate".to_string();
        let est_snapshot = QuotaSnapshot {
            buckets: vec![est],
            ..snapshot.clone()
        };
        let est_converted = snapshot_to_t3_http_quota(&est_snapshot, &BTreeMap::new());
        assert_eq!(est_converted.accounts[0].label, "claude");
        assert_eq!(est_converted.accounts[0].windows[0].label, "5h (local-est)");
    }

    #[tokio::test]
    async fn test_quota_http_server_auth_routes_and_schema() {
        let dir = TempDir::new().unwrap();
        let mut cfg = QuotaConfig::default();
        cfg.cache_path = Some(dir.path().join("cache.json"));
        cfg.alerts.state_path = Some(dir.path().join("alerts-state.json"));

        let engine =
            QuotaEngine::with_providers(cfg.clone(), vec![Box::new(MockHttpQuotaProvider)]);
        let server = QuotaHttpServer::bind(
            "127.0.0.1:0",
            engine,
            cfg,
            Some("secret-token-123".to_string()),
            None,
        )
        .await
        .unwrap();
        let addr = server.local_addr().unwrap();

        let (tx, rx) = oneshot::channel();
        let srv_task = tokio::spawn(async move {
            server
                .serve_until(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });

        // 1. /health succeeds without Bearer token
        let (code, body) = raw_http_request(
            addr,
            "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 200);
        assert!(body.contains("\"ok\""));

        // 2. /v1/quota-accounts requires Bearer token
        let (code, _) = raw_http_request(
            addr,
            "GET /v1/quota-accounts HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 401);

        let (code, _) = raw_http_request(
            addr,
            "GET /v1/quota-accounts HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer wrong\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 401);

        // 3. Valid Bearer returns exact T3 Code schema
        let (code, body) = raw_http_request(
            addr,
            "GET /v1/quota-accounts?no_cache=1 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer secret-token-123\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 200);
        let parsed: T3HttpQuotaResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.version, 1);
        assert_eq!(parsed.accounts.len(), 1);
        assert_eq!(parsed.accounts[0].windows.len(), 2);
        assert_eq!(parsed.accounts[0].windows[0].kind, "session");
        assert_eq!(parsed.accounts[0].windows[1].kind, "weekly");

        // 4. /v1/alerts?deduplicate=1 works and deduplicates subsequent calls
        let (code, body) = raw_http_request(
            addr,
            "GET /v1/alerts?deduplicate=1 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer secret-token-123\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 200);
        let alerts_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(alerts_json["alert_count"], 1);

        let (code, body) = raw_http_request(
            addr,
            "GET /v1/alerts?deduplicate=1 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer secret-token-123\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 200);
        let alerts_json_2: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(alerts_json_2["alert_count"], 0);

        // 5. Invalid provider -> 400; unknown route -> 404; POST -> 405
        let (code, _) = raw_http_request(
            addr,
            "GET /v1/quota-accounts?provider=unknown HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer secret-token-123\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 400);

        let (code, _) = raw_http_request(
            addr,
            "GET /v1/unknown HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer secret-token-123\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 404);

        let (code, _) = raw_http_request(
            addr,
            "POST /v1/quota-accounts HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer secret-token-123\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(code, 405);

        let _ = tx.send(());
        srv_task.await.unwrap();
    }
}
