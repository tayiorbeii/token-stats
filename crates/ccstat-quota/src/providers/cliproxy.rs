//! CLIProxyAPI multi-account management hub quota adapter (v0 & v8).

use crate::config::{CliproxyHubConfig, CliproxyQuotaConfig};
use crate::provider::{ProviderFetchOutcome, QuotaProvider, RawQuotaBucket};
use crate::providers::claude::parse_claude_oauth_usage_json;
use crate::providers::zai::redact_secrets;
use crate::types::{ProviderQuotaError, QuotaProviderKind, format_window_label};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const ANTHROPIC_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CODEX_WHAM_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Collects multi-account OAuth quota windows from configured CLIProxyAPI management hubs.
#[derive(Clone)]
pub struct CliproxyQuotaProvider {
    config: CliproxyQuotaConfig,
    client: reqwest::Client,
    env_lookup: EnvLookup,
}

impl std::fmt::Debug for CliproxyQuotaProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CliproxyQuotaProvider")
            .field("config", &self.config)
            .finish()
    }
}

impl CliproxyQuotaProvider {
    /// Create a CLIProxyAPI quota provider reading env variables from the process environment.
    pub fn new(config: CliproxyQuotaConfig) -> Self {
        Self::with_env_lookup(config, |key| std::env::var(key).ok())
    }

    /// Create a CLIProxyAPI quota provider with a custom env lookup (ideal for tests).
    pub fn with_env_lookup<F>(config: CliproxyQuotaConfig, lookup: F) -> Self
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

    fn collect_configured_hubs(&self) -> (Vec<CliproxyHubConfig>, Vec<ProviderQuotaError>) {
        let mut hubs: Vec<CliproxyHubConfig> = Vec::new();
        let mut errors: Vec<ProviderQuotaError> = Vec::new();
        let mut seen_urls: HashSet<String> = HashSet::new();

        for hub in &self.config.hubs {
            if !hub.enabled {
                continue;
            }
            let norm = normalize_url(&hub.url);
            if norm.is_empty() {
                continue;
            }
            if seen_urls.insert(norm) {
                hubs.push(hub.clone());
            }
        }

        if self.config.import_t3_settings {
            let t3_path = self.config.t3_settings_path.clone().or_else(|| {
                dirs::home_dir().map(|h| h.join(".t3").join("userdata").join("settings.json"))
            });
            if let Some(path) = t3_path {
                match discover_t3_cliproxy_hubs(&path) {
                    Ok(discovered) => {
                        for hub in discovered {
                            let norm = normalize_url(&hub.url);
                            if !norm.is_empty() && seen_urls.insert(norm) {
                                hubs.push(hub);
                            }
                        }
                    }
                    Err(err) => errors.push(err),
                }
            }
        }

        (hubs, errors)
    }

    fn resolve_management_key(
        &self,
        hub: &CliproxyHubConfig,
    ) -> Result<String, ProviderQuotaError> {
        let provider_name = QuotaProviderKind::Cliproxy.as_str().to_string();
        let inline_key = hub
            .management_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_masked_placeholder(s))
            .map(str::to_string);

