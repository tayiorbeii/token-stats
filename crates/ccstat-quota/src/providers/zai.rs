//! Z.ai (Zhipu GLM) Coding Plan quota provider backed by the usage monitor HTTP API.

use crate::config::ZaiQuotaConfig;
use crate::provider::{QuotaProvider, RawQuotaBucket};
use crate::types::{ProviderQuotaError, QuotaProviderKind, format_window_label};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const ZAI_SOURCE: &str = "zai_coding_plan_api";
const ZAI_QUOTA_PATH: &str = "/api/monitor/usage/quota/limit";
const MAX_ERR_LEN: usize = 200;

type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Collects Z.ai Coding Plan quotas (`CREDIT_LIMIT`, `TOKENS_LIMIT`, `TIME_LIMIT`).
#[derive(Clone)]
pub struct ZaiQuotaProvider {
    config: ZaiQuotaConfig,
    client: reqwest::Client,
    env_lookup: EnvLookup,
}

impl std::fmt::Debug for ZaiQuotaProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZaiQuotaProvider")
            .field("config", &self.config)
            .finish()
    }
}

impl ZaiQuotaProvider {
    /// Create a Z.ai quota provider reading env variables from the process environment.
    pub fn new(config: ZaiQuotaConfig) -> Self {
        Self::with_env_lookup(config, |key| std::env::var(key).ok())
    }

    /// Create a Z.ai quota provider with a custom env-var lookup function (ideal for tests).
    pub fn with_env_lookup<F>(config: ZaiQuotaConfig, lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    {
        Self {
            config,
            client: reqwest::Client::new(),
            env_lookup: Arc::new(lookup),
        }
    }

    fn lookup_non_empty_env(&self, name: &str) -> Option<String> {
        (self.env_lookup)(name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    fn resolve_api_key(&self) -> Result<Option<String>, ProviderQuotaError> {
        let inline_key = self
            .config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if let Some(env_name) = self
            .config
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(key) = self.lookup_non_empty_env(env_name).or(inline_key) {
                return Ok(Some(key));
            }
            return Err(ProviderQuotaError {
                provider: QuotaProviderKind::Zai.as_str().to_string(),
                message: format!("Z.ai API key env var `{env_name}` is not set"),
                retryable: false,
            });
        }

        if let Some(key) = inline_key {
            return Ok(Some(key));
        }
        if let Some(key) = self.lookup_non_empty_env("ZAI_API_KEY") {
            return Ok(Some(key));
        }
        if let Some(key) = self.lookup_non_empty_env("ZAI_GLM47_KEY") {
            return Ok(Some(key));
        }

        // Unconfigured provider skips cleanly without failing other providers.
        Ok(None)
    }
}

#[async_trait]
impl QuotaProvider for ZaiQuotaProvider {
    fn kind(&self) -> QuotaProviderKind {
        QuotaProviderKind::Zai
    }

    async fn fetch(&self) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
        let Some(api_key) = self.resolve_api_key()? else {
            return Ok(Vec::new());
        };

        let provider_name = QuotaProviderKind::Zai.as_str().to_string();
        let url = build_quota_url(&self.config.base_url);
        let timeout = Duration::from_secs(self.config.timeout_secs.max(1));

        let mut req = self
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en")
            .bearer_auth(&api_key)
            .timeout(timeout);

        if let Some(org) = self
            .config
            .organization
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            req = req.header("Bigmodel-Organization", org);
        }
        if let Some(proj) = self
            .config
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            req = req.header("Bigmodel-Project", proj);
        }

        let response = req.send().await.map_err(|err| ProviderQuotaError {
            provider: provider_name.clone(),
            message: format!(
                "Z.ai quota request failed: {}",
                redact_secrets(&err.to_string(), &[&api_key])
            ),
            retryable: true,
        })?;

        let status = response.status();
        let body = response.text().await.map_err(|err| ProviderQuotaError {
            provider: provider_name.clone(),
            message: format!(
                "Failed to read Z.ai quota response: {}",
                redact_secrets(&err.to_string(), &[&api_key])
            ),
            retryable: true,
        })?;

        if !status.is_success() {
            let snippet = redact_secrets(&body, &[&api_key]);
            let retryable =
                status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
            let message = if snippet.is_empty() {
                format!("Z.ai quota API returned HTTP {status}")
            } else {
                format!("Z.ai quota API returned HTTP {status}: {snippet}")
            };
            return Err(ProviderQuotaError {
                provider: provider_name,
                message,
                retryable,
            });
        }

