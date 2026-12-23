//! Account identity: stable non-secret keys, per-account config, cross-provider dedupe.
//!
//! Raw org ids, account ids, and emails never leave the provider that read them: only a
//! truncated SHA-256 (`org:<12 hex>` / `acct:<12 hex>`) is stored on buckets. The hash
//! covers the upstream service too, so two services that happen to share an id never
//! share a key.

use crate::types::{QuotaBucket, QuotaProviderKind};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

/// Longest configured account `name`, in characters.
const MAX_NAME_CHARS: usize = 64;

/// Largest `order` magnitude: JavaScript consumers (Herdr) read it as a double, which holds
/// integers exactly only up to 2^53 - 1.
const MAX_SAFE_ORDER: i64 = (1 << 53) - 1;

/// Per-account display/visibility overrides (`[quota.accounts."<key>"]`).
///
/// The map key is either an `account_key` (`org:0123456789ab`, preferred: survives
/// re-login) or `"<provider>:<account>"` (e.g. `omp:anthropic-98`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccountConfig {
    pub name: Option<String>,
    /// Compact badge text, 1-3 characters.
    pub short: Option<String>,
    /// Lower sorts first.
    pub order: Option<i64>,
    pub hidden: bool,
}

impl AccountConfig {
    /// Validate one entry, returning a user-facing message on error.
    pub fn validate(&self, key: &str) -> Result<(), String> {
        if let Some(short) = &self.short {
            let n = short.chars().count();
            if !(1..=3).contains(&n) {
                return Err(format!(
                    "quota.accounts.\"{key}\".short must be 1-3 characters, got {n}"
                ));
            }
            if short.chars().any(char::is_control) {
                return Err(format!(
                    "quota.accounts.\"{key}\".short must not contain control characters"
                ));
            }
        }
        if let Some(name) = &self.name {
            if name.trim().is_empty() {
                return Err(format!("quota.accounts.\"{key}\".name must not be empty"));
            }
            let n = name.trim().chars().count();
            if n > MAX_NAME_CHARS {
                return Err(format!(
                    "quota.accounts.\"{key}\".name must be at most {MAX_NAME_CHARS} characters, got {n}"
                ));
            }
            if name.chars().any(char::is_control) {
                return Err(format!(
                    "quota.accounts.\"{key}\".name must not contain control characters"
                ));
            }
        }
        if let Some(order) = self.order
            && !(-MAX_SAFE_ORDER..=MAX_SAFE_ORDER).contains(&order)
        {
            return Err(format!(
                "quota.accounts.\"{key}\".order must be between -{MAX_SAFE_ORDER} and {MAX_SAFE_ORDER}"
            ));
        }
        Ok(())
    }
}

fn hash12(parts: &[&str]) -> String {
    let digest = Sha256::digest(parts.join("|").as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

fn normalized_email(email: Option<&str>) -> Option<String> {
    email
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
}

/// `org:` + first 12 hex of sha256(`service|org id|lowercase email`). `None` unless all
/// three are present.
///
/// `service` is the upstream service (`anthropic` for Claude). The email is required: it
/// tells two members of one organization apart, and each member has their own quota. An
/// org id alone would merge them.
pub fn account_key_from_org(service: &str, org_id: &str, email: Option<&str>) -> Option<String> {
    let (service, org_id) = (service.trim().to_lowercase(), org_id.trim());
    let email = normalized_email(email)?;
    (!service.is_empty() && !org_id.is_empty())
        .then(|| format!("org:{}", hash12(&[service.as_str(), org_id, &email])))
}

/// `acct:` + first 12 hex of sha256(`service|account_id|lowercase email`). Needs all three.
pub fn account_key_from_account(service: &str, account_id: &str, email: &str) -> Option<String> {
    let (service, account_id) = (service.trim().to_lowercase(), account_id.trim());
    let email = normalized_email(Some(email))?;
    (!service.is_empty() && !account_id.is_empty())
        .then(|| format!("acct:{}", hash12(&[service.as_str(), account_id, &email])))
}

fn lookup<'a>(
    accounts: &'a BTreeMap<String, AccountConfig>,
    key: Option<&str>,
    provider: &str,
    account: &str,
) -> Option<&'a AccountConfig> {
    key.and_then(|k| accounts.get(k))
        .or_else(|| accounts.get(&format!("{provider}:{account}")))
}