        if let Some(env_name) = hub
            .management_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(key) = self.lookup_non_empty_env(env_name).or(inline_key) {
                return Ok(key);
            }
            return Err(ProviderQuotaError {
                provider: provider_name,
                message: format!(
                    "CLIProxyAPI hub `{}` env var `{env_name}` is not set",
                    hub.label
                ),
                retryable: false,
            });
        }

        if let Some(key) = inline_key {
            return Ok(key);
        }

        let hub_env_key = format!(
            "CLIPROXY_{}_KEY",
            slugify(&hub.label)
                .to_ascii_uppercase()
                .replace(['-', '.'], "_")
        );
        if let Some(key) = self
            .lookup_non_empty_env(&hub_env_key)
            .or_else(|| self.lookup_non_empty_env("CLIPROXY_MANAGEMENT_KEY"))
        {
            return Ok(key);
        }

        Err(ProviderQuotaError {
            provider: provider_name,
            message: format!(
                "CLIProxyAPI hub `{}` has no plaintext management key or env var",
                hub.label
            ),
            retryable: false,
        })
    }

    async fn fetch_hub(&self, hub: &CliproxyHubConfig, now: DateTime<Utc>) -> ProviderFetchOutcome {
        let mut outcome = ProviderFetchOutcome::default();
        let key = match self.resolve_management_key(hub) {
            Ok(k) => k,
            Err(err) => {
                outcome.errors.push(err);
                return outcome;
            }
        };

        let base = normalize_url(&hub.url);
        let timeout = Duration::from_secs(self.config.timeout_secs.max(1));
        let (prefix, entries) = match self.fetch_auth_files(hub, &base, &key, timeout).await {
            Ok(res) => res,
            Err(err) => {
                outcome.errors.push(err);
                return outcome;
            }
        };

        let source_tag = if prefix.starts_with("/v8") {
            "cliproxy_management_v8"
        } else {
            "cliproxy_management_v0"
        };

        let hub_slug = slugify(&hub.label);
        let mut seen_accts: HashMap<String, usize> = HashMap::new();
        let mut targets = Vec::new();

        for entry in entries {
            if entry.disabled == Some(true) {
                continue;
            }
            let Some(kind) = entry.classify_provider() else {
                continue;
            };
            let Some(auth_index) = entry.auth_index_string() else {
                continue;
            };

            let raw_acct = entry.display_label().unwrap_or_else(|| auth_index.clone());
            let base_acct = format!("{hub_slug}:{}", slugify(&raw_acct));
            let count = seen_accts.entry(base_acct.clone()).or_insert(0);
            *count += 1;
            let account_id = if *count == 1 {
                base_acct
            } else {
                format!("{base_acct}:{}", *count)
            };

            targets.push((entry, kind, auth_index, account_id));
        }

        let per_account_futs = targets
            .into_iter()
            .map(|(entry, kind, auth_index, acct_id)| {
                let base_ref = &base;
                let key_ref = &key;
                async move {
                    self.fetch_account_usage(
                        hub,
                        base_ref,
                        prefix,
                        key_ref,
                        timeout,
                        &entry,
                        kind,
                        &auth_index,
                        &acct_id,
                        source_tag,
                        now,
                    )
                    .await
                }
            });

        for res in join_all(per_account_futs).await {
            match res {
                Ok(buckets) => outcome.buckets.extend(buckets),
                Err(err) => outcome.errors.push(err),
            }
        }

        outcome
    }

    async fn fetch_auth_files(
        &self,
        hub: &CliproxyHubConfig,
        base: &str,
        key: &str,
        timeout: Duration,
    ) -> Result<(&'static str, Vec<AuthFileEntry>), ProviderQuotaError> {
        let provider_name = QuotaProviderKind::Cliproxy.as_str().to_string();
        let prefixes = management_prefixes(&hub.api_version);

        for (idx, &prefix) in prefixes.iter().enumerate() {
            let url = format!("{base}{prefix}/auth-files");
            let resp = self
                .client
                .get(&url)
                .bearer_auth(key)
                .header("X-Management-Key", key)
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(timeout)
                .send()
                .await
                .map_err(|err| ProviderQuotaError {
                    provider: provider_name.clone(),
                    message: format!(
                        "CLIProxyAPI hub `{}` request failed: {}",
                        hub.label,
                        redact_secrets(&err.to_string(), &[key])
                    ),
                    retryable: true,
                })?;

            let status = resp.status();
            let has_fallback = idx + 1 < prefixes.len();
            if has_fallback
                && (status == reqwest::StatusCode::NOT_FOUND
                    || status == reqwest::StatusCode::METHOD_NOT_ALLOWED)
            {
                continue;
            }

            let body = resp.text().await.map_err(|err| ProviderQuotaError {
                provider: provider_name.clone(),
                message: format!(
                    "CLIProxyAPI hub `{}` read failed: {}",
                    hub.label,
                    redact_secrets(&err.to_string(), &[key])
                ),
                retryable: true,
            })?;

            if !status.is_success() {
                let snippet = redact_secrets(&body, &[key]);
                let retryable =
                    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
                let detail = if snippet.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {snippet}")
                };
                return Err(ProviderQuotaError {
                    provider: provider_name,
                    message: format!("CLIProxyAPI hub `{}` failed ({detail})", hub.label),
                    retryable,
                });
            }

            let entries = parse_auth_files_json(&body, key)?;
            return Ok((prefix, entries));
        }

        Err(ProviderQuotaError {
            provider: provider_name,
            message: format!(
                "CLIProxyAPI hub `{}` did not expose v0 or v8 auth-files endpoints",
                hub.label
            ),
            retryable: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_account_usage(
        &self,
        hub: &CliproxyHubConfig,
        base: &str,
        prefix: &str,
        key: &str,
        timeout: Duration,
        entry: &AuthFileEntry,
        kind: UpstreamAccountKind,
        auth_index: &str,
        account_id: &str,
        source_tag: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
        let provider_name = QuotaProviderKind::Cliproxy.as_str().to_string();
        let url = format!("{base}{prefix}/api-call");

        let payload = match kind {
            UpstreamAccountKind::Claude => json!({
                "authIndex": auth_index,
                "method": "GET",
                "url": ANTHROPIC_USAGE_URL,
                "header": {
                    "Authorization": "Bearer $TOKEN$",
                    "anthropic-beta": "oauth-2025-04-20",
                    "User-Agent": "claude-code/2.1.0",
                    "Accept": "application/json"
                }
            }),
            UpstreamAccountKind::Codex => json!({
                "authIndex": auth_index,
                "method": "GET",
                "url": CODEX_WHAM_USAGE_URL,
                "header": {
                    "Authorization": "Bearer $TOKEN$",
                    "Accept": "application/json"
                }
            }),
        };

        let resp = self
            .client
            .post(&url)
            .bearer_auth(key)
            .header("X-Management-Key", key)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .timeout(timeout)
            .send()
            .await
            .map_err(|err| ProviderQuotaError {
                provider: provider_name.clone(),
                message: format!(
                    "CLIProxyAPI `{account_id}` api-call failed: {}",
                    redact_secrets(&err.to_string(), &[key])
                ),
                retryable: true,
            })?;

        let outer_status = resp.status();
        let outer_body = resp.text().await.map_err(|err| ProviderQuotaError {
            provider: provider_name.clone(),
            message: format!(
                "CLIProxyAPI `{account_id}` read failed: {}",
                redact_secrets(&err.to_string(), &[key])
            ),
            retryable: true,
        })?;

        if !outer_status.is_success() {
            let snippet = redact_secrets(&outer_body, &[key]);
            let cooldown_hint = format_cooldown_hint(entry);
            let retryable = outer_status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || outer_status.is_server_error();
            return Err(ProviderQuotaError {
                provider: provider_name,
                message: format!(
                    "CLIProxyAPI `{account_id}` returned HTTP {outer_status}{cooldown_hint}: {snippet}"
                ),
                retryable,
            });
        }

        let api_call: ApiCallEnvelope =
            serde_json::from_str(&outer_body).map_err(|err| ProviderQuotaError {
                provider: provider_name.clone(),
                message: format!(
                    "CLIProxyAPI `{account_id}` invalid api-call envelope: {}",
                    redact_secrets(&err.to_string(), &[key])
                ),
                retryable: false,
            })?;

        let inner_status = api_call.status_code.unwrap_or(200);
        let inner_body = api_call.body_text();

        if inner_status >= 400 {
            let snippet = redact_secrets(&inner_body, &[key]);
            let cooldown_hint = format_cooldown_hint(entry);
            let retryable = inner_status == 429 || inner_status >= 500 || entry.is_cooldown();
            return Err(ProviderQuotaError {
                provider: provider_name,
                message: format!(
                    "CLIProxyAPI `{account_id}` upstream HTTP {inner_status}{cooldown_hint}: {snippet}"
                ),
                retryable,
            });
        }

        let (mut buckets, upstream) = match kind {
            UpstreamAccountKind::Claude => (
                parse_claude_oauth_usage_json(
                    &inner_body,
                    &provider_name,
                    account_id,
                    Some(hub.label.as_str()),
                    entry.plan_type.as_deref(),
                    source_tag,
                    now,
                    Some(key),
                )?,
                QuotaProviderKind::Claude,
            ),
            UpstreamAccountKind::Codex => (
                parse_codex_wham_usage_json(
                    &inner_body,
                    &provider_name,
                    account_id,
                    Some(hub.label.as_str()),
                    entry.plan_type.as_deref(),
                    source_tag,
                    now,
                    Some(key),
                )?,
                QuotaProviderKind::Codex,
            ),
        };
        for bucket in &mut buckets {
            bucket.upstream_provider = Some(upstream);
        }
        Ok(buckets)
    }
}

#[async_trait]
impl QuotaProvider for CliproxyQuotaProvider {
    fn kind(&self) -> QuotaProviderKind {
        QuotaProviderKind::Cliproxy
    }

    async fn fetch(&self) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
        let outcome = self.fetch_with_errors().await;
        if outcome.buckets.is_empty()
            && let Some(err) = outcome.errors.into_iter().next()
        {
            return Err(err);
        }
        Ok(outcome.buckets)
    }

    async fn fetch_with_errors(&self) -> ProviderFetchOutcome {
        let now = Utc::now();
        let (hubs, mut errors) = self.collect_configured_hubs();
        if hubs.is_empty() {
            return ProviderFetchOutcome {
                buckets: Vec::new(),
                errors,
            };
        }

        let hub_outcomes = join_all(hubs.iter().map(|hub| self.fetch_hub(hub, now))).await;
        let mut buckets = Vec::new();
        for res in hub_outcomes {
            buckets.extend(res.buckets);
            errors.extend(res.errors);
        }

        ProviderFetchOutcome { buckets, errors }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpstreamAccountKind {
    Claude,
    Codex,
}

#[derive(Debug, Deserialize)]
struct AuthFileEntry {
    #[serde(default, alias = "authIndex", alias = "AuthIndex")]
    auth_index: Option<Value>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default, rename = "type")]
    account_type: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    disabled: Option<bool>,
    #[serde(default)]
    unavailable: Option<bool>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    next_retry_after: Option<String>,
    #[serde(default)]
    plan_type: Option<String>,
}

