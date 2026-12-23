//! Normalized quota, pacing, and alert domain types.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Current JSON schema version for [`QuotaSnapshot`].
pub const QUOTA_SCHEMA_VERSION: u32 = 1;

/// Supported live quota provider sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuotaProviderKind {
    Codex,
    Antigravity,
    Zai,
    Cliproxy,
    Claude,
    Omp,
}

impl QuotaProviderKind {
    /// Canonical lowercase provider identifier.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Zai => "zai",
            Self::Cliproxy => "cliproxy",
            Self::Claude => "claude",
            Self::Omp => "omp",
        }
    }
}

impl fmt::Display for QuotaProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for QuotaProviderKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "codex" => Ok(Self::Codex),
            "antigravity" | "agy" | "gemini" => Ok(Self::Antigravity),
            "zai" | "z.ai" | "zhipu" => Ok(Self::Zai),
            "cliproxy" | "cliproxyapi" => Ok(Self::Cliproxy),
            "claude" => Ok(Self::Claude),
            "omp" | "oh-my-pi" => Ok(Self::Omp),
            other => Err(format!("unknown quota provider: {other}")),
        }
    }
}

/// Tokenmaxx pacing classification for a single quota window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacingState {
    PushHard,
    UpgradeTier,
    OnPace,
    Throttle,
    Exhausted,
    Blocked,
    Stale,
    Unknown,
}

impl PacingState {
    /// Human-readable lowercase label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::PushHard => "push_hard",
            Self::UpgradeTier => "upgrade_tier",
            Self::OnPace => "on_pace",
            Self::Throttle => "throttle",
            Self::Exhausted => "exhausted",
            Self::Blocked => "blocked",
            Self::Stale => "stale",
            Self::Unknown => "unknown",
        }
    }

    /// Compact uppercase tag for tables and statuslines.
    pub fn short_tag(&self) -> &'static str {
        match self {
            Self::PushHard => "PUSH!",
            Self::UpgradeTier => "UPGRADE",
            Self::OnPace => "OK",
            Self::Throttle => "THROTTLE",
            Self::Exhausted => "EMPTY",
            Self::Blocked => "BLOCKED",
            Self::Stale => "STALE",
            Self::Unknown => "?",
        }
    }

    /// Urgency rank used to prioritize statuslines and alerts (higher = more urgent).
    pub fn urgency_rank(&self) -> u8 {
        match self {
            Self::PushHard => 5,
            Self::Exhausted => 4,
            Self::Throttle => 3,
            Self::UpgradeTier => 2,
            Self::OnPace => 1,
            Self::Blocked | Self::Stale | Self::Unknown => 0,
        }
    }

    /// Whether this pacing state warrants emitting an alert.
    pub fn is_actionable(&self) -> bool {
        matches!(
            self,
            Self::PushHard | Self::UpgradeTier | Self::Throttle | Self::Exhausted
        )
    }
}

/// Recommended operational mode derived from quota pacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestedAction {
    PushFlagshipFast,
    UpgradeTier,
    Maintain,
    DowngradeTier,
    SwitchProvider,
}

impl SuggestedAction {
    /// Short human-readable action summary.
    pub fn label(&self) -> &'static str {
        match self {
            Self::PushFlagshipFast => "push flagship/fast",
            Self::UpgradeTier => "upgrade tier",
            Self::Maintain => "maintain",
            Self::DowngradeTier => "step down tier",
            Self::SwitchProvider => "switch provider",
        }
    }
}

/// Pacing and surplus metrics calculated for a quota window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PacingMetrics {
    pub time_elapsed_pct: Option<f64>,
    pub time_remaining_pct: Option<f64>,
    pub surplus_pct: Option<f64>,
    pub burn_multiplier_needed: Option<f64>,
    pub state: PacingState,
    pub recommendation: String,
    pub suggested_action: SuggestedAction,
}

/// Saved rate-limit resets ("reset credits") an OMP login holds, shared by every bucket of that account.
///
/// Informational only: nothing in ccstat ever spends a credit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResetCredits {
    /// Credits redeemable right now.
    pub usable: u32,
    /// Total saved credits, including ones not usable yet.
    pub saved: u32,
    /// Earliest expiry among the usable credits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    /// Window labels a reset clears, normalized to bucket `window_label` values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clears: Vec<String>,
}