/// Buckets kept for display, and the readings withheld from it.
#[derive(Debug, Default)]
pub struct ResolvedAccounts {
    pub buckets: Vec<QuotaBucket>,
    /// Readings of hidden accounts, and duplicates another provider's row replaced. Cached
    /// beside the snapshot, so a later single-provider read, one with OMP turned off, or one
    /// after the user un-hides an account can still show them.
    pub withheld: Vec<QuotaBucket>,
}

/// Apply per-account config, then drop duplicate windows reported for one account by
/// several providers.
///
/// Hidden accounts go first, so a hidden row never stands in for a visible one. Among rows
/// with the same `account_key`, window, and group, the winner is a reading whose reset is
/// known and still ahead of `now`, then one with no known reset, then one whose window
/// already reset; then `omp` over other providers; then the first seen. Only rows from a
/// provider other than the winner's are dropped. Names, badges, and order always come from
/// config, so removing an entry clears them.
pub fn resolve_accounts(
    buckets: Vec<QuotaBucket>,
    accounts: &BTreeMap<String, AccountConfig>,
    now: DateTime<Utc>,
) -> ResolvedAccounts {
    let mut out = ResolvedAccounts::default();
    let mut visible = Vec::with_capacity(buckets.len());
    for mut b in buckets {
        let cfg = lookup(accounts, b.account_key.as_deref(), &b.provider, &b.account);
        b.account_name = cfg
            .and_then(|c| c.name.as_deref())
            .map(|n| n.trim().to_string());
        b.account_short = cfg.and_then(|c| c.short.clone());
        b.account_order = cfg.and_then(|c| c.order);
        if cfg.is_some_and(|c| c.hidden) {
            out.withheld.push(b);
        } else {
            visible.push(b);
        }
    }

    let omp = QuotaProviderKind::Omp.as_str();
    let rank = |b: &QuotaBucket| {
        let freshness = match b.resets_at {
            Some(reset) if reset > now => 2,
            None => 1,
            Some(_) => 0,
        };
        (freshness, b.provider == omp)
    };
    // Window identity -> index of the best row so far (first seen wins ties).
    let mut best: HashMap<(&str, &str, Option<&str>), usize> = HashMap::new();
    for (i, b) in visible.iter().enumerate() {
        let Some(key) = b.account_key.as_deref() else {
            continue;
        };
        let window = (key, b.window_label.as_str(), b.group.as_deref());
        match best.get(&window) {
            Some(&j) if rank(&visible[j]) >= rank(b) => {}
            _ => {
                best.insert(window, i);
            }
        }
    }
    let is_duplicate: Vec<bool> = visible
        .iter()
        .map(|b| {
            b.account_key
                .as_deref()
                .and_then(|key| best.get(&(key, b.window_label.as_str(), b.group.as_deref())))
                .is_some_and(|&i| visible[i].provider != b.provider)
        })
        .collect();

    // The account's extra-usage balance rides on whichever row reported it; keep it on
    // the row that stands for the window when its twin is withheld.
    let mut credits: Vec<Option<f64>> = visible.iter().map(|b| b.credits_balance).collect();
    for (b, &duplicate) in visible.iter().zip(&is_duplicate) {
        if !duplicate || b.credits_balance.is_none() {
            continue;
        }
        let window = (
            b.account_key.as_deref().unwrap_or_default(),
            b.window_label.as_str(),
            b.group.as_deref(),
        );
        if let Some(&i) = best.get(&window)
            && credits[i].is_none()
        {
            credits[i] = b.credits_balance;
        }
    }
    let visible: Vec<QuotaBucket> = visible
        .into_iter()
        .zip(credits)
        .map(|(mut b, balance)| {
            b.credits_balance = balance;
            b
        })
        .collect();

    for (b, duplicate) in visible.into_iter().zip(is_duplicate) {
        if duplicate {
            out.withheld.push(b);
        } else {
            out.buckets.push(b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{PacingMetrics, PacingState, SuggestedAction};

    pub(crate) fn bucket(provider: &str, account: &str, key: Option<&str>) -> QuotaBucket {
        QuotaBucket {
            id: format!("{provider}:{account}:5h"),
            provider: provider.into(),
            account: account.into(),
            group: None,
            window_label: "5h".into(),
            window_minutes: Some(300),
            used_pct: 10.0,
            remaining_pct: 90.0,
            resets_at: None,
            resets_in_secs: None,
            credits_balance: None,
            plan_type: None,
            account_name: None,
            account_short: None,
            account_order: None,
            upstream_provider: None,
            account_key: key.map(str::to_string),
            reset_credits: None,
            source: "t".into(),
            fetched_at: Utc::now(),
            pacing: PacingMetrics {
                time_elapsed_pct: None,
                time_remaining_pct: None,
                surplus_pct: None,
                burn_multiplier_needed: None,
                state: PacingState::OnPace,
                recommendation: String::new(),
                suggested_action: SuggestedAction::Maintain,
            },
        }
    }

    fn cfg(toml_body: &str) -> BTreeMap<String, AccountConfig> {
        toml::from_str(toml_body).unwrap()
    }

    fn now() -> DateTime<Utc> {
        Utc::now()
    }

    #[test]
    fn key_hash_hides_raw_ids() {
        let org = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let k = account_key_from_org("anthropic", org, Some("me@x.io")).unwrap();
        assert_eq!(k.len(), "org:".len() + 12);
        assert!(!k.contains(&org[..8]));
        let a = account_key_from_account("anthropic", "acct-secret-id", "Me@Example.com").unwrap();
        assert!(a.starts_with("acct:") && a.len() == 17);
        assert!(!a.contains("secret") && !a.contains("example"));
        assert_eq!(
            a,
            account_key_from_account("anthropic", "acct-secret-id", "me@example.com").unwrap()
        );
        assert!(account_key_from_account("anthropic", "x", "").is_none());
        assert!(account_key_from_org("anthropic", "  ", Some("me@x.io")).is_none());
        assert!(account_key_from_org("", org, Some("me@x.io")).is_none());
        // An org id alone would merge every member of the organization.
        assert!(account_key_from_org("anthropic", org, None).is_none());
        assert!(account_key_from_org("anthropic", org, Some(" ")).is_none());
    }

    #[test]
    fn keys_are_scoped_to_service_and_member() {
        let org = "org-1";
        let claude = account_key_from_org("anthropic", org, Some("Me@x.io"));
        assert_eq!(
            claude,
            account_key_from_org("Anthropic", org, Some(" me@x.io "))
        );
        // Another service reporting the same id is a different account.
        assert_ne!(
            claude,
            account_key_from_org("openai-codex", org, Some("me@x.io"))
        );
        // Another member of the same organization has their own quota.
        assert_ne!(
            claude,
            account_key_from_org("anthropic", org, Some("you@x.io"))
        );
    }

    #[test]
    fn dedupe_keeps_omp_only_for_same_key_and_window() {
        let k = Some("org:aaaaaaaaaaaa");
        let mut other_window = bucket("claude", "default", k);
        other_window.window_label = "7d".into();
        let out = resolve_accounts(
            vec![
                bucket("claude", "default", k),
                bucket("omp", "anthropic-98", k),
                other_window,
                bucket("claude", "other", None),
                bucket("claude", "diff", Some("org:bbbbbbbbbbbb")),
            ],
            &BTreeMap::new(),
            now(),
        );
        let ids: Vec<_> = out.buckets.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "omp:anthropic-98:5h",
                "claude:default:5h", // the 7d claude window has no omp twin
                "claude:other:5h",
                "claude:diff:5h"
            ]
        );
        assert_eq!(out.buckets[1].window_label, "7d");
        let dup: Vec<_> = out.withheld.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(dup, ["claude:default:5h"]);
        assert_eq!(out.withheld[0].window_label, "5h");
    }

    #[test]
    fn current_reading_beats_an_omp_row_whose_window_already_reset() {
        let k = Some("org:aaaaaaaaaaaa");
        let now = now();
        let mut stale_omp = bucket("omp", "anthropic-98", k);
        stale_omp.resets_at = Some(now - chrono::Duration::minutes(5));
        let mut live_claude = bucket("claude", "default", k);
        live_claude.resets_at = Some(now + chrono::Duration::hours(2));
        let out = resolve_accounts(vec![stale_omp, live_claude], &BTreeMap::new(), now);
        assert_eq!(out.buckets.len(), 1);
        assert_eq!(out.buckets[0].provider, "claude");
        assert_eq!(out.withheld[0].provider, "omp");
    }

    #[test]
    fn withheld_twin_keeps_its_credit_balance_on_the_winner() {
        let now = Utc::now();
        let mut native = bucket("claude", "default", Some("org:k"));
        native.resets_at = Some(now - chrono::Duration::minutes(1));
        native.credits_balance = Some(87.75);
        let mut omp = bucket("omp", "anthropic-1", Some("org:k"));
        omp.resets_at = Some(now + chrono::Duration::minutes(30));
        let out = resolve_accounts(vec![native, omp], &BTreeMap::new(), now);
        assert_eq!(out.buckets.len(), 1);
        assert_eq!(out.buckets[0].provider, "omp");
        assert_eq!(out.buckets[0].credits_balance, Some(87.75));
        assert_eq!(out.withheld.len(), 1);
    }

    #[test]
    fn hidden_row_does_not_stand_in_for_a_visible_one() {
        let k = Some("org:aaaaaaaaaaaa");
        let accounts = cfg("[\"omp:anthropic-98\"]\nhidden = true\n");
        let out = resolve_accounts(
            vec![
                bucket("claude", "default", k),
                bucket("omp", "anthropic-98", k),
            ],
            &accounts,
            now(),
        );
        let ids: Vec<_> = out.buckets.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["claude:default:5h"]);
        // Kept aside, so un-hiding the account brings it back from the cache.
        let withheld: Vec<_> = out.withheld.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(withheld, ["omp:anthropic-98:5h"]);
    }

    #[test]
    fn known_future_reset_beats_an_unknown_one() {
        let k = Some("org:aaaaaaaaaaaa");
        let now = now();
        let mut live_claude = bucket("claude", "default", k);
        live_claude.resets_at = Some(now + chrono::Duration::hours(2));
        let out = resolve_accounts(
            vec![bucket("omp", "anthropic-98", k), live_claude],
            &BTreeMap::new(),
            now,
        );
        assert_eq!(out.buckets.len(), 1);
        assert_eq!(out.buckets[0].provider, "claude");
    }

    #[test]
    fn config_by_key_and_by_provider_account() {
        let accounts = cfg(r#"
["org:aaaaaaaaaaaa"]
name = "Work 1"
short = "1"
order = 2
["omp:anthropic-99"]
hidden = true
"#);
        let mut stale = bucket("omp", "anthropic-98", Some("org:aaaaaaaaaaaa"));
        stale.account_name = Some("old".into());
        let mut unconfigured = bucket("omp", "anthropic-97", Some("org:cccccccccccc"));
        unconfigured.account_short = Some("X".into());
        unconfigured.account_order = Some(9);
        let out = resolve_accounts(
            vec![
                stale,
                bucket("omp", "anthropic-99", Some("org:bbbbbbbbbbbb")),
                unconfigured,
            ],
            &accounts,
            now(),
        )
        .buckets;
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].account_name.as_deref(), Some("Work 1"));
        assert_eq!(out[0].account_short.as_deref(), Some("1"));
        assert_eq!(out[0].account_order, Some(2));
        // A cached row whose config entry is gone loses its old badge and order.
        assert_eq!(out[1].account_short, None);
        assert_eq!(out[1].account_order, None);
    }

    #[test]
    fn validate_bounds_names_and_orders() {
        let ok = AccountConfig {
            name: Some("Work".into()),
            short: Some("W".into()),
            order: Some(MAX_SAFE_ORDER),
            hidden: false,
        };
        assert!(ok.validate("k").is_ok());
        let unsafe_order = AccountConfig {
            order: Some(MAX_SAFE_ORDER + 1),
            ..Default::default()
        };
        assert!(unsafe_order.validate("k").unwrap_err().contains("order"));
        let long = AccountConfig {
            name: Some("x".repeat(MAX_NAME_CHARS + 1)),
            ..Default::default()
        };
        assert!(long.validate("k").unwrap_err().contains("at most"));
        let control = AccountConfig {
            name: Some("a\u{1b}[31m".into()),
            ..Default::default()
        };
        assert!(control.validate("k").unwrap_err().contains("control"));
    }

    #[test]
    fn unknown_field_is_rejected() {
        let err = toml::from_str::<BTreeMap<String, AccountConfig>>("[\"a\"]\nnmae = \"x\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("nmae"), "{err}");
    }
}
