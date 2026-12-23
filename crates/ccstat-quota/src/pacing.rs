//! Deterministic tokenmaxx pacing and alert generation engine.

use crate::types::{
    PacingMetrics, PacingState, QuotaBucket, SuggestedAction, TokenmaxxAlert, format_duration_short,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// Configurable threshold constants for tokenmaxx pacing classification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PacingThresholds {
    pub exhausted_remaining_pct: f64,
    pub throttle_used_pct: f64,
    pub throttle_min_time_remaining_pct: f64,
    pub push_hard_max_time_remaining_pct: f64,
    pub push_hard_min_remaining_pct: f64,
    pub push_hard_min_elapsed_pct: f64,
    pub push_hard_min_burn_multiplier: f64,
    pub push_hard_burn_min_remaining_pct: f64,
    pub upgrade_min_surplus_pct: f64,
    pub upgrade_min_elapsed_pct: f64,
    pub upgrade_min_remaining_pct: f64,
}

impl Default for PacingThresholds {
    fn default() -> Self {
        Self {
            exhausted_remaining_pct: 2.0,
            throttle_used_pct: 85.0,
            throttle_min_time_remaining_pct: 25.0,
            push_hard_max_time_remaining_pct: 25.0,
            push_hard_min_remaining_pct: 40.0,
            push_hard_min_elapsed_pct: 50.0,
            push_hard_min_burn_multiplier: 2.0,
            push_hard_burn_min_remaining_pct: 30.0,
            upgrade_min_surplus_pct: 20.0,
            upgrade_min_elapsed_pct: 30.0,
            upgrade_min_remaining_pct: 35.0,
        }
    }
}

/// Compute tokenmaxx pacing metrics for a single quota window at `now`.
pub fn compute_pacing(
    used_pct: f64,
    window_minutes: Option<u64>,
    resets_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    provider: &str,
    window_label: &str,
    thresholds: &PacingThresholds,
) -> PacingMetrics {
    let used_pct = used_pct.clamp(0.0, 100.0);
    let remaining_pct = (100.0 - used_pct).clamp(0.0, 100.0);

    if let Some(reset) = resets_at
        && now >= reset
    {
        return PacingMetrics {
            time_elapsed_pct: Some(100.0),
            time_remaining_pct: Some(0.0),
            surplus_pct: None,
            burn_multiplier_needed: None,
            state: PacingState::Stale,
            suggested_action: SuggestedAction::Maintain,
            recommendation: format!(
                "{provider} {window_label} reset timestamp has passed; waiting for fresh telemetry"
            ),
        };
    }

    // Checked conversions: a provider-reported window too large for chrono (or one that would
    // start before the representable date range) is treated as an unknown window, never a panic.
    let timing = window_minutes
        .filter(|&m| m > 0)
        .zip(resets_at)
        .and_then(|(mins, reset)| {
            let duration = i64::try_from(mins).ok().and_then(Duration::try_minutes)?;
            let start = reset.checked_sub_signed(duration)?;
            Some((duration, reset, start))
        });
    let Some((win_duration, reset, window_start)) = timing else {
        return if remaining_pct <= thresholds.exhausted_remaining_pct {
            PacingMetrics {
                time_elapsed_pct: None,
                time_remaining_pct: None,
                surplus_pct: None,
                burn_multiplier_needed: None,
                state: PacingState::Exhausted,
                suggested_action: SuggestedAction::SwitchProvider,
                recommendation: format!(
                    "{provider} {window_label} exhausted ({remaining_pct:.0}% left); switch providers"
                ),
            }
        } else {
            PacingMetrics {
                time_elapsed_pct: None,
                time_remaining_pct: None,
                surplus_pct: None,
                burn_multiplier_needed: None,
                state: PacingState::Unknown,
                suggested_action: SuggestedAction::Maintain,
                recommendation: format!(
                    "{provider} {window_label} has {remaining_pct:.0}% left (window reset unknown)"
                ),
            }
        };
    };

    let total_secs = win_duration.num_seconds().max(1) as f64;
    let elapsed_secs = (now - window_start).num_seconds() as f64;
    let time_elapsed_pct = (elapsed_secs / total_secs * 100.0).clamp(0.0, 100.0);
    let time_remaining_pct = (100.0 - time_elapsed_pct).clamp(0.0, 100.0);
    let surplus_pct = time_elapsed_pct - used_pct;
    let burn_multiplier_needed = remaining_pct / time_remaining_pct.max(1.0);
    let resets_in = format_duration_short((reset - now).num_seconds());

    let (state, suggested_action, recommendation) = if remaining_pct
        <= thresholds.exhausted_remaining_pct
    {
        (
            PacingState::Exhausted,
            SuggestedAction::SwitchProvider,
            format!(
                "{provider} {window_label} exhausted ({remaining_pct:.0}% left, resets in {resets_in}); switch provider"
            ),
        )
    } else if used_pct >= thresholds.throttle_used_pct
        && time_remaining_pct >= thresholds.throttle_min_time_remaining_pct
    {
        (
            PacingState::Throttle,
            SuggestedAction::DowngradeTier,
            format!(
                "{provider} {window_label} {used_pct:.0}% used with {resets_in} left; step down to mid/big tier"
            ),
        )
    } else if (time_remaining_pct <= thresholds.push_hard_max_time_remaining_pct
        && remaining_pct >= thresholds.push_hard_min_remaining_pct)
        || (time_elapsed_pct >= thresholds.push_hard_min_elapsed_pct
            && burn_multiplier_needed >= thresholds.push_hard_min_burn_multiplier
            && remaining_pct >= thresholds.push_hard_burn_min_remaining_pct)
    {
        (
            PacingState::PushHard,
            SuggestedAction::PushFlagshipFast,
            format!(
                "{provider} {window_label} resets in {resets_in} with {remaining_pct:.0}% left ({burn_multiplier_needed:.1}x pace needed); push flagship / fast mode"
            ),
        )
    } else if surplus_pct >= thresholds.upgrade_min_surplus_pct
        && time_elapsed_pct >= thresholds.upgrade_min_elapsed_pct
        && remaining_pct >= thresholds.upgrade_min_remaining_pct
    {
        (
            PacingState::UpgradeTier,
            SuggestedAction::UpgradeTier,
            format!(
                "{provider} {window_label} has +{surplus_pct:.0}% surplus ({remaining_pct:.0}% left, resets in {resets_in}); upgrade to higher-tier model"
            ),
        )
    } else {
        (
            PacingState::OnPace,
            SuggestedAction::Maintain,
            format!(
                "{provider} {window_label} on pace ({remaining_pct:.0}% left, resets in {resets_in})"
            ),
        )
    };

    PacingMetrics {
        time_elapsed_pct: Some(time_elapsed_pct),
        time_remaining_pct: Some(time_remaining_pct),
        surplus_pct: Some(surplus_pct),
        burn_multiplier_needed: Some(burn_multiplier_needed),
        state,
        recommendation,
        suggested_action,
    }
}

