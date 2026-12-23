//! MCP stdio JSON-RPC 2.0 server exposing `ccstat_quota`, `ccstat_alerts`, and `ccstat_usage_summary`.

use crate::ui::{MCP_APP_MIME_TYPE, QUOTA_APP_URI, render_quota_mcp_app_html};
use crate::usage::{DefaultUsageSummaryProvider, UsageSummaryProvider};
use ccstat_core::error::Result;
use ccstat_quota::{QuotaConfig, QuotaEngine, QuotaProviderKind};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const PROTOCOL_DEFAULT: &str = "2024-11-05";
const SUPPORTED_PROTOCOLS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

/// MCP stdio JSON-RPC server backed by `ccstat-quota` and `ccstat` usage providers.
pub struct McpServer {
    engine: QuotaEngine,
    usage: Arc<dyn UsageSummaryProvider>,
}

impl McpServer {
    /// Construct a server with default configured quota providers and local usage summarization.
    pub fn from_config(config: QuotaConfig) -> Self {
        Self {
            engine: QuotaEngine::with_default_providers(config),
            usage: Arc::new(DefaultUsageSummaryProvider),
        }
    }

    /// Construct a server with explicit components (ideal for isolated tests).
    pub fn with_components(engine: QuotaEngine, usage: Arc<dyn UsageSummaryProvider>) -> Self {
        Self { engine, usage }
    }

    /// Serve MCP JSON-RPC 2.0 newline-delimited messages on process stdin/stdout.
    pub async fn serve_stdio(&self) -> Result<()> {
        let reader = BufReader::new(tokio::io::stdin());
        let writer = tokio::io::stdout();
        self.serve(reader, writer).await
    }