        parse_zai_quota_json(&body, Utc::now(), Some(&api_key))
    }
}

/// Build the full Z.ai quota limit endpoint URL from a configurable base URL.
pub fn build_quota_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let base = if trimmed.is_empty() {
        "https://api.z.ai"
    } else {
        trimmed
    };

    if base.ends_with(ZAI_QUOTA_PATH) {
        base.to_string()
    } else if base.ends_with("/api") {
        format!("{base}/monitor/usage/quota/limit")
    } else {
        format!("{base}{ZAI_QUOTA_PATH}")
    }
}

/// Redact known secrets and Bearer tokens from error/log strings and bound length.
pub fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    let mut sanitized = text.to_string();
    for secret in secrets {
        let trimmed = secret.trim();
        if !trimmed.is_empty() {
            sanitized = sanitized.replace(trimmed, "[REDACTED]");
        }
        if !secret.is_empty() && *secret != trimmed {
            sanitized = sanitized.replace(secret, "[REDACTED]");
        }
    }

    sanitized = redact_bearer_tokens(&sanitized);

    let collapsed: String = sanitized
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let normalized = collapsed.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_count = normalized.chars().count();
    if char_count <= MAX_ERR_LEN {
        return normalized;
    }
    let mut truncated: String = normalized.chars().take(MAX_ERR_LEN - 3).collect();
    truncated.push_str("...");
    truncated
}

fn redact_bearer_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let needle = "bearer ";
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find(needle) {
        let prefix_start = cursor + rel;
        let token_start = prefix_start + needle.len();
        out.push_str(&input[cursor..prefix_start]);
        out.push_str(&input[prefix_start..token_start]);

        let rest = &input[token_start..];
        let token_len = rest
            .char_indices()
            .find(|&(_, ch)| ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | '}'))
            .map(|(idx, _)| idx)
            .unwrap_or(rest.len());

        let token = &rest[..token_len];
        if token.is_empty() {
            cursor = token_start;
        } else {
            out.push_str("[REDACTED]");
            cursor = token_start + token_len;
        }
    }

    out.push_str(&input[cursor..]);
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaiQuotaResponse {
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    msg: Option<String>,
    #[serde(default)]
    success: Option<bool>,
    #[serde(default)]
    data: Option<ZaiQuotaData>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaiQuotaData {
    #[serde(default)]
    limits: Vec<ZaiLimitEntry>,
    #[serde(default)]
    level: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaiLimitEntry {
    #[serde(rename = "type", default)]
    limit_type: String,
    #[serde(default)]
    unit: Option<u32>,
    #[serde(default)]
    number: Option<u64>,
    #[serde(default)]
    usage: Option<f64>,
    #[serde(default, alias = "current_value")]
    current_value: Option<f64>,
    #[serde(default)]
    remaining: Option<f64>,
    #[serde(default)]
    percentage: Option<f64>,
    #[serde(default, alias = "next_reset_time")]
    next_reset_time: Option<i64>,
}

/// Parse a Z.ai Coding Plan JSON quota payload into normalized [`RawQuotaBucket`] entries.
pub fn parse_zai_quota_json(
    body: &str,
    now: DateTime<Utc>,
    secret_to_redact: Option<&str>,
) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
    let provider_name = QuotaProviderKind::Zai.as_str().to_string();
    let secrets: Vec<&str> = secret_to_redact.into_iter().collect();
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(ProviderQuotaError {
            provider: provider_name,
            message: "Z.ai quota API returned empty response".to_string(),
            retryable: true,
        });
    }

    let parsed: ZaiQuotaResponse =
        serde_json::from_str(trimmed).map_err(|err| ProviderQuotaError {
            provider: provider_name.clone(),
            message: format!(
                "Failed to parse Z.ai quota JSON: {}",
                redact_secrets(&err.to_string(), &secrets)
            ),
            retryable: false,
        })?;

    let is_error_code = parsed.code.is_some_and(|c| c != 200 && c != 0);
    if parsed.success == Some(false) || is_error_code {
        let code_display = parsed
            .code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let detail = parsed
            .msg
            .as_deref()
            .map(|m| redact_secrets(m, &secrets))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "API reported failure".to_string());
        let retryable = parsed.code.is_some_and(|c| c == 429 || c >= 500);
        return Err(ProviderQuotaError {
            provider: provider_name,
            message: format!("Z.ai quota error (code {code_display}): {detail}"),
            retryable,
        });
    }

    let data = parsed.data.ok_or_else(|| ProviderQuotaError {
        provider: provider_name.clone(),
        message: "Z.ai quota response contained no active Coding Plan limits".to_string(),
        retryable: false,
    })?;

    if data.limits.is_empty() {
        return Err(ProviderQuotaError {
            provider: provider_name,
            message: "Z.ai quota response contained empty `data.limits`".to_string(),
            retryable: false,
        });
    }

    let plan_type = data
        .level
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut buckets = Vec::with_capacity(data.limits.len());
    let mut seen_ids: HashMap<String, usize> = HashMap::new();

    for entry in data.limits {
        let limit_type_upper = entry.limit_type.trim().to_ascii_uppercase();
        if limit_type_upper.is_empty() {
            continue;
        }

        let window_minutes = parse_zai_window_minutes(entry.unit, entry.number, &limit_type_upper);
        let window_label = window_minutes
            .map(format_window_label)
            .unwrap_or_else(|| limit_type_upper.to_ascii_lowercase());

        let (prefix, group, credits_balance) = match limit_type_upper.as_str() {
            "TOKENS_LIMIT" => ("tokens".to_string(), None, None),
            "CREDIT_LIMIT" => (
                "credits".to_string(),
                None,
                entry.remaining.filter(|r| r.is_finite()),
            ),
            "TIME_LIMIT" => ("tools".to_string(), Some("mcp/tools".to_string()), None),
            other => {
                let lower = other.to_ascii_lowercase();
                (lower.clone(), Some(lower), None)
            }
        };

        let base_id = format!("zai:{prefix}:{window_label}");
        let count = seen_ids.entry(base_id.clone()).or_insert(0);
        *count += 1;
        let id = if *count == 1 {
            base_id
        } else {
            format!("{base_id}:{}", *count)
        };

        let used_pct = compute_used_pct(&entry);
        let resets_at = parse_reset_timestamp(entry.next_reset_time);

        buckets.push(RawQuotaBucket {
            id,
            provider: provider_name.clone(),
            account: "default".to_string(),
            group,
            window_label,
            window_minutes,
            used_pct,
            resets_at,
            credits_balance,
            plan_type: plan_type.clone(),
            source: ZAI_SOURCE.to_string(),
            observed_at: now,
            upstream_provider: None,
            account_key: None,
            reset_credits: None,
        });
    }

    Ok(buckets)
}