/// Shorter windows in the same subscription pool cannot use quota while its
/// weekly limit is exhausted. Scoped model pools and estimates are independent.
pub(crate) fn apply_weekly_limits(buckets: &mut [QuotaBucket]) {
    let full_weeks: Vec<_> = buckets
        .iter()
        .filter(|bucket| {
            bucket.is_weekly()
                && !bucket.is_estimate()
                && bucket.pacing.state == PacingState::Exhausted
        })
        .map(|bucket| {
            (
                bucket.provider.clone(),
                bucket.account.clone(),
                bucket.account_key.clone(),
                bucket.group.clone(),
                bucket.resets_at,
            )
        })
        .collect();

    for bucket in buckets.iter_mut().filter(|bucket| {
        bucket
            .window_minutes
            .is_some_and(|minutes| minutes < 10_080)
            && !bucket.is_estimate()
            && !matches!(
                bucket.pacing.state,
                PacingState::Exhausted | PacingState::Stale
            )
    }) {
        // Same login, or the same account seen through another provider (an OMP 5h row
        // whose 7d twin came from native Claude, say).
        let Some((.., reset)) = full_weeks
            .iter()
            .find(|(provider, account, key, group, _)| {
                let same_login = *provider == bucket.provider && *account == bucket.account;
                let same_account = key.is_some() && *key == bucket.account_key;
                (same_login || same_account) && *group == bucket.group
            })
        else {
            continue;
        };
        let reset = reset
            .map(|at| format!(" until {}", at.format("%a %b %-d, %H:%M UTC")))
            .unwrap_or_default();
        bucket.pacing.state = PacingState::Blocked;
        bucket.pacing.suggested_action = SuggestedAction::SwitchProvider;
        bucket.pacing.surplus_pct = None;
        bucket.pacing.burn_multiplier_needed = None;
        bucket.pacing.recommendation = format!("Weekly quota exhausted{reset}");
    }
}