    /// Serve MCP JSON-RPC 2.0 newline-delimited messages over arbitrary async streams.
    pub async fn serve<R, W>(&self, mut reader: R, mut writer: W) -> Result<()>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut line = String::new();
        loop {
            line.clear();
            let bytes = reader.read_line(&mut line).await?;
            if bytes == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            if let Some(reply) = self.handle_line(trimmed).await {
                let mut encoded = serde_json::to_string(&reply)?;
                encoded.push('\n');
                writer.write_all(encoded.as_bytes()).await?;
                writer.flush().await?;
            }
        }
        Ok(())
    }

    async fn handle_line(&self, raw_json: &str) -> Option<Value> {
        let val: Value = match serde_json::from_str(raw_json) {
            Ok(v) => v,
            Err(err) => {
                return Some(json_rpc_error(
                    Value::Null,
                    -32700,
                    format!("Parse error: {err}"),
                ));
            }
        };

        let Some(obj) = val.as_object() else {
            return Some(json_rpc_error(
                Value::Null,
                -32600,
                "Invalid Request: expected JSON object",
            ));
        };

        let id = obj.get("id").cloned();
        let is_notification = id.is_none();

        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return id.map(|req_id| {
                json_rpc_error(req_id, -32600, "Invalid Request: jsonrpc must be \"2.0\"")
            });
        }

        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return id.map(|req_id| {
                json_rpc_error(req_id, -32600, "Invalid Request: missing string method")
            });
        };

        let params = obj.get("params").cloned().unwrap_or(Value::Null);

        if is_notification {
            // MCP notifications (e.g. notifications/initialized) must never emit responses.
            return None;
        }

        let req_id = id.expect("checked Some above");
        Some(match self.dispatch(method, params).await {
            Ok(result) => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": result,
            }),
            Err(rpc_err) => json_rpc_error(req_id, rpc_err.code, rpc_err.message),
        })
    }

    async fn dispatch(&self, method: &str, params: Value) -> std::result::Result<Value, RpcError> {
        match method {
            "initialize" => Ok(handle_initialize(params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(handle_tools_list()),
            "tools/call" => self.handle_tools_call(params).await,
            "resources/list" => Ok(handle_resources_list()),
            "resources/read" => self.handle_resources_read(params).await,
            other => Err(RpcError::method_not_found(format!(
                "Method not found: {other}"
            ))),
        }
    }

    async fn handle_resources_read(&self, params: Value) -> std::result::Result<Value, RpcError> {
        let Some(uri) = params.get("uri").and_then(Value::as_str).map(str::trim) else {
            return Err(RpcError::invalid_params(
                "resources/read requires string `uri`",
            ));
        };
        if uri != QUOTA_APP_URI {
            return Err(RpcError::invalid_params(format!(
                "Unknown MCP App resource URI: {uri}"
            )));
        }

        let snapshot = self
            .engine
            .collect(None, false)
            .await
            .map_err(|err| RpcError::internal(format!("Quota collection failed: {err}")))?;
        let html = render_quota_mcp_app_html(&snapshot);

        Ok(json!({
            "contents": [
                {
                    "uri": QUOTA_APP_URI,
                    "mimeType": MCP_APP_MIME_TYPE,
                    "text": html,
                    "_meta": mcp_ui_resource_meta()
                }
            ]
        }))
    }

    async fn handle_tools_call(&self, params: Value) -> std::result::Result<Value, RpcError> {
        let Some(obj) = params.as_object() else {
            return Err(RpcError::invalid_params(
                "tools/call params must be an object",
            ));
        };

        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_params("tools/call requires non-empty `name`"))?;

        let args = match obj.get("arguments") {
            None | Some(Value::Null) => Value::Object(Default::default()),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "tools/call `arguments` must be an object",
                ));
            }
        };

        match name {
            "ccstat_quota" => self.call_quota(args).await,
            "ccstat_alerts" => self.call_alerts(args).await,
            "ccstat_usage_summary" => self.call_usage_summary(args).await,
            other => Err(RpcError::invalid_params(format!("Unknown tool: {other}"))),
        }
    }

    async fn call_quota(&self, args: Value) -> std::result::Result<Value, RpcError> {
        let parsed: QuotaToolArgs = serde_json::from_value(args)
            .map_err(|err| RpcError::invalid_params(format!("Invalid ccstat_quota args: {err}")))?;

        let filter = parse_quota_provider_filter(parsed.provider.as_deref())?;
        let no_cache = parsed.no_cache.unwrap_or(false);

        let snapshot = self
            .engine
            .collect(filter, no_cache)
            .await
            .map_err(|err| RpcError::internal(format!("Quota collection failed: {err}")))?;

        let mut weekly: Vec<_> = snapshot
            .buckets
            .iter()
            .filter(|bucket| bucket.is_weekly())
            .collect();
        weekly.sort_by_key(|bucket| bucket.remaining_pct != 0.0);
        let weekly_limits: Vec<_> = weekly
            .into_iter()
            .map(|bucket| {
                json!({
                    "provider": bucket.provider,
                    "account": bucket.account,
                    "group": bucket.group,
                    "used_pct": bucket.used_pct,
                    "remaining_pct": bucket.remaining_pct,
                    "resets_at": bucket.resets_at,
                    "state": bucket.pacing.state,
                })
            })
            .collect();
        let mut structured = serde_json::to_value(&snapshot)
            .map_err(|err| RpcError::internal(format!("Serialization error: {err}")))?;
        structured["weekly_limits"] = json!(weekly_limits);
        Ok(call_tool_ok(structured))
    }

    async fn call_alerts(&self, args: Value) -> std::result::Result<Value, RpcError> {
        let parsed: AlertsToolArgs = serde_json::from_value(args).map_err(|err| {
            RpcError::invalid_params(format!("Invalid ccstat_alerts args: {err}"))
        })?;

        let filter = parse_quota_provider_filter(parsed.provider.as_deref())?;
        let no_cache = parsed.no_cache.unwrap_or(false);
        let deduplicate = parsed.deduplicate.unwrap_or(false);

        let snapshot = if deduplicate {
            self.engine.collect_alerts(filter, no_cache, false).await
        } else {
            self.engine.collect(filter, no_cache).await
        }
        .map_err(|err| RpcError::internal(format!("Alert collection failed: {err}")))?;

        let payload = json!({
            "schema_version": snapshot.schema_version,
            "generated_at": snapshot.generated_at,
            "from_cache": snapshot.from_cache,
            "deduplicated": deduplicate,
            "alert_count": snapshot.alerts.len(),
            "alerts": snapshot.alerts,
            "provider_errors": snapshot.provider_errors,
        });
        Ok(call_tool_ok(payload))
    }

    async fn call_usage_summary(&self, args: Value) -> std::result::Result<Value, RpcError> {
        let parsed: UsageSummaryToolArgs = serde_json::from_value(args).map_err(|err| {
            RpcError::invalid_params(format!("Invalid ccstat_usage_summary args: {err}"))
        })?;

        let days = parsed.days.unwrap_or(7);
        if !(1..=365).contains(&days) {
            return Err(RpcError::invalid_params("`days` must be between 1 and 365"));
        }
        let days_u32 = days as u32;

        let provider = parsed
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("all")
            .to_ascii_lowercase();
        if !matches!(provider.as_str(), "all" | "claude" | "codex") {
            return Err(RpcError::invalid_params(format!(
                "Invalid `provider` `{provider}` for ccstat_usage_summary (expected all, claude, or codex)"
            )));
        }

        let summary = self
            .usage
            .summarize(days_u32, &provider, Utc::now())
            .await
            .map_err(|err| RpcError::internal(format!("Usage summary failed: {err}")))?;

        let structured = serde_json::to_value(&summary)
            .map_err(|err| RpcError::internal(format!("Serialization error: {err}")))?;
        Ok(call_tool_ok(structured))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuotaToolArgs {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    no_cache: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertsToolArgs {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    no_cache: Option<bool>,
    #[serde(default)]
    deduplicate: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageSummaryToolArgs {
    #[serde(default)]
    days: Option<u64>,
    #[serde(default)]
    provider: Option<String>,
}

fn parse_quota_provider_filter(
    raw: Option<&str>,
) -> std::result::Result<Option<QuotaProviderKind>, RpcError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    s.parse::<QuotaProviderKind>()
        .map(Some)
        .map_err(|_| {
            RpcError::invalid_params(format!(
                "Unknown quota provider `{s}` (expected all, codex, antigravity, zai, cliproxy, claude, or omp)"
            ))
        })
}

fn handle_initialize(params: Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_DEFAULT);
    let negotiated = if SUPPORTED_PROTOCOLS.contains(&requested) {
        requested
    } else {
        PROTOCOL_DEFAULT
    };

    json!({
        "protocolVersion": negotiated,
        "capabilities": {
            "tools": {
                "listChanged": false
            },
            "resources": {
                "subscribe": false,
                "listChanged": false
            }
        },
        "serverInfo": {
            "name": "ccstat-mcp",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": "Inspect multi-provider remaining quotas, tokenmaxx pacing states/alerts, and recent token/cost spend via ccstat_quota, ccstat_alerts, and ccstat_usage_summary."
    })
}

fn mcp_ui_tool_meta() -> Value {
    json!({
        "ui": {
            "resourceUri": QUOTA_APP_URI,
            "prefersBorder": true,
            "csp": {
                "connectDomains": [],
                "resourceDomains": []
            }
        },
        "ui/resourceUri": QUOTA_APP_URI
    })
}

fn mcp_ui_resource_meta() -> Value {
    json!({
        "ui": {
            "prefersBorder": true,
            "csp": {
                "connectDomains": [],
                "resourceDomains": []
            }
        }
    })
}

fn handle_resources_list() -> Value {
    json!({
        "resources": [
            {
                "uri": QUOTA_APP_URI,
                "name": "Tokenmaxx Quota Dashboard",
                "description": "Interactive themed HTML quota dashboard with remaining headroom bars, live reset timers, copyable kickoff prompt, and t3code://new deep link.",
                "mimeType": MCP_APP_MIME_TYPE
            }
        ]
    })
}

fn handle_tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "ccstat_quota",
                "description": "Report subscription quota across Codex, Antigravity, Z.ai, CLIProxyAPI, Claude, and oh-my-pi (omp, opt-in). Read weekly_limits for each account and model pool's weekly usage, remaining quota, and reset time. See buckets for session windows, other limits, credits, and pacing.",
                "_meta": mcp_ui_tool_meta(),
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "provider": {
                            "type": "string",
                            "enum": ["all", "codex", "antigravity", "zai", "cliproxy", "claude", "omp"],
                            "description": "Optional provider filter (defaults to 'all')."
                        },
                        "no_cache": {
                            "type": "boolean",
                            "description": "Bypass the snapshot cache and force live provider checks."
                        }
                    }
                }
            },
            {
                "name": "ccstat_alerts",
                "description": "List actionable tokenmaxx pacing alerts (PushHard flagship/fast push, UpgradeTier, Throttle, Exhausted) across configured providers.",
                "_meta": mcp_ui_tool_meta(),
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "provider": {
                            "type": "string",
                            "enum": ["all", "codex", "antigravity", "zai", "cliproxy", "claude", "omp"],
                            "description": "Optional provider filter (defaults to 'all')."
                        },
                        "no_cache": {
                            "type": "boolean",
                            "description": "Bypass snapshot cache before evaluating alerts."
                        },
                        "deduplicate": {
                            "type": "boolean",
                            "description": "When true, filter through cooldown/escalation state file and return newly triggered alerts only."
                        }
                    }
                }
            },
            {
                "name": "ccstat_usage_summary",
                "description": "Summarize recent daily token spend, top models, and active 5-hour billing block totals for project kickoff context.",
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "days": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 365,
                            "description": "Number of UTC days to include (1..=365, default 7)."
                        },
                        "provider": {
                            "type": "string",
                            "enum": ["all", "claude", "codex"],
                            "description": "Usage log provider to summarize (defaults to 'all')."
                        }
                    }
                }
            }
        ]
    })
}