fn compute_used_pct(entry: &ZaiLimitEntry) -> f64 {
    if let (Some(current), Some(usage)) = (entry.current_value, entry.usage)
        && current.is_finite()
        && usage.is_finite()
        && usage > 0.0
    {
        return ((current / usage) * 100.0).clamp(0.0, 100.0);
    }

    if let (Some(remaining), Some(usage)) = (entry.remaining, entry.usage)
        && remaining.is_finite()
        && usage.is_finite()
        && usage > 0.0
    {
        return (((usage - remaining) / usage) * 100.0).clamp(0.0, 100.0);
    }

    entry
        .percentage
        .filter(|p| p.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 100.0)
}

fn parse_reset_timestamp(raw: Option<i64>) -> Option<DateTime<Utc>> {
    let val = raw?;
    if val <= 0 {
        return None;
    }
    if val > 10_000_000_000 {
        DateTime::from_timestamp_millis(val)
    } else {
        DateTime::from_timestamp(val, 0)
    }
}

/// Map Z.ai `(unit, number)` quota window parameters to minutes.
pub fn parse_zai_window_minutes(
    unit: Option<u32>,
    number: Option<u64>,
    limit_type: &str,
) -> Option<u64> {
    let unit = unit?;
    let default_hours = if matches!(limit_type, "TOKENS_LIMIT" | "CREDIT_LIMIT") {
        5
    } else {
        1
    };

    match unit {
        2 => Some(number.unwrap_or(1).max(1)),
        3 => number.unwrap_or(default_hours).max(1).checked_mul(60),
        1 | 4 => number.unwrap_or(1).max(1).checked_mul(1_440),
        6 => number.unwrap_or(1).max(1).checked_mul(10_080),
        5 => number.unwrap_or(1).max(1).checked_mul(43_200),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuotaEngine;
    use crate::config::{AntigravityQuotaConfig, CodexQuotaConfig, QuotaConfig};
    use crate::types::{PacingState, QuotaProviderKind};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_http_server(
        responses: Vec<(&'static str, &'static str, String)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut captured = Vec::with_capacity(responses.len());
            for (status_line, content_type, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap();
                captured.push(String::from_utf8_lossy(&buf[..n]).to_string());

                let reply = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
            captured
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn test_build_quota_url_variants() {
        assert_eq!(
            build_quota_url("https://api.z.ai"),
            "https://api.z.ai/api/monitor/usage/quota/limit"
        );
        assert_eq!(
            build_quota_url("https://open.bigmodel.cn/"),
            "https://open.bigmodel.cn/api/monitor/usage/quota/limit"
        );
        assert_eq!(
            build_quota_url("https://api.z.ai/api"),
            "https://api.z.ai/api/monitor/usage/quota/limit"
        );
        assert_eq!(
            build_quota_url("https://proxy.example/api/monitor/usage/quota/limit/"),
            "https://proxy.example/api/monitor/usage/quota/limit"
        );
    }

    #[test]
    fn test_parse_zai_credit_limit_payload() {
        let payload = r#"{
          "code": 200,
          "msg": "Operation successful",
          "data": {
            "limits": [
              {
                "type": "CREDIT_LIMIT",
                "unit": 3,
                "number": 5,
                "usage": 2000,
                "currentValue": 71,
                "remaining": 1929,
                "percentage": 3,
                "nextResetTime": 1786073946574
              },
              {
                "type": "CREDIT_LIMIT",
                "unit": 6,
                "number": 1,
                "usage": 10000,
                "currentValue": 71,
                "remaining": 9929,
                "percentage": 1,
                "nextResetTime": 1786660486998
              }
            ],
            "level": "lite"
          },
          "success": true
        }"#;

        let now = DateTime::from_timestamp_millis(1786060000000).unwrap();
        let buckets = parse_zai_quota_json(payload, now, None).unwrap();
        assert_eq!(buckets.len(), 2);

        let b5h = &buckets[0];
        assert_eq!(b5h.id, "zai:credits:5h");
        assert_eq!(b5h.provider, "zai");
        assert_eq!(b5h.window_label, "5h");
        assert_eq!(b5h.window_minutes, Some(300));
        assert!((b5h.used_pct - 3.55).abs() < 1e-6);
        assert_eq!(b5h.credits_balance, Some(1929.0));
        assert_eq!(b5h.plan_type.as_deref(), Some("lite"));
        assert_eq!(
            b5h.resets_at,
            Some(DateTime::from_timestamp_millis(1786073946574).unwrap())
        );

        let b1w = &buckets[1];
        assert_eq!(b1w.id, "zai:credits:7d");
        assert_eq!(b1w.window_label, "7d");
        assert_eq!(b1w.window_minutes, Some(10_080));
        assert!((b1w.used_pct - 0.71).abs() < 1e-6);
        assert_eq!(b1w.credits_balance, Some(9929.0));
        assert_eq!(
            b1w.resets_at,
            Some(DateTime::from_timestamp_millis(1786660486998).unwrap())
        );
    }

    #[test]
    fn test_parse_zai_tokens_and_time_limit_payload() {
        let payload = r#"{
          "code": 200,
          "msg": "Operation successful",
          "data": {
            "limits": [
              {
                "type": "TIME_LIMIT",
                "unit": 5,
                "number": 1,
                "usage": 1000,
                "currentValue": 0,
                "remaining": 1000,
                "percentage": 0,
                "nextResetTime": 1798649324998
              },
              {
                "type": "TOKENS_LIMIT",
                "unit": 3,
                "number": 5,
                "percentage": 0
              },
              {
                "type": "TOKENS_LIMIT",
                "unit": 6,
                "number": 1,
                "percentage": 3,
                "nextResetTime": 1797210727983
              }
            ],
            "level": "pro"
          },
          "success": true
        }"#;

        let now = Utc::now();
        let buckets = parse_zai_quota_json(payload, now, None).unwrap();
        assert_eq!(buckets.len(), 3);

        assert_eq!(buckets[0].id, "zai:tools:30d");
        assert_eq!(buckets[0].group.as_deref(), Some("mcp/tools"));
        assert_eq!(buckets[0].window_label, "30d");
        assert_eq!(buckets[0].window_minutes, Some(43_200));
        assert_eq!(buckets[0].plan_type.as_deref(), Some("pro"));

        assert_eq!(buckets[1].id, "zai:tokens:5h");
        assert_eq!(buckets[1].group, None);
        assert_eq!(buckets[1].window_label, "5h");
        assert_eq!(buckets[1].window_minutes, Some(300));
        assert_eq!(buckets[1].resets_at, None);
        assert!((buckets[1].used_pct - 0.0).abs() < 1e-9);

        assert_eq!(buckets[2].id, "zai:tokens:7d");
        assert_eq!(buckets[2].window_label, "7d");
        assert_eq!(buckets[2].window_minutes, Some(10_080));
        assert!((buckets[2].used_pct - 3.0).abs() < 1e-9);
        assert!(buckets[2].resets_at.is_some());
    }

    #[tokio::test]
    async fn test_key_resolution_priority_and_unconfigured_skip() {
        // 1. No inline key and no env keys -> clean skip (Ok(empty))
        let unconfigured = ZaiQuotaProvider::with_env_lookup(ZaiQuotaConfig::default(), |_| None);
        assert!(unconfigured.fetch().await.unwrap().is_empty());

        // 2. Explicit api_key_env missing (and no inline api_key) -> non-retryable error
        let missing_explicit = ZaiQuotaProvider::with_env_lookup(
            ZaiQuotaConfig {
                api_key_env: Some("MY_ZAI_ENV".to_string()),
                ..Default::default()
            },
            |_| None,
        );
        let err = missing_explicit.fetch().await.unwrap_err();
        assert_eq!(err.provider, "zai");
        assert!(!err.retryable);
        assert!(err.message.contains("MY_ZAI_ENV"));

        // 3. Precedence check: api_key_env > api_key > ZAI_API_KEY > ZAI_GLM47_KEY
        let env_provider = ZaiQuotaProvider::with_env_lookup(
            ZaiQuotaConfig {
                api_key_env: Some("CUSTOM_ENV".to_string()),
                api_key: Some("inline-val".to_string()),
                ..Default::default()
            },
            |name| match name {
                "CUSTOM_ENV" => Some("from-custom-env".to_string()),
                "ZAI_API_KEY" => Some("from-zai-api-key".to_string()),
                "ZAI_GLM47_KEY" => Some("from-glm47".to_string()),
                _ => None,
            },
        );
        assert_eq!(
            env_provider.resolve_api_key().unwrap().as_deref(),
            Some("from-custom-env")
        );

        let fallback_provider =
            ZaiQuotaProvider::with_env_lookup(ZaiQuotaConfig::default(), |name| match name {
                "ZAI_GLM47_KEY" => Some("from-glm47".to_string()),
                _ => None,
            });
        assert_eq!(
            fallback_provider.resolve_api_key().unwrap().as_deref(),
            Some("from-glm47")
        );
    }

    #[tokio::test]
    async fn test_mock_http_server_success_and_headers() {
        let now = DateTime::from_timestamp_millis(1_790_000_000_000).unwrap();
        let reset_5h_ms = now.timestamp_millis() + 3_600_000; // 1h remaining in 5h window -> 80% elapsed
        let body = format!(
            r#"{{
              "code": 200,
              "msg": "Operation successful",
              "data": {{
                "limits": [
                  {{
                    "type": "TOKENS_LIMIT",
                    "unit": 3,
                    "number": 5,
                    "percentage": 15,
                    "nextResetTime": {reset_5h_ms}
                  }},
                  {{
                    "type": "CREDIT_LIMIT",
                    "unit": 6,
                    "number": 1,
                    "usage": 1000,
                    "currentValue": 100,
                    "remaining": 900,
                    "percentage": 10,
                    "nextResetTime": {reset_7d_ms}
                  }}
                ],
                "level": "pro"
              }},
              "success": true
            }}"#,
            reset_7d_ms = now.timestamp_millis() + 5 * 86_400_000
        );

        let (base_url, handle) =
            spawn_mock_http_server(vec![("200 OK", "application/json", body)]).await;

        let secret = "zai_test_secret_token_alpha";
        let zai_cfg = ZaiQuotaConfig {
            enabled: true,
            base_url,
            api_key_env: Some("TEST_ZAI_KEY".to_string()),
            api_key: None,
            organization: Some("org-h3".to_string()),
            project: Some("proj-quota".to_string()),
            timeout_secs: 5,
        };
        let provider = ZaiQuotaProvider::with_env_lookup(zai_cfg.clone(), move |name| {
            if name == "TEST_ZAI_KEY" {
                Some(secret.to_string())
            } else {
                None
            }
        });

        let cache_dir = TempDir::new().unwrap();
        let engine = QuotaEngine::with_providers(
            QuotaConfig {
                cache_path: Some(cache_dir.path().join("cache.json")),
                codex: CodexQuotaConfig {
                    enabled: false,
                    ..Default::default()
                },
                antigravity: AntigravityQuotaConfig {
                    enabled: false,
                    ..Default::default()
                },
                zai: zai_cfg,
                ..Default::default()
            },
            vec![Box::new(provider)],
        );

        let snapshot = engine
            .collect_at(Some(QuotaProviderKind::Zai), true, now)
            .await
            .unwrap();
        assert!(snapshot.provider_errors.is_empty());
        assert_eq!(snapshot.buckets.len(), 2);

        let tok_5h = snapshot
            .buckets
            .iter()
            .find(|b| b.id == "zai:tokens:5h")
            .unwrap();
        assert_eq!(tok_5h.pacing.state, PacingState::PushHard);
        assert!(!snapshot.alerts.is_empty());

        let snapshot_json = serde_json::to_string(&snapshot).unwrap();
        assert!(!snapshot_json.contains(secret));

        let requests = handle.await.unwrap();
        assert_eq!(requests.len(), 1);
        let req_lower = requests[0].to_ascii_lowercase();
        assert!(requests[0].starts_with("GET /api/monitor/usage/quota/limit "));
        assert!(req_lower.contains(&format!("authorization: bearer {secret}")));
        assert!(req_lower.contains("bigmodel-organization: org-h3"));
        assert!(req_lower.contains("bigmodel-project: proj-quota"));
    }

    #[tokio::test]
    async fn test_mock_http_server_error_and_non_coding_plan_redacts_secret() {
        let secret = "zai_secret_leak_check_424242";
        let http_401_body =
            format!(r#"{{"error":"unauthorized Bearer {secret} and raw={secret}"}}"#);
        let non_plan_body = format!(
            r#"{{"code":403,"msg":"No active Coding Plan for Bearer {secret} ({secret})","success":false}}"#
        );

        let (base_url, handle) = spawn_mock_http_server(vec![
            ("401 Unauthorized", "application/json", http_401_body),
            ("200 OK", "application/json", non_plan_body),
        ])
        .await;

        let zai_cfg = ZaiQuotaConfig {
            enabled: true,
            base_url,
            api_key_env: None,
            api_key: Some(secret.to_string()),
            organization: None,
            project: None,
            timeout_secs: 5,
        };
        let provider = ZaiQuotaProvider::with_env_lookup(zai_cfg.clone(), |_| None);
        assert!(!format!("{provider:?}").contains(secret));

        let cache_dir = TempDir::new().unwrap();
        let engine = QuotaEngine::with_providers(
            QuotaConfig {
                cache_path: Some(cache_dir.path().join("cache.json")),
                zai: zai_cfg,
                ..Default::default()
            },
            vec![Box::new(provider)],
        );

        // First call -> HTTP 401 with echoed secret & Bearer token
        let snap_401 = engine
            .collect(Some(QuotaProviderKind::Zai), true)
            .await
            .unwrap();
        assert!(snap_401.buckets.is_empty());
        assert_eq!(snap_401.provider_errors.len(), 1);
        assert!(!snap_401.provider_errors[0].retryable);
        assert!(snap_401.provider_errors[0].message.contains("[REDACTED]"));
        assert!(!serde_json::to_string(&snap_401).unwrap().contains(secret));

        // Second call -> HTTP 200 with code=403, success=false
        let snap_non_plan = engine
            .collect(Some(QuotaProviderKind::Zai), true)
            .await
            .unwrap();
        assert!(snap_non_plan.buckets.is_empty());
        assert_eq!(snap_non_plan.provider_errors.len(), 1);
        assert!(!snap_non_plan.provider_errors[0].retryable);
        assert!(
            snap_non_plan.provider_errors[0]
                .message
                .contains("[REDACTED]")
        );
        assert!(
            !serde_json::to_string(&snap_non_plan)
                .unwrap()
                .contains(secret)
        );

        let _ = handle.await.unwrap();
    }
}