impl AuthFileEntry {
    fn auth_index_string(&self) -> Option<String> {
        match self.auth_index.as_ref() {
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => self
                .id
                .as_deref()
                .or(self.name.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }

    fn classify_provider(&self) -> Option<UpstreamAccountKind> {
        let raw = self
            .provider
            .as_deref()
            .or(self.account_type.as_deref())
            .or(self.channel.as_deref())?
            .trim()
            .to_ascii_lowercase();
        if raw.contains("claude") || raw.contains("anthropic") {
            Some(UpstreamAccountKind::Claude)
        } else if raw.contains("codex") || raw.contains("openai") || raw.contains("chatgpt") {
            Some(UpstreamAccountKind::Codex)
        } else {
            None
        }
    }

    fn display_label(&self) -> Option<String> {
        self.label
            .as_deref()
            .or(self.email.as_deref())
            .or(self.account.as_deref())
            .or(self.name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_suffix(".json").unwrap_or(s).to_string())
    }

    fn is_cooldown(&self) -> bool {
        self.unavailable == Some(true)
            || self
                .status
                .as_deref()
                .map(|s| s.to_ascii_lowercase())
                .is_some_and(|s| s.contains("cooldown") || s.contains("rate_limit"))
    }
}

fn format_cooldown_hint(entry: &AuthFileEntry) -> String {
    if !entry.is_cooldown() {
        return String::new();
    }
    match entry
        .next_retry_after
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(ts) => format!(" (cooldown until {ts})"),
        None => " (in cooldown)".to_string(),
    }
}

#[derive(Deserialize)]
struct ApiCallEnvelope {
    #[serde(default, alias = "statusCode")]
    status_code: Option<u16>,
    #[serde(default)]
    body: Option<Value>,
}

impl ApiCallEnvelope {
    fn body_text(&self) -> String {
        match self.body.as_ref() {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        }
    }
}

#[derive(Deserialize)]
struct AuthFilesObject {
    #[serde(default)]
    files: Option<Vec<AuthFileEntry>>,
    #[serde(default)]
    data: Option<Vec<AuthFileEntry>>,
    #[serde(default)]
    auth_files: Option<Vec<AuthFileEntry>>,
}

fn parse_auth_files_json(
    body: &str,
    secret_to_redact: &str,
) -> Result<Vec<AuthFileEntry>, ProviderQuotaError> {
    let provider_name = QuotaProviderKind::Cliproxy.as_str().to_string();
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if trimmed.starts_with('[') {
        return serde_json::from_str::<Vec<AuthFileEntry>>(trimmed).map_err(|err| {
            ProviderQuotaError {
                provider: provider_name,
                message: format!(
                    "Failed to parse CLIProxyAPI auth-files list: {}",
                    redact_secrets(&err.to_string(), &[secret_to_redact])
                ),
                retryable: false,
            }
        });
    }

    let obj: AuthFilesObject = serde_json::from_str(trimmed).map_err(|err| ProviderQuotaError {
        provider: provider_name,
        message: format!(
            "Failed to parse CLIProxyAPI auth-files response: {}",
            redact_secrets(&err.to_string(), &[secret_to_redact])
        ),
        retryable: false,
    })?;

    Ok(obj
        .files
        .or(obj.data)
        .or(obj.auth_files)
        .unwrap_or_default())
}

#[derive(Deserialize)]
struct CodexWhamResponse {
    #[serde(default)]
    plan_type: Option<String>,
    #[serde(default)]
    rate_limit: Option<CodexWhamRateLimit>,
    #[serde(default)]
    credits: Option<CodexWhamCredits>,
}

#[derive(Deserialize)]
struct CodexWhamRateLimit {
    #[serde(default)]
    primary_window: Option<CodexWhamWindow>,
    #[serde(default)]
    secondary_window: Option<CodexWhamWindow>,
}

#[derive(Deserialize)]
struct CodexWhamWindow {
    #[serde(default)]
    used_percent: Option<f64>,
    #[serde(default)]
    limit_window_seconds: Option<u64>,
    #[serde(default)]
    reset_at: Option<i64>,
}

#[derive(Deserialize)]
struct CodexWhamCredits {
    #[serde(default)]
    balance: Option<Value>,
}

#[allow(clippy::too_many_arguments)]
fn parse_codex_wham_usage_json(
    body: &str,
    provider: &str,
    account: &str,
    group: Option<&str>,
    fallback_plan: Option<&str>,
    source: &str,
    now: DateTime<Utc>,
    secret_to_redact: Option<&str>,
) -> Result<Vec<RawQuotaBucket>, ProviderQuotaError> {
    let secrets: Vec<&str> = secret_to_redact.into_iter().collect();
    let parsed: CodexWhamResponse =
        serde_json::from_str(body.trim()).map_err(|err| ProviderQuotaError {
            provider: provider.to_string(),
            message: format!(
                "Failed to parse upstream Codex usage JSON: {}",
                redact_secrets(&err.to_string(), &secrets)
            ),
            retryable: false,
        })?;

    let plan = parsed
        .plan_type
        .as_deref()
        .or(fallback_plan)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let balance = parsed.credits.and_then(|c| match c.balance {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    });

    let Some(rate) = parsed.rate_limit else {
        return Ok(Vec::new());
    };

    let mut buckets = Vec::new();
    for (slot, maybe_win) in [
        ("primary", rate.primary_window),
        ("secondary", rate.secondary_window),
    ] {
        let Some(win) = maybe_win else {
            continue;
        };
        let window_minutes = win.limit_window_seconds.map(|s| (s / 60).max(1));
        let window_label = window_minutes
            .map(format_window_label)
            .unwrap_or_else(|| slot.to_string());
        let used_pct = win
            .used_percent
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, 100.0);
        let resets_at = win
            .reset_at
            .and_then(|secs| DateTime::from_timestamp(secs, 0));

        buckets.push(RawQuotaBucket {
            id: format!("{provider}:{account}:{window_label}"),
            provider: provider.to_string(),
            account: account.to_string(),
            group: group.map(str::to_string),
            window_label,
            window_minutes,
            used_pct,
            resets_at,
            credits_balance: balance,
            plan_type: plan.clone(),
            source: source.to_string(),
            observed_at: now,
            upstream_provider: None,
            account_key: None,
            reset_credits: None,
        });
    }