/// Build prioritized tokenmaxx alerts from buckets in actionable states.
///
/// Heuristic estimate buckets ([`QuotaBucket::is_estimate`]) are skipped: a guessed
/// limit must not trigger PUSH!/EMPTY notifications or headline insights.
pub fn build_alerts(buckets: &[QuotaBucket], now: DateTime<Utc>) -> Vec<TokenmaxxAlert> {
    let mut alerts: Vec<TokenmaxxAlert> = buckets
        .iter()
        .filter(|b| b.pacing.state.is_actionable() && !b.is_estimate())
        .map(|b| {
            let resets_str = b
                .resets_in_secs
                .map(format_duration_short)
                .unwrap_or_else(|| "unknown".to_string());
            let headline = format!(
                "[{}] {} {}{} ({:.0}% left, resets in {})",
                b.pacing.state.short_tag(),
                b.provider,
                b.window_label,
                b.group
                    .as_deref()
                    .map(|group| format!(" · {group}"))
                    .unwrap_or_default(),
                b.remaining_pct,
                resets_str
            );
            TokenmaxxAlert {
                alert_id: format!("{}:{}", b.id, b.pacing.state.label()),
                bucket_id: b.id.clone(),
                provider: b.provider.clone(),
                account: b.account.clone(),
                window_label: b.window_label.clone(),
                state: b.pacing.state,
                suggested_action: b.pacing.suggested_action,
                headline,
                detail: b.pacing.recommendation.clone(),
                remaining_pct: b.remaining_pct,
                resets_at: b.resets_at,
                emitted_at: now,
            }
        })
        .collect();

    alerts.sort_by(|a, b| {
        b.state
            .urgency_rank()
            .cmp(&a.state.urgency_rank())
            .then_with(|| a.resets_at.cmp(&b.resets_at))
            .then_with(|| a.bucket_id.cmp(&b.bucket_id))
    });

    alerts
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn make_bucket(
        id: &str,
        provider: &str,
        used_pct: f64,
        resets_in_mins: i64,
        win_mins: u64,
        now: DateTime<Utc>,
    ) -> QuotaBucket {
        let resets_at = Some(now + Duration::minutes(resets_in_mins));
        let pacing = compute_pacing(
            used_pct,
            Some(win_mins),
            resets_at,
            now,
            provider,
            &crate::types::format_window_label(win_mins),
            &PacingThresholds::default(),
        );
        QuotaBucket {
            id: id.to_string(),
            provider: provider.to_string(),
            account: "default".to_string(),
            group: None,
            window_label: crate::types::format_window_label(win_mins),
            window_minutes: Some(win_mins),
            used_pct,
            remaining_pct: 100.0 - used_pct,
            resets_at,
            resets_in_secs: Some(resets_in_mins * 60),
            credits_balance: None,
            plan_type: None,
            source: "test".to_string(),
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

    #[test]
    fn nearly_empty_week_blocks_only_shorter_windows_in_the_same_pool() {
        let now = Utc.with_ymd_and_hms(2026, 12, 22, 20, 0, 0).unwrap();
        let mut short = make_bucket("gemini-short", "antigravity", 4.0, 60, 300, now);
        short.group = Some("Gemini Models".into());
        assert_eq!(short.pacing.state, PacingState::PushHard);
        let mut week = make_bucket("gemini-week", "antigravity", 99.824, 2_000, 10_080, now);
        week.group = short.group.clone();
        assert_eq!(week.pacing.state, PacingState::Exhausted);
        let mut other_pool = short.clone();
        other_pool.id = "other-short".into();
        other_pool.group = Some("Claude and GPT models".into());
        let mut buckets = [short, week, other_pool];

        apply_weekly_limits(&mut buckets);

        assert_eq!(buckets[0].pacing.state, PacingState::Blocked);
        assert_eq!(buckets[1].pacing.state, PacingState::Exhausted);
        assert_eq!(buckets[2].pacing.state, PacingState::PushHard);
        assert!(
            !build_alerts(&buckets, now)
                .iter()
                .any(|alert| alert.bucket_id == "gemini-short")
        );
    }

    #[test]
    fn test_compute_pacing_all_states() {
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let t = PacingThresholds::default();

        // 1. Exhausted (remaining <= 2%) even when plenty of time left
        let exhausted = compute_pacing(
            99.0,
            Some(300),
            Some(now + Duration::minutes(200)),
            now,
            "claude",
            "5h",
            &t,
        );
        assert_eq!(exhausted.state, PacingState::Exhausted);
        assert_eq!(exhausted.suggested_action, SuggestedAction::SwitchProvider);

        // 2. Throttle (used >= 85% and time_remaining >= 25%)
        let throttle = compute_pacing(
            86.0,
            Some(300),
            Some(now + Duration::minutes(150)),
            now,
            "claude",
            "5h",
            &t,
        );
        assert_eq!(throttle.state, PacingState::Throttle);
        assert_eq!(throttle.suggested_action, SuggestedAction::DowngradeTier);

        // 3. PushHard via time_remaining <= 25% & remaining >= 40%
        let push_time = compute_pacing(
            50.0,
            Some(300),
            Some(now + Duration::minutes(60)), // 20% time left
            now,
            "codex",
            "5h",
            &t,
        );
        assert_eq!(push_time.state, PacingState::PushHard);
        assert_eq!(
            push_time.suggested_action,
            SuggestedAction::PushFlagshipFast
        );

        // 4. PushHard via burn_multiplier >= 2.0 past midpoint (elapsed 70%, used 30% -> 70/30 = 2.33x)
        let push_burn = compute_pacing(
            30.0,
            Some(10080),
            Some(now + Duration::minutes(3024)), // 30% time left -> 70% elapsed
            now,
            "codex",
            "7d",
            &t,
        );
        assert_eq!(push_burn.state, PacingState::PushHard);
        assert!(push_burn.burn_multiplier_needed.unwrap() >= 2.0);

        // 5. UpgradeTier (surplus >= 20%, elapsed >= 30%, remaining >= 35%, burn < 2.0)
        let upgrade = compute_pacing(
            25.0,
            Some(10080),
            Some(now + Duration::minutes(5040)), // 50% elapsed, surplus=+25%, burn=75/50=1.5x
            now,
            "antigravity",
            "7d",
            &t,
        );
        assert_eq!(upgrade.state, PacingState::UpgradeTier);
        assert_eq!(upgrade.suggested_action, SuggestedAction::UpgradeTier);

        // 6. OnPace (elapsed 50%, used 45% -> surplus +5%)
        let on_pace = compute_pacing(
            45.0,
            Some(300),
            Some(now + Duration::minutes(150)),
            now,
            "codex",
            "5h",
            &t,
        );
        assert_eq!(on_pace.state, PacingState::OnPace);
        assert_eq!(on_pace.suggested_action, SuggestedAction::Maintain);

        // 7. Stale (now >= resets_at)
        let stale = compute_pacing(
            10.0,
            Some(300),
            Some(now - Duration::minutes(1)),
            now,
            "codex",
            "5h",
            &t,
        );
        assert_eq!(stale.state, PacingState::Stale);

        // 8. Unknown (missing reset_at)
        let unknown = compute_pacing(0.0, Some(300), None, now, "antigravity", "5h", &t);
        assert_eq!(unknown.state, PacingState::Unknown);
    }

    #[test]
    fn test_compute_pacing_oversized_window_is_unknown_not_panic() {
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let t = PacingThresholds::default();
        let reset = Some(now + Duration::minutes(60));
        // Beyond TimeDelta's range, beyond i64, and in range but before chrono's minimum date.
        for mins in [u64::MAX, i64::MAX as u64, 400_000 * 366 * 1440] {
            let m = compute_pacing(50.0, Some(mins), reset, now, "omp", "x", &t);
            assert_eq!(m.state, PacingState::Unknown, "window_minutes={mins}");
            assert!(m.time_elapsed_pct.is_none());
        }
    }

    #[test]
    fn test_build_alerts_sorted_by_urgency_and_reset() {
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let buckets = vec![
            make_bucket("b-onpace", "codex", 45.0, 150, 300, now),
            make_bucket("b-upgrade", "antigravity", 20.0, 5040, 10080, now),
            make_bucket("b-push", "codex", 20.0, 60, 300, now),
            make_bucket("b-throttle", "zai", 90.0, 150, 300, now),
        ];

        let alerts = build_alerts(&buckets, now);
        assert_eq!(alerts.len(), 3);
        assert_eq!(alerts[0].bucket_id, "b-push");
        assert_eq!(alerts[1].bucket_id, "b-throttle");
        assert_eq!(alerts[2].bucket_id, "b-upgrade");
    }

    #[test]
    fn test_build_alerts_skips_estimate_buckets() {
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let mut est_exhausted = make_bucket("claude:local:5h", "claude", 100.0, 60, 300, now);
        est_exhausted.group = Some("local-est".to_string());
        est_exhausted.source = "claude_local_5h_block_estimate".to_string();
        let mut est_push = make_bucket("claude:local:5h-b", "claude", 20.0, 60, 300, now);
        est_push.source = "claude_local_5h_block_estimate".to_string();
        let real_push = make_bucket("codex:default:5h", "codex", 20.0, 60, 300, now);

        assert!(est_exhausted.is_estimate());
        assert!(est_exhausted.pacing.state.is_actionable());
        assert!(!real_push.is_estimate());

        let alerts = build_alerts(&[est_exhausted, est_push, real_push], now);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].bucket_id, "codex:default:5h");
    }
}