fn call_tool_ok(structured: Value) -> Value {
    let text = serde_json::to_string_pretty(&structured).unwrap_or_else(|_| structured.to_string());
    json!({
        "content": [
            {
                "type": "text",
                "text": text
            }
        ],
        "structuredContent": structured,
        "isError": false
    })
}

fn json_rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn method_not_found(message: impl Into<String>) -> Self {
        Self {
            code: -32601,
            message: message.into(),
        }
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            code: -32603,
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{
        ActiveBlockSummary, DailyUsageSummaryRow, ModelUsageSummaryRow, UsageSummaryPayload,
    };
    use async_trait::async_trait;
    use ccstat_quota::{ProviderQuotaError, QuotaProvider, RawQuotaBucket};
    use chrono::{DateTime, Duration};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct MockQuotaProvider;

    #[async_trait]
    impl QuotaProvider for MockQuotaProvider {
        fn kind(&self) -> QuotaProviderKind {
            QuotaProviderKind::Zai
        }

        async fn fetch(&self) -> std::result::Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
            let now = Utc::now();
            Ok(vec![RawQuotaBucket {
                id: "zai:tokens:5h".to_string(),
                provider: "zai".to_string(),
                account: "default".to_string(),
                group: None,
                window_label: "5h".to_string(),
                window_minutes: Some(300),
                used_pct: 5.0,
                resets_at: Some(now + Duration::minutes(45)),
                credits_balance: None,
                plan_type: Some("pro".to_string()),
                source: "mock_zai".to_string(),
                observed_at: now,
                upstream_provider: None,
                account_key: None,
                reset_credits: None,
            }])
        }
    }

    struct MockUsageProvider;

    struct MockClaudeLimits;

    #[async_trait]
    impl QuotaProvider for MockClaudeLimits {
        fn kind(&self) -> QuotaProviderKind {
            QuotaProviderKind::Claude
        }

        async fn fetch(&self) -> std::result::Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
            let now = Utc::now();
            Ok([
                ("team", "5h", None, 300, 14.0, Duration::minutes(30)),
                ("team", "7d", None, 10_080, 100.0, Duration::days(3)),
                (
                    "team",
                    "7d-fable",
                    Some("fable"),
                    10_080,
                    4.0,
                    Duration::days(3),
                ),
                ("other", "5h", None, 300, 14.0, Duration::minutes(30)),
            ]
            .into_iter()
            .map(
                |(account, key, group, minutes, used_pct, until_reset)| RawQuotaBucket {
                    id: format!("claude:{account}:{key}"),
                    provider: "claude".to_string(),
                    account: account.to_string(),
                    group: group.map(str::to_string),
                    window_label: if minutes == 300 { "5h" } else { "7d" }.to_string(),
                    window_minutes: Some(minutes),
                    used_pct,
                    resets_at: Some(now + until_reset),
                    credits_balance: None,
                    plan_type: None,
                    source: "test_claude".to_string(),
                    observed_at: now,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                },
            )
            .collect())
        }
    }

    #[tokio::test]
    async fn test_quota_reports_weekly_limits_and_blocks_conflicting_session_alerts() {
        let dir = TempDir::new().unwrap();
        let cfg = QuotaConfig {
            cache_path: Some(dir.path().join("quota.json")),
            ..Default::default()
        };
        let engine = QuotaEngine::with_providers(cfg, vec![Box::new(MockClaudeLimits)]);
        let server = McpServer::with_components(engine, Arc::new(MockUsageProvider));
        let replies = roundtrip_messages(
            &server,
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ccstat_quota","arguments":{"no_cache":true}}}"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ccstat_quota"}}"#,
            ],
        )
        .await;
        assert_eq!(
            replies[1]["result"]["structuredContent"]["from_cache"],
            true
        );

        for reply in replies {
            let quota = &reply["result"]["structuredContent"];
            let weekly = quota["weekly_limits"].as_array().unwrap();
            assert_eq!(weekly.len(), 2);
            assert_eq!(weekly[0]["account"], "team");
            assert_eq!(weekly[0]["remaining_pct"].as_f64(), Some(0.0));
            assert_eq!(weekly[0]["state"], "exhausted");
            assert!(weekly[0]["resets_at"].is_string());
            assert_eq!(weekly[1]["group"], "fable");
            assert_eq!(weekly[1]["remaining_pct"].as_f64(), Some(96.0));

            let buckets = quota["buckets"].as_array().unwrap();
            let team_session = buckets
                .iter()
                .find(|b| b["id"] == "claude:team:5h")
                .unwrap();
            assert_eq!(team_session["remaining_pct"].as_f64(), Some(86.0));
            assert_eq!(team_session["pacing"]["state"], "blocked");
            let alerts = quota["alerts"].as_array().unwrap();
            assert!(alerts.iter().any(|a| a["bucket_id"] == "claude:team:7d"));
            assert!(alerts.iter().any(|a| a["bucket_id"] == "claude:other:5h"));
            assert!(!alerts.iter().any(|a| a["bucket_id"] == "claude:team:5h"));
        }
    }

    #[async_trait]
    impl UsageSummaryProvider for MockUsageProvider {
        async fn summarize(
            &self,
            days: u32,
            provider: &str,
            now: DateTime<Utc>,
        ) -> Result<UsageSummaryPayload> {
            Ok(UsageSummaryPayload {
                schema_version: 1,
                generated_at: now,
                days,
                provider: provider.to_string(),
                total_tokens: 12_345,
                total_cost_usd: 1.23,
                daily: vec![DailyUsageSummaryRow {
                    date: "2026-12-11".to_string(),
                    tokens: 12_345,
                    cost_usd: 1.23,
                    models: vec!["claude-opus-4-1".to_string()],
                }],
                top_models: vec![ModelUsageSummaryRow {
                    model: "claude-opus-4-1".to_string(),
                    tokens: 12_345,
                    cost_usd: 1.23,
                }],
                active_block: Some(ActiveBlockSummary {
                    start_time: now - Duration::hours(1),
                    end_time: now + Duration::hours(4),
                    tokens: 12_345,
                    cost_usd: 1.23,
                    minutes_remaining: 240,
                }),
            })
        }
    }

    fn build_test_server(tmp: &TempDir) -> McpServer {
        let mut cfg = QuotaConfig::default();
        cfg.cache_path = Some(tmp.path().join("snapshot.json"));
        cfg.alerts.state_path = Some(tmp.path().join("alerts-state.json"));
        cfg.alerts.cooldown_secs = 1800;

        let engine = QuotaEngine::with_providers(cfg, vec![Box::new(MockQuotaProvider)]);
        McpServer::with_components(engine, Arc::new(MockUsageProvider))
    }

    async fn roundtrip_messages(server: &McpServer, messages: &[&str]) -> Vec<Value> {
        let (mut client_w, server_r) = tokio::io::duplex(16 * 1024);
        let (mut server_w, mut client_r) = tokio::io::duplex(16 * 1024);

        let input_payload = format!("{}\n", messages.join("\n"));
        let write_fut = async move {
            client_w.write_all(input_payload.as_bytes()).await.unwrap();
            client_w.shutdown().await.unwrap();
        };
        let serve_fut = async move {
            server
                .serve(BufReader::new(server_r), &mut server_w)
                .await
                .unwrap();
            server_w.shutdown().await.unwrap();
        };
        let read_fut = async move {
            let mut out = String::new();
            client_r.read_to_string(&mut out).await.unwrap();
            out
        };

        let (_, _, raw_out) = tokio::join!(write_fut, serve_fut, read_fut);
        raw_out
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn test_mcp_handshake_tools_list_and_calls() {
        let dir = TempDir::new().unwrap();
        let server = build_test_server(&dir);

        let msgs = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t3-test","version":"1.0"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ccstat_quota","arguments":{"provider":"zai","no_cache":true}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ccstat_alerts","arguments":{"deduplicate":true}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"ccstat_alerts","arguments":{"deduplicate":true}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"ccstat_usage_summary","arguments":{"days":3,"provider":"claude"}}}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"resources/list"}"#,
            r#"{"jsonrpc":"2.0","id":9,"method":"resources/read","params":{"uri":"ui://ccstat/quota"}}"#,
        ];

        // Notifications/initialized emits no response, so 10 input lines -> 9 response lines
        let replies = roundtrip_messages(&server, &msgs).await;
        assert_eq!(replies.len(), 9);

        // id=1 initialize
        assert_eq!(replies[0]["id"], 1);
        assert_eq!(replies[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], "ccstat-mcp");
        assert!(replies[0]["result"]["capabilities"]["resources"].is_object());

        // id=2 ping
        assert_eq!(replies[1]["id"], 2);
        assert_eq!(replies[1]["result"], json!({}));

        // id=3 tools/list
        assert_eq!(replies[2]["id"], 3);
        let tools = replies[2]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        assert_eq!(tools[0]["name"], "ccstat_quota");
        assert_eq!(tools[0]["_meta"]["ui"]["resourceUri"], "ui://ccstat/quota");
        assert_eq!(tools[1]["name"], "ccstat_alerts");
        assert_eq!(tools[1]["_meta"]["ui/resourceUri"], "ui://ccstat/quota");
        assert_eq!(tools[2]["name"], "ccstat_usage_summary");

        // id=4 ccstat_quota
        assert_eq!(replies[3]["id"], 4);
        assert_eq!(replies[3]["result"]["isError"], false);
        assert_eq!(
            replies[3]["result"]["structuredContent"]["buckets"][0]["provider"],
            "zai"
        );
        assert_eq!(
            replies[3]["result"]["structuredContent"]["buckets"][0]["pacing"]["state"],
            "push_hard"
        );

        // id=5 first deduplicated ccstat_alerts -> 1 alert
        assert_eq!(replies[4]["id"], 5);
        assert_eq!(replies[4]["result"]["structuredContent"]["alert_count"], 1);

        // id=6 second deduplicated ccstat_alerts within cooldown -> 0 alerts
        assert_eq!(replies[5]["id"], 6);
        assert_eq!(replies[5]["result"]["structuredContent"]["alert_count"], 0);

        // id=7 ccstat_usage_summary
        assert_eq!(replies[6]["id"], 7);
        assert_eq!(replies[6]["result"]["structuredContent"]["days"], 3);
        assert_eq!(
            replies[6]["result"]["structuredContent"]["total_tokens"],
            12_345
        );

        // id=8 resources/list
        assert_eq!(replies[7]["id"], 8);
        assert_eq!(
            replies[7]["result"]["resources"][0]["uri"],
            "ui://ccstat/quota"
        );
        assert_eq!(
            replies[7]["result"]["resources"][0]["mimeType"],
            "text/html;profile=mcp-app"
        );

        // id=9 resources/read
        assert_eq!(replies[8]["id"], 9);
        assert_eq!(
            replies[8]["result"]["contents"][0]["uri"],
            "ui://ccstat/quota"
        );
        assert_eq!(
            replies[8]["result"]["contents"][0]["mimeType"],
            "text/html;profile=mcp-app"
        );
        let html = replies[8]["result"]["contents"][0]["text"]
            .as_str()
            .unwrap();
        assert!(html.contains("ccstat · Tokenmaxx Quota"));
        assert!(html.contains("t3code://new"));
    }

    #[tokio::test]
    async fn test_mcp_error_codes_for_invalid_json_methods_and_args() {
        let dir = TempDir::new().unwrap();
        let server = build_test_server(&dir);

        let msgs = [
            "{not valid json",
            r#"{"jsonrpc":"2.0","id":10,"method":"unknown/method"}"#,
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"nonexistent_tool"}}"#,
            r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"ccstat_quota","arguments":{"provider":"invalid_prov"}}}"#,
            r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"ccstat_usage_summary","arguments":{"days":0}}}"#,
            r#"{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"ccstat_usage_summary","arguments":{"days":999}}}"#,
            r#"{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"ccstat_quota","arguments":{"no_cache":"yes"}}}"#,
            r#"{"jsonrpc":"2.0","id":16,"method":"resources/read","params":{"uri":"ui://unknown/app"}}"#,
        ];

        let replies = roundtrip_messages(&server, &msgs).await;
        assert_eq!(replies.len(), 8);
        assert_eq!(replies[0]["error"]["code"], -32700);
        assert_eq!(replies[1]["error"]["code"], -32601);
        assert_eq!(replies[2]["error"]["code"], -32602);
        assert_eq!(replies[3]["error"]["code"], -32602);
        assert_eq!(replies[4]["error"]["code"], -32602);
        assert_eq!(replies[5]["error"]["code"], -32602);
        assert_eq!(replies[6]["error"]["code"], -32602);
        assert_eq!(replies[7]["error"]["code"], -32602);
    }
}
