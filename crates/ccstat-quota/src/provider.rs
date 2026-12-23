//! Quota provider trait and raw provider response model.

use crate::types::{ProviderQuotaError, QuotaProviderKind, ResetCredits};
use async_trait::async_trait;
use chrono::{DateTime, Utc};

/// Raw un-paced quota window returned by an individual [`QuotaProvider`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RawQuotaBucket {
    pub id: String,
    pub provider: String,
    pub account: String,
    pub group: Option<String>,
    pub window_label: String,
    pub window_minutes: Option<u64>,
    pub used_pct: f64,
    pub resets_at: Option<DateTime<Utc>>,
    pub credits_balance: Option<f64>,
    pub plan_type: Option<String>,
    /// Service behind a proxy source, when the adapter can identify it.
    #[serde(default)]
    pub upstream_provider: Option<QuotaProviderKind>,
    /// Stable non-secret account identity (see [`crate::account`]).
    #[serde(default)]
    pub account_key: Option<String>,
    /// Saved rate-limit resets for the account (OMP logins only).
    #[serde(default)]
    pub reset_credits: Option<ResetCredits>,
    pub source: String,
    pub observed_at: DateTime<Utc>,
}

/// Outcome of polling a single [`QuotaProvider`], supporting partial-failure isolation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProviderFetchOutcome {
    pub buckets: Vec<RawQuotaBucket>,
    pub errors: Vec<ProviderQuotaError>,
}

/// Asynchronous quota source adapter.
#[async_trait]
pub trait QuotaProvider: Send + Sync {
    /// Identify which provider kind this adapter supplies.
    fn kind(&self) -> QuotaProviderKind;

    /// Collect all current quota windows from this source.
    async fn fetch(&self) -> std::result::Result<Vec<RawQuotaBucket>, ProviderQuotaError>;

    /// Collect buckets along with isolated per-hub or per-account errors.
    ///
    /// Providers managing multiple hubs or upstream accounts can override this
    /// so healthy accounts remain visible when a peer fails.
    async fn fetch_with_errors(&self) -> ProviderFetchOutcome {
        match self.fetch().await {
            Ok(buckets) => ProviderFetchOutcome {
                buckets,
                errors: Vec::new(),
            },
            Err(err) => ProviderFetchOutcome {
                buckets: Vec::new(),
                errors: vec![err],
            },
        }
    }
}