    Ok(buckets)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3UsageLimitSource {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default, alias = "management_key")]
    management_key: Option<String>,
    #[serde(default, alias = "management_key_env")]
    management_key_env: Option<String>,
    #[serde(default, alias = "api_version")]
    api_version: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

/// Detect whether a stored key string is a UI-masked placeholder rather than a real credential.
pub fn is_masked_placeholder(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("[redacted]")
        || trimmed.eq_ignore_ascii_case("redacted")
        || trimmed.chars().all(|c| matches!(c, '•' | '*' | '●' | '·'))
        || !trimmed.is_ascii()
}

/// Perform opt-in read-only import of enabled `cliproxy` entries from T3 Code settings.json.
pub fn discover_t3_cliproxy_hubs(
    path: &Path,
) -> Result<Vec<CliproxyHubConfig>, ProviderQuotaError> {
    if !path.exists() {
        return Ok(Vec::new());
    }

    let raw = std::fs::read_to_string(path).map_err(|err| ProviderQuotaError {
        provider: QuotaProviderKind::Cliproxy.as_str().to_string(),
        message: format!("Failed to read T3 settings {}: {err}", path.display()),
        retryable: false,
    })?;

    let root: Value = serde_json::from_str(&raw).map_err(|err| ProviderQuotaError {
        provider: QuotaProviderKind::Cliproxy.as_str().to_string(),
        message: format!("Invalid JSON in T3 settings {}: {err}", path.display()),
        retryable: false,
    })?;

    let Some(sources) = root.get("usageLimitSources") else {
        return Ok(Vec::new());
    };

    let entries: Vec<(String, Value)> = match sources {
        Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Value::Array(arr) => arr
            .iter()
            .enumerate()
            .map(|(idx, v)| (format!("t3-hub-{idx}"), v.clone()))
            .collect(),
        _ => return Ok(Vec::new()),
    };

    let mut hubs = Vec::new();
    for (source_id, val) in entries {
        let Ok(src) = serde_json::from_value::<T3UsageLimitSource>(val) else {
            continue;
        };
        if src.enabled == Some(false) {
            continue;
        }
        let is_cliproxy = src
            .kind
            .as_deref()
            .map(|k| k.trim().to_ascii_lowercase())
            .is_some_and(|k| k == "cliproxy" || k == "cliproxyapi");
        if !is_cliproxy {
            continue;
        }
        let Some(url) = src
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            continue;
        };

        let management_key = src
            .management_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !is_masked_placeholder(k))
            .map(str::to_string);

        let label = src
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&source_id)
            .to_string();

        hubs.push(CliproxyHubConfig {
            label,
            url,
            management_key_env: src
                .management_key_env
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            management_key,
            api_version: src
                .api_version
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "auto".to_string()),
            enabled: true,
        });
    }

    Ok(hubs)
}