/// Normalized quota bucket for a single provider, account/pool, and reset window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub id: String,
    pub provider: String,
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub window_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<u64>,
    pub used_pct: f64,
    pub remaining_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_in_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits_balance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    /// Service behind a proxy source, separate from the quota transport.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_provider: Option<QuotaProviderKind>,
    /// Display name for the account from config (`name`). Upstream org names are never
    /// copied here: they can carry an email (`me@x.io's Organization`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    /// Compact badge text from config (`short`, 1-3 chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_short: Option<String>,
    /// Sort order from config (`order`, lower first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_order: Option<i64>,
    /// Stable non-secret identity (`org:<12 hex>` / `acct:<12 hex>`) used for dedupe and config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    /// Saved rate-limit resets for the account (OMP logins only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCredits>,
    pub source: String,
    pub fetched_at: DateTime<Utc>,
    pub pacing: PacingMetrics,
}

impl QuotaBucket {
    pub fn is_weekly(&self) -> bool {
        self.window_minutes == Some(10_080) || self.window_label == "7d"
    }

    /// Whether this bucket is a local heuristic estimate (e.g. the direct Claude
    /// `claude:local:5h` block estimate) rather than a real provider quota read.
    ///
    /// Estimates are displayed with their pacing, but never raise tokenmaxx alerts.
    pub fn is_estimate(&self) -> bool {
        self.source.ends_with("_estimate") || self.group.as_deref() == Some("local-est")
    }
}

/// Actionable tokenmaxx alert generated from a quota bucket's pacing state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenmaxxAlert {
    pub alert_id: String,
    pub bucket_id: String,
    pub provider: String,
    pub account: String,
    pub window_label: String,
    pub state: PacingState,
    pub suggested_action: SuggestedAction,
    pub headline: String,
    pub detail: String,
    pub remaining_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
    pub emitted_at: DateTime<Utc>,
}

/// Isolated per-provider error captured without failing healthy providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderQuotaError {
    pub provider: String,
    pub message: String,
    pub retryable: bool,
}

/// Complete normalized quota report snapshot across providers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub schema_version: u32,
    pub generated_at: DateTime<Utc>,
    pub stale_after_secs: u64,
    #[serde(default)]
    pub from_cache: bool,
    pub buckets: Vec<QuotaBucket>,
    pub alerts: Vec<TokenmaxxAlert>,
    pub provider_errors: Vec<ProviderQuotaError>,
}

/// Format a window duration in minutes into a compact human label (`5h`, `7d`, `90m`).
pub fn format_window_label(window_minutes: u64) -> String {
    if window_minutes == 0 {
        return "0m".to_string();
    }
    if window_minutes.is_multiple_of(1440) {
        format!("{}d", window_minutes / 1440)
    } else if window_minutes.is_multiple_of(60) {
        format!("{}h", window_minutes / 60)
    } else {
        format!("{window_minutes}m")
    }
}

/// Format a duration in seconds into a compact countdown (`now`, `42m`, `4h 19m`, `6d 8h`).
pub fn format_duration_short(secs: i64) -> String {
    if secs <= 0 {
        return "now".to_string();
    }
    if secs < 3600 {
        let mins = secs / 60;
        return format!("{mins}m");
    }
    if secs < 86400 {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        return format!("{hours}h {mins}m");
    }
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    format!("{days}d {hours}h")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_window_label_formatting() {
        assert_eq!(format_window_label(300), "5h");
        assert_eq!(format_window_label(10080), "7d");
        assert_eq!(format_window_label(1440), "1d");
        assert_eq!(format_window_label(90), "90m");
        assert_eq!(format_window_label(0), "0m");
    }

    #[test]
    fn test_duration_short_formatting() {
        assert_eq!(format_duration_short(-5), "now");
        assert_eq!(format_duration_short(0), "now");
        assert_eq!(format_duration_short(45 * 60), "45m");
        assert_eq!(format_duration_short(4 * 3600 + 19 * 60), "4h 19m");
        assert_eq!(format_duration_short(6 * 86400 + 8 * 3600), "6d 8h");
    }

    #[test]
    fn test_provider_kind_parsing() {
        assert_eq!(
            "codex".parse::<QuotaProviderKind>().unwrap(),
            QuotaProviderKind::Codex
        );
        assert_eq!(
            "AGY".parse::<QuotaProviderKind>().unwrap(),
            QuotaProviderKind::Antigravity
        );
        assert_eq!(
            "z.ai".parse::<QuotaProviderKind>().unwrap(),
            QuotaProviderKind::Zai
        );
        assert_eq!(
            "cliproxyapi".parse::<QuotaProviderKind>().unwrap(),
            QuotaProviderKind::Cliproxy
        );
        assert_eq!(
            "OMP".parse::<QuotaProviderKind>().unwrap(),
            QuotaProviderKind::Omp
        );
        assert!("invalid".parse::<QuotaProviderKind>().is_err());
    }
}