fn management_prefixes(api_version: &str) -> &'static [&'static str] {
    match api_version.trim().to_ascii_lowercase().as_str() {
        "v8" => &["/v8/management"],
        "v0" => &["/v0/management"],
        _ => &["/v0/management", "/v8/management"],
    }
}

fn normalize_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.') {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "acct".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuotaEngine;
    use crate::config::{
        AntigravityQuotaConfig, ClaudeQuotaConfig, CodexQuotaConfig, QuotaConfig, ZaiQuotaConfig,
    };
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_router_server<F>(
        expected_requests: usize,
        handler: F,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>)
    where
        F: Fn(&str, &str) -> (&'static str, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);

        let handle = tokio::spawn(async move {
            let mut recorded = Vec::new();
            let mut handled = 0usize;
            while handled < expected_requests {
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
                        let hdr_str = String::from_utf8_lossy(&raw[..end]);
                        for line in hdr_str.lines() {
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

                let raw_req = String::from_utf8_lossy(&raw).to_string();
                let first_line = raw_req.lines().next().unwrap_or_default().to_string();
                let body = header_end
                    .map(|end| {
                        String::from_utf8_lossy(&raw[end..raw.len().min(end + content_len)])
                            .to_string()
                    })
                    .unwrap_or_default();
                recorded.push(raw_req);

                let (status_line, resp_body) = handler(&first_line, &body);
                let reply = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
                handled += 1;
            }
            recorded
        });

        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn test_cliproxy_v0_multi_account_discovery_and_partial_account_failure() {
        let secret = "cpa_mgmt_secret_v0_9911";
        let (base_url, handle) = spawn_router_server(3, move |req_line, req_body| {
            if req_line.starts_with("GET /v0/management/auth-files ") {
                let files = r#"{
                  "files": [
                    {"auth_index": "0", "provider": "claude", "label": "team-alpha", "disabled": false},
                    {"auth_index": "1", "provider": "claude", "label": "team-beta", "unavailable": true, "status": "cooldown", "next_retry_after": "2026-12-11T10:00:00Z"},
                    {"auth_index": "2", "provider": "claude", "label": "disabled-acct", "disabled": true}
                  ]
                }"#.to_string();
                return ("200 OK", files);
            }

            if req_line.starts_with("POST /v0/management/api-call ") {
                let v: Value = serde_json::from_str(req_body).unwrap();
                let idx = v["authIndex"].as_str().unwrap_or_default();
                if idx == "0" {
                    let inner = serde_json::to_string(&json!({
                        "five_hour": {"utilization": 22.0, "resets_at": "2026-12-11T11:00:00Z"},
                        "seven_day": {"utilization": 40.0, "resets_at": "2026-12-16T11:00:00Z"},
                        "seven_day_sonnet": {"utilization": 5.0, "resets_at": "2026-12-16T12:00:00Z"}
                    }))
                    .unwrap();
                    return (
                        "200 OK",
                        json!({"status_code": 200, "body": inner}).to_string(),
                    );
                }
                if idx == "1" {
                    return (
                        "200 OK",
                        json!({
                            "status_code": 500,
                            "body": format!("upstream error Bearer cpa_mgmt_secret_v0_9911")
                        })
                        .to_string(),
                    );
                }
            }

            ("404 Not Found", r#"{"error":"not found"}"#.to_string())
        })
        .await;

        let cache_dir = TempDir::new().unwrap();
        let cfg = CliproxyQuotaConfig {
            enabled: true,
            hubs: vec![CliproxyHubConfig {
                label: "Hub-Proxy".to_string(),
                url: base_url,
                management_key: Some(secret.to_string()),
                api_version: "v0".to_string(),
                enabled: true,
                management_key_env: None,
            }],
            import_t3_settings: false,
            t3_settings_path: None,
            timeout_secs: 5,
        };

        let provider = CliproxyQuotaProvider::with_env_lookup(cfg.clone(), |_| None);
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
                zai: ZaiQuotaConfig {
                    enabled: false,
                    ..Default::default()
                },
                cliproxy: cfg,
                claude: ClaudeQuotaConfig {
                    enabled: false,
                    ..Default::default()
                },
                ..Default::default()
            },
            vec![Box::new(provider)],
        );

        let snapshot = engine
            .collect(Some(QuotaProviderKind::Cliproxy), true)
            .await
            .unwrap();

        // Healthy account 0 still produces 3 buckets even though account 1 failed
        assert_eq!(snapshot.buckets.len(), 3);
        assert!(snapshot.buckets.iter().all(|b| b.provider == "cliproxy"));
        assert!(
            snapshot
                .buckets
                .iter()
                .all(|b| b.upstream_provider == Some(QuotaProviderKind::Claude))
        );
        assert!(
            snapshot
                .buckets
                .iter()
                .all(|b| b.source == "cliproxy_management_v0")
        );
        assert!(
            snapshot
                .buckets
                .iter()
                .any(|b| b.id == "cliproxy:hub-proxy:team-alpha:5h")
        );

        assert_eq!(snapshot.provider_errors.len(), 1);
        assert!(snapshot.provider_errors[0].message.contains("team-beta"));
        assert!(snapshot.provider_errors[0].message.contains("cooldown"));
        assert!(snapshot.provider_errors[0].message.contains("[REDACTED]"));

        let json_out = serde_json::to_string(&snapshot).unwrap();
        assert!(!json_out.contains(secret));

        let reqs = handle.await.unwrap();
        assert_eq!(reqs.len(), 3);
    }

    #[tokio::test]
    async fn test_cliproxy_v8_fallback_and_multi_hub_isolation() {
        let secret1 = "hub1_v8_secret_abc";
        let secret2 = "hub2_fail_secret_xyz";

        // Hub 1 uses auto mode: returns 404 on /v0/management/auth-files, then serves /v8/management/*
        let (hub1_url, handle1) = spawn_router_server(3, move |req_line, _req_body| {
            if req_line.starts_with("GET /v0/management/auth-files ") {
                return ("404 Not Found", r#"{"error":"v0 disabled"}"#.to_string());
            }
            if req_line.starts_with("GET /v8/management/auth-files ") {
                return (
                    "200 OK",
                    r#"{"data":[{"authIndex":7,"provider":"codex","label":"codex-pool"}]}"#
                        .to_string(),
                );
            }
            if req_line.starts_with("POST /v8/management/api-call ") {
                let inner = serde_json::to_string(&json!({
                    "plan_type": "team",
                    "rate_limit": {
                        "primary_window": {
                            "used_percent": 25.0,
                            "limit_window_seconds": 18000,
                            "reset_at": Utc::now().timestamp() + 3600
                        }
                    }
                }))
                .unwrap();
                return (
                    "200 OK",
                    json!({"statusCode": 200, "body": inner}).to_string(),
                );
            }
            ("404 Not Found", "{}".to_string())
        })
        .await;

        // Hub 2 fails with 401 echoing its secret
        let (hub2_url, handle2) = spawn_router_server(1, move |_req_line, _body| {
            (
                "401 Unauthorized",
                r#"{"error":"bad key hub2_fail_secret_xyz"}"#.to_string(),
            )
        })
        .await;

        let cfg = CliproxyQuotaConfig {
            enabled: true,
            hubs: vec![
                CliproxyHubConfig {
                    label: "Hub-One".to_string(),
                    url: hub1_url,
                    management_key: Some(secret1.to_string()),
                    api_version: "auto".to_string(),
                    enabled: true,
                    management_key_env: None,
                },
                CliproxyHubConfig {
                    label: "Hub-Two".to_string(),
                    url: hub2_url,
                    management_key: Some(secret2.to_string()),
                    api_version: "v0".to_string(),
                    enabled: true,
                    management_key_env: None,
                },
            ],
            import_t3_settings: false,
            t3_settings_path: None,
            timeout_secs: 5,
        };

        let provider = CliproxyQuotaProvider::with_env_lookup(cfg, |_| None);
        let outcome = provider.fetch_with_errors().await;

        assert_eq!(outcome.buckets.len(), 1);
        assert_eq!(outcome.buckets[0].id, "cliproxy:hub-one:codex-pool:5h");
        assert_eq!(outcome.buckets[0].source, "cliproxy_management_v8");
        assert_eq!(
            outcome.buckets[0].upstream_provider,
            Some(QuotaProviderKind::Codex)
        );
        assert_eq!(outcome.buckets[0].plan_type.as_deref(), Some("team"));

        assert_eq!(outcome.errors.len(), 1);
        assert!(outcome.errors[0].message.contains("Hub-Two"));
        assert!(outcome.errors[0].message.contains("[REDACTED]"));
        assert!(!outcome.errors[0].message.contains(secret2));

        let _ = handle1.await.unwrap();
        let _ = handle2.await.unwrap();
    }

    #[tokio::test]
    async fn test_t3_settings_opt_in_readonly_import_and_masked_key() {
        let dir = TempDir::new().unwrap();
        let settings_path = dir.path().join("settings.json");

        let plain_secret = "t3_plaintext_key_12345";
        let (mock_url, handle) = spawn_router_server(2, move |req_line, _| {
            if req_line.starts_with("GET /v0/management/auth-files ") {
                return (
                    "200 OK",
                    r#"{"files":[{"auth_index":"0","provider":"claude","label":"imported"}]}"#
                        .to_string(),
                );
            }
            if req_line.starts_with("POST /v0/management/api-call ") {
                let inner = serde_json::to_string(&json!({
                    "five_hour": {"utilization": 10.0, "resets_at": "2026-12-11T12:00:00Z"}
                }))
                .unwrap();
                return (
                    "200 OK",
                    json!({"status_code": 200, "body": inner}).to_string(),
                );
            }
            ("404 Not Found", "{}".to_string())
        })
        .await;

        let original_json = json!({
            "usageLimitSources": {
                "plain-hub": {
                    "kind": "cliproxy",
                    "label": "Hub-Plain",
                    "url": mock_url,
                    "managementKey": plain_secret,
                    "enabled": true
                },
                "masked-hub": {
                    "kind": "cliproxy",
                    "label": "Hub-Masked",
                    "url": "https://hub.example.ts.net:8317/",
                    "managementKey": "••••••",
                    "enabled": true
                },
                "disabled-hub": {
                    "kind": "cliproxy",
                    "label": "Hub-Disabled",
                    "url": "https://disabled.example:8317",
                    "managementKey": "unused",
                    "enabled": false
                }
            }
        })
        .to_string();
        std::fs::write(&settings_path, &original_json).unwrap();

        // Opt-out (default): T3 file ignored completely -> no buckets, no errors
        let opt_out = CliproxyQuotaProvider::with_env_lookup(
            CliproxyQuotaConfig {
                import_t3_settings: false,
                t3_settings_path: Some(settings_path.clone()),
                ..Default::default()
            },
            |_| None,
        );
        let out_disabled = opt_out.fetch_with_errors().await;
        assert!(out_disabled.buckets.is_empty());
        assert!(out_disabled.errors.is_empty());

        // Opt-in: imports plain-hub + masked-hub, ignores disabled-hub, never mutates settings.json
        let opt_in = CliproxyQuotaProvider::with_env_lookup(
            CliproxyQuotaConfig {
                import_t3_settings: true,
                t3_settings_path: Some(settings_path.clone()),
                timeout_secs: 5,
                ..Default::default()
            },
            |_| None,
        );
        let out_enabled = opt_in.fetch_with_errors().await;
        assert_eq!(out_enabled.buckets.len(), 1);
        assert_eq!(out_enabled.buckets[0].id, "cliproxy:hub-plain:imported:5h");
        assert_eq!(out_enabled.errors.len(), 1);
        assert!(out_enabled.errors[0].message.contains("Hub-Masked"));
        assert!(!out_enabled.errors[0].retryable);
        assert!(!out_enabled.errors[0].message.contains("••••••"));

        // Verify byte-for-byte immutability of T3 settings.json
        let after = std::fs::read_to_string(&settings_path).unwrap();
        assert_eq!(after, original_json);

        let reqs = handle.await.unwrap();
        assert_eq!(reqs.len(), 2);
    }
}
