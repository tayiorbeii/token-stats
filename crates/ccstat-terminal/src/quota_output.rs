//! Terminal, statusline, and JSON formatters for quota and tokenmaxx snapshots.

use crate::output::{Align, RenderRow, TableFormatter};
use ccstat_quota::{PacingState, QuotaBucket, QuotaSnapshot, format_duration_short};
use colored::Colorize;
use serde_json::json;
use std::collections::BTreeSet;

/// Render a full quota snapshot table with banner, pacing states, credits, and warnings.
pub fn format_quota_table(snapshot: &QuotaSnapshot, max_width: Option<usize>) -> String {
    let use_colors = TableFormatter::supports_fancy_output();
    let charset = TableFormatter::table_charset();
    let mut out = String::new();

    let source_tag = if snapshot.from_cache {
        "cached"
    } else {
        "live"
    };
    let bucket_count = snapshot.buckets.len();
    let alert_count = snapshot.alerts.len();

    let headline = format!(
        "{} · quota · {} {} · {} · {} {}",
        if use_colors {
            "ccstat".bold().cyan().to_string()
        } else {
            "ccstat".to_string()
        },
        bucket_count,
        if bucket_count == 1 {
            "bucket"
        } else {
            "buckets"
        },
        source_tag,
        alert_count,
        if alert_count == 1 { "alert" } else { "alerts" }
    );

    let insight_text = if let Some(top_alert) = snapshot.alerts.first() {
        top_alert.detail.clone()
    } else if snapshot.buckets.is_empty() {
        "no quota buckets discovered; check configured providers".to_string()
    } else {
        "all active quota windows are on pace".to_string()
    };

    let line2 = if use_colors {
        format!("Insight: {}", insight_text.dimmed())
    } else {
        format!("Insight: {insight_text}")
    };

    out.push_str(&TableFormatter::render_banner_box(
        charset, &headline, &line2,
    ));

    if !snapshot.buckets.is_empty() {
        let rows: Vec<RenderRow> = snapshot
            .buckets
            .iter()
            .map(|b| RenderRow {
                cells: vec![
                    format_provider_cell(b),
                    format_window_cell(b),
                    format!("{:.0}%", b.used_pct),
                    format!("{:.0}%", b.remaining_pct),
                    b.resets_in_secs
                        .map(format_duration_short)
                        .unwrap_or_else(|| "-".to_string()),
                    format_pace_cell(b),
                    format_state_cell(b.pacing.state, use_colors),
                    b.pacing.recommendation.clone(),
                ],
                cost: None,
                is_total: false,
            })
            .collect();

        let mut formatter = TableFormatter::new(false);
        if let Some(w) = max_width {
            formatter = formatter.with_max_width(w);
        }

        out.push('\n');
        out.push_str(&formatter.render_styled_table(
            vec![
                "Provider",
                "Window",
                "Used",
                "Left",
                "Resets In",
                "Pace",
                "State",
                "Recommendation",
            ],
            rows,
            vec![
                Align::Left,
                Align::Left,
                Align::Right,
                Align::Right,
                Align::Right,
                Align::Right,
                Align::Left,
                Align::Left,
            ],
            &[7, 5],
            0,
        ));
    } else {
        out.push_str("\nNo quota buckets found.");
    }

    let mut credits_lines = BTreeSet::new();
    for b in &snapshot.buckets {
        if let Some(bal) = b.credits_balance {
            let plan = b.plan_type.as_deref().unwrap_or("plan");
            credits_lines.insert(format!(
                "Credits: {} ({plan}) · {:.2} remaining",
                format_provider_cell(b),
                bal
            ));
        }
    }
    if !credits_lines.is_empty() {
        out.push('\n');
        for line in credits_lines {
            out.push('\n');
            out.push_str(&line);
        }
    }

    if !snapshot.provider_errors.is_empty() {
        out.push_str("\n\nWarnings:");
        for err in &snapshot.provider_errors {
            out.push_str(&format!("\n  - {}: {}", err.provider, err.message));
        }
    }

    out
}

/// Render a compact single-line statusline suitable for terminal bars and Herdr `tab_bar_right`.
pub fn format_quota_statusline(snapshot: &QuotaSnapshot) -> String {
    if snapshot.buckets.is_empty() {
        return if snapshot.provider_errors.is_empty() {
            "quota: none".to_string()
        } else {
            "quota: unavailable".to_string()
        };
    }

    let mut ranked: Vec<&QuotaBucket> = snapshot.buckets.iter().collect();
    ranked.sort_by(|a, b| {
        b.pacing
            .state
            .urgency_rank()
            .cmp(&a.pacing.state.urgency_rank())
            .then_with(|| {
                a.resets_in_secs
                    .unwrap_or(i64::MAX)
                    .cmp(&b.resets_in_secs.unwrap_or(i64::MAX))
            })
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.window_label.cmp(&b.window_label))
    });

    ranked
        .into_iter()
        .take(3)
        .map(|b| {
            let reset = b
                .resets_in_secs
                .map(format_duration_short)
                .unwrap_or_else(|| "?".to_string());
            format!(
                "{} {} {:.0}% left ({reset}) [{}]",
                format_statusline_provider(b),
                b.window_label,
                b.remaining_pct,
                b.pacing.state.short_tag()
            )
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Format active tokenmaxx alerts as human-readable lines.
pub fn format_quota_alerts_text(snapshot: &QuotaSnapshot) -> String {
    if snapshot.alerts.is_empty() {
        return "No active quota alerts.".to_string();
    }
    snapshot
        .alerts
        .iter()
        .map(|a| format!("{} — {}", a.headline, a.detail))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Format active tokenmaxx alerts as a single compact line (empty if quiet).
pub fn format_quota_alerts_statusline(snapshot: &QuotaSnapshot) -> String {
    snapshot
        .alerts
        .iter()
        .take(3)
        .map(|a| a.headline.clone())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Serialize a full [`QuotaSnapshot`] as pretty JSON.
pub fn format_quota_json(snapshot: &QuotaSnapshot) -> String {
    serde_json::to_string_pretty(snapshot).expect("QuotaSnapshot serialization is infallible")
}

/// Render a full dashboard frame for `ccstat quota --watch`.
pub fn format_quota_watch_frame(
    snapshot: &QuotaSnapshot,
    interval_secs: u64,
    max_width: Option<usize>,
) -> String {
    let table = format_quota_table(snapshot, max_width);
    let updated = snapshot.generated_at.format("%H:%M:%S UTC");
    let footer_text =
        format!("Watching every {interval_secs}s · updated {updated} · Ctrl+C to exit");
    let footer = if TableFormatter::supports_fancy_output() {
        footer_text.dimmed().to_string()
    } else {
        footer_text
    };
    format!("{table}\n\n{footer}")
}

/// Serialize only alerts and provider errors as pretty JSON.
pub fn format_quota_alerts_json(snapshot: &QuotaSnapshot) -> String {
    let payload = json!({
        "schema_version": snapshot.schema_version,
        "generated_at": snapshot.generated_at,
        "from_cache": snapshot.from_cache,
        "alerts": snapshot.alerts,
        "provider_errors": snapshot.provider_errors,
    });
    serde_json::to_string_pretty(&payload).expect("alerts JSON serialization is infallible")
}

fn format_statusline_provider(bucket: &QuotaBucket) -> String {
    if bucket.provider == "antigravity"
        && let Some(ref grp) = bucket.group
    {
        let lower = grp.to_ascii_lowercase();
        if lower.contains("gemini") {
            return "agy/gemini".to_string();
        }
        if lower.contains("claude") || lower.contains("3p") {
            return "agy/3p".to_string();
        }
    }
    if bucket.provider == "zai" && bucket.group.as_deref() == Some("mcp/tools") {
        return "zai/tools".to_string();
    }
    if bucket.provider == "claude" && bucket.group.as_deref() == Some("local-est") {
        return "claude/est".to_string();
    }
    // The configured badge, else the configured name, else the account label.
    let configured = bucket
        .account_short
        .as_deref()
        .or(bucket.account_name.as_deref());
    if bucket.provider == "cliproxy" && !bucket.account.trim().is_empty() {
        return format!("cpa:{}", configured.unwrap_or(&bucket.account));
    }
    provider_cell(bucket, configured)
}

/// Table cell: the configured account name when there is one, else the account label.
fn format_provider_cell(bucket: &QuotaBucket) -> String {
    provider_cell(bucket, bucket.account_name.as_deref())
}

fn provider_cell(bucket: &QuotaBucket, configured: Option<&str>) -> String {
    let base = if let Some(label) = configured {
        format!("{}:{label}", bucket.provider)
    } else if bucket.account.is_empty()
        || bucket.account == bucket.provider
        || bucket.account == "default"
    {
        bucket.provider.clone()
    } else {
        format!("{}:{}", bucket.provider, bucket.account)
    };
    if let Some(ref grp) = bucket.group
        && !grp.trim().is_empty()
        && grp != &bucket.account
        && grp != &bucket.provider
    {
        format!("{base} ({grp})")
    } else {
        base
    }
}

fn format_window_cell(bucket: &QuotaBucket) -> String {
    if let Some(ref plan) = bucket.plan_type
        && !plan.trim().is_empty()
    {
        format!("{} ({plan})", bucket.window_label)
    } else {
        bucket.window_label.clone()
    }
}

fn format_pace_cell(bucket: &QuotaBucket) -> String {
    match (
        bucket.pacing.surplus_pct,
        bucket.pacing.burn_multiplier_needed,
    ) {
        (Some(surplus), Some(burn)) => format!("{surplus:+.0}% ({burn:.1}x)"),
        _ => "-".to_string(),
    }
}

fn format_state_cell(state: PacingState, use_colors: bool) -> String {
    let tag = state.short_tag();
    if !use_colors {
        return tag.to_string();
    }
    match state {
        PacingState::PushHard => tag.bright_magenta().bold().to_string(),
        PacingState::UpgradeTier => tag.cyan().bold().to_string(),
        PacingState::OnPace => tag.green().to_string(),
        PacingState::Throttle => tag.yellow().bold().to_string(),
        PacingState::Exhausted | PacingState::Blocked => tag.red().bold().to_string(),
        PacingState::Stale | PacingState::Unknown => tag.dimmed().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ccstat_quota::{
        PacingMetrics, ProviderQuotaError, QUOTA_SCHEMA_VERSION, SuggestedAction, TokenmaxxAlert,
    };
    use chrono::{Duration, TimeZone, Utc};

    fn sample_snapshot() -> QuotaSnapshot {
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let resets_at = now + Duration::hours(10);
        QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at: now,
            stale_after_secs: 60,
            from_cache: false,
            buckets: vec![
                QuotaBucket {
                    id: "codex:codex:7d".to_string(),
                    provider: "codex".to_string(),
                    account: "codex".to_string(),
                    group: None,
                    window_label: "7d".to_string(),
                    window_minutes: Some(10080),
                    used_pct: 5.0,
                    remaining_pct: 95.0,
                    resets_at: Some(resets_at),
                    resets_in_secs: Some(10 * 3600),
                    credits_balance: Some(12307.8),
                    plan_type: Some("pro".to_string()),
                    source: "local_codex_jsonl".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(94.0),
                        time_remaining_pct: Some(6.0),
                        surplus_pct: Some(89.0),
                        burn_multiplier_needed: Some(15.8),
                        state: PacingState::PushHard,
                        recommendation:
                            "codex 7d resets in 10h 0m with 95% left; push flagship / fast mode"
                                .to_string(),
                        suggested_action: SuggestedAction::PushFlagshipFast,
                    },
                },
                QuotaBucket {
                    id: "zai:main:5h".to_string(),
                    provider: "zai".to_string(),
                    account: "main".to_string(),
                    group: None,
                    window_label: "5h".to_string(),
                    window_minutes: Some(300),
                    used_pct: 40.0,
                    remaining_pct: 60.0,
                    resets_at: Some(now + Duration::hours(3)),
                    resets_in_secs: Some(3 * 3600),
                    credits_balance: None,
                    plan_type: None,
                    source: "zai_api".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(40.0),
                        time_remaining_pct: Some(60.0),
                        surplus_pct: Some(0.0),
                        burn_multiplier_needed: Some(1.0),
                        state: PacingState::OnPace,
                        recommendation: "zai 5h on pace (60% left, resets in 3h 0m)".to_string(),
                        suggested_action: SuggestedAction::Maintain,
                    },
                },
            ],
            alerts: vec![TokenmaxxAlert {
                alert_id: "codex:codex:7d:push_hard".to_string(),
                bucket_id: "codex:codex:7d".to_string(),
                provider: "codex".to_string(),
                account: "codex".to_string(),
                window_label: "7d".to_string(),
                state: PacingState::PushHard,
                suggested_action: SuggestedAction::PushFlagshipFast,
                headline: "[PUSH!] codex 7d (95% left, resets in 10h 0m)".to_string(),
                detail: "codex 7d resets in 10h 0m with 95% left; push flagship / fast mode"
                    .to_string(),
                remaining_pct: 95.0,
                resets_at: Some(resets_at),
                emitted_at: now,
            }],
            provider_errors: vec![ProviderQuotaError {
                provider: "antigravity".to_string(),
                message: "agy timed out".to_string(),
                retryable: true,
            }],
        }
    }

    #[test]
    fn test_format_quota_table_full_and_narrow() {
        let snap = sample_snapshot();

        let full = format_quota_table(&snap, Some(160));
        let plain_full = console::strip_ansi_codes(&full);
        assert!(plain_full.contains("ccstat · quota"));
        assert!(plain_full.contains("Provider"));
        assert!(plain_full.contains("Recommendation"));
        assert!(plain_full.contains("codex"));
        assert!(plain_full.contains("PUSH!"));
        assert!(plain_full.contains("Credits: codex (pro) · 12307.80 remaining"));
        assert!(plain_full.contains("Warnings:"));
        assert!(plain_full.contains("antigravity: agy timed out"));

        // Narrow 80-col terminal drops Recommendation cleanly without exceeding 80 cols
        let narrow = format_quota_table(&snap, Some(80));
        let plain_narrow = console::strip_ansi_codes(&narrow);
        assert!(plain_narrow.contains("State"));
        assert!(!plain_narrow.contains("Recommendation"));
        for line in plain_narrow.lines().skip(4) {
            if line.starts_with('╭')
                || line.starts_with('│')
                || line.starts_with('├')
                || line.starts_with('╰')
                || line.starts_with('+')
                || line.starts_with('|')
            {
                assert!(
                    console::measure_text_width(line) <= 80,
                    "table line exceeded 80 cols ({}): {}",
                    console::measure_text_width(line),
                    line
                );
            }
        }
    }

    #[test]
    fn test_format_quota_table_empty() {
        let snap = QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at: Utc::now(),
            stale_after_secs: 60,
            from_cache: false,
            buckets: vec![],
            alerts: vec![],
            provider_errors: vec![],
        };
        let raw = format_quota_table(&snap, Some(120));
        let output = console::strip_ansi_codes(&raw);
        assert!(output.contains("No quota buckets found."));
    }

    #[test]
    fn test_format_quota_statusline_prioritizes_urgent() {
        let snap = sample_snapshot();
        let line = format_quota_statusline(&snap);
        assert!(!line.contains('\x1b'));
        assert!(line.starts_with("codex 7d 95% left (10h 0m) [PUSH!]"));
        assert!(line.contains("zai:main 5h 60% left (3h 0m) [OK]"));
    }

    #[test]
    fn test_format_quota_json_roundtrip() {
        let snap = sample_snapshot();
        let json_str = format_quota_json(&snap);
        let decoded: QuotaSnapshot = serde_json::from_str(&json_str).unwrap();
        assert_eq!(decoded, snap);

        let alerts_str = format_quota_alerts_json(&snap);
        let parsed: serde_json::Value = serde_json::from_str(&alerts_str).unwrap();
        assert_eq!(parsed["alerts"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_format_antigravity_table_json_and_statusline() {
        let now = Utc::now();
        let snap = QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at: now,
            stale_after_secs: 60,
            from_cache: false,
            buckets: vec![
                QuotaBucket {
                    id: "antigravity:gemini-5h".to_string(),
                    provider: "antigravity".to_string(),
                    account: "default".to_string(),
                    group: Some("Gemini Models".to_string()),
                    window_label: "5h".to_string(),
                    window_minutes: Some(300),
                    used_pct: 10.0,
                    remaining_pct: 90.0,
                    resets_at: Some(now + Duration::hours(1)),
                    resets_in_secs: Some(3600),
                    credits_balance: None,
                    plan_type: None,
                    source: "antigravity_agy_cli".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(80.0),
                        time_remaining_pct: Some(20.0),
                        surplus_pct: Some(70.0),
                        burn_multiplier_needed: Some(4.5),
                        state: PacingState::PushHard,
                        recommendation: "push flagship".to_string(),
                        suggested_action: SuggestedAction::PushFlagshipFast,
                    },
                },
                QuotaBucket {
                    id: "antigravity:3p-weekly".to_string(),
                    provider: "antigravity".to_string(),
                    account: "default".to_string(),
                    group: Some("Claude and GPT models".to_string()),
                    window_label: "7d".to_string(),
                    window_minutes: Some(10_080),
                    used_pct: 0.0,
                    remaining_pct: 100.0,
                    resets_at: None,
                    resets_in_secs: None,
                    credits_balance: None,
                    plan_type: None,
                    source: "antigravity_agy_cli".to_string(),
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
                        state: PacingState::Unknown,
                        recommendation: "antigravity 7d reset unknown (100% left)".to_string(),
                        suggested_action: SuggestedAction::Maintain,
                    },
                },
            ],
            alerts: vec![],
            provider_errors: vec![],
        };

        let status = format_quota_statusline(&snap);
        assert!(status.contains("agy/gemini 5h 90% left (1h 0m) [PUSH!]"));
        assert!(status.contains("agy/3p 7d 100% left (?) [?]"));

        let table = console::strip_ansi_codes(&format_quota_table(&snap, Some(160))).to_string();
        assert!(table.contains("antigravity (Gemini Models)"));
        assert!(table.contains("antigravity (Claude and GPT models)"));
        assert!(table.contains("push flagship"));
        assert!(table.contains("antigravity 7d reset unknown (100% left)"));

        let json_str = format_quota_json(&snap);
        let decoded: QuotaSnapshot = serde_json::from_str(&json_str).unwrap();
        assert_eq!(decoded, snap);
    }

    #[test]
    fn test_format_zai_table_json_and_statusline() {
        let now = Utc::now();
        let snap = QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at: now,
            stale_after_secs: 60,
            from_cache: false,
            buckets: vec![
                QuotaBucket {
                    id: "zai:tokens:5h".to_string(),
                    provider: "zai".to_string(),
                    account: "default".to_string(),
                    group: None,
                    window_label: "5h".to_string(),
                    window_minutes: Some(300),
                    used_pct: 12.0,
                    remaining_pct: 88.0,
                    resets_at: Some(now + Duration::hours(1)),
                    resets_in_secs: Some(3600),
                    credits_balance: None,
                    plan_type: Some("pro".to_string()),
                    source: "zai_coding_plan_api".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(80.0),
                        time_remaining_pct: Some(20.0),
                        surplus_pct: Some(68.0),
                        burn_multiplier_needed: Some(4.4),
                        state: PacingState::PushHard,
                        recommendation: "zai 5h push flagship".to_string(),
                        suggested_action: SuggestedAction::PushFlagshipFast,
                    },
                },
                QuotaBucket {
                    id: "zai:tokens:7d".to_string(),
                    provider: "zai".to_string(),
                    account: "default".to_string(),
                    group: None,
                    window_label: "7d".to_string(),
                    window_minutes: Some(10_080),
                    used_pct: 3.0,
                    remaining_pct: 97.0,
                    resets_at: Some(now + Duration::days(6)),
                    resets_in_secs: Some(6 * 86_400),
                    credits_balance: None,
                    plan_type: Some("pro".to_string()),
                    source: "zai_coding_plan_api".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(14.0),
                        time_remaining_pct: Some(86.0),
                        surplus_pct: Some(11.0),
                        burn_multiplier_needed: Some(1.13),
                        state: PacingState::OnPace,
                        recommendation: "zai 7d on pace".to_string(),
                        suggested_action: SuggestedAction::Maintain,
                    },
                },
                QuotaBucket {
                    id: "zai:tools:30d".to_string(),
                    provider: "zai".to_string(),
                    account: "default".to_string(),
                    group: Some("mcp/tools".to_string()),
                    window_label: "30d".to_string(),
                    window_minutes: Some(43_200),
                    used_pct: 0.0,
                    remaining_pct: 100.0,
                    resets_at: Some(now + Duration::days(20)),
                    resets_in_secs: Some(20 * 86_400),
                    credits_balance: None,
                    plan_type: Some("pro".to_string()),
                    source: "zai_coding_plan_api".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(33.0),
                        time_remaining_pct: Some(67.0),
                        surplus_pct: Some(33.0),
                        burn_multiplier_needed: Some(1.49),
                        state: PacingState::UpgradeTier,
                        recommendation: "zai 30d upgrade tier".to_string(),
                        suggested_action: SuggestedAction::UpgradeTier,
                    },
                },
            ],
            alerts: vec![],
            provider_errors: vec![],
        };

        let status = format_quota_statusline(&snap);
        assert!(status.contains("zai 5h 88% left (1h 0m) [PUSH!]"));
        assert!(status.contains("zai/tools 30d 100% left (20d 0h) [UPGRADE]"));
        assert!(status.contains("zai 7d 97% left (6d 0h) [OK]"));

        let table = console::strip_ansi_codes(&format_quota_table(&snap, Some(160))).to_string();
        assert!(table.contains("zai (mcp/tools)"));
        assert!(table.contains("30d (pro)"));
        assert!(table.contains("5h (pro)"));
        assert!(table.contains("7d (pro)"));

        let json_str = format_quota_json(&snap);
        let decoded: QuotaSnapshot = serde_json::from_str(&json_str).unwrap();
        assert_eq!(decoded, snap);
    }

    #[test]
    fn test_format_cliproxy_and_claude_table_json_and_statusline() {
        let now = Utc::now();
        let snap = QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at: now,
            stale_after_secs: 60,
            from_cache: false,
            buckets: vec![
                QuotaBucket {
                    id: "cliproxy:hub:team-alpha:5h".to_string(),
                    provider: "cliproxy".to_string(),
                    account: "hub:team-alpha".to_string(),
                    group: Some("Home-CLIProxyAPI".to_string()),
                    window_label: "5h".to_string(),
                    window_minutes: Some(300),
                    used_pct: 10.0,
                    remaining_pct: 90.0,
                    resets_at: Some(now + Duration::hours(1)),
                    resets_in_secs: Some(3600),
                    credits_balance: None,
                    plan_type: None,
                    source: "cliproxy_management_v0".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(80.0),
                        time_remaining_pct: Some(20.0),
                        surplus_pct: Some(70.0),
                        burn_multiplier_needed: Some(4.5),
                        state: PacingState::PushHard,
                        recommendation: "push flagship".to_string(),
                        suggested_action: SuggestedAction::PushFlagshipFast,
                    },
                },
                QuotaBucket {
                    id: "claude:local:5h".to_string(),
                    provider: "claude".to_string(),
                    account: "default".to_string(),
                    group: Some("local-est".to_string()),
                    window_label: "5h".to_string(),
                    window_minutes: Some(300),
                    used_pct: 25.0,
                    remaining_pct: 75.0,
                    resets_at: Some(now + Duration::hours(3)),
                    resets_in_secs: Some(3 * 3600),
                    credits_balance: None,
                    plan_type: Some("est".to_string()),
                    source: "claude_local_5h_block_estimate".to_string(),
                    fetched_at: now,
                    account_name: None,
                    account_short: None,
                    account_order: None,
                    upstream_provider: None,
                    account_key: None,
                    reset_credits: None,
                    pacing: PacingMetrics {
                        time_elapsed_pct: Some(40.0),
                        time_remaining_pct: Some(60.0),
                        surplus_pct: Some(15.0),
                        burn_multiplier_needed: Some(1.25),
                        state: PacingState::OnPace,
                        recommendation: "claude 5h on pace".to_string(),
                        suggested_action: SuggestedAction::Maintain,
                    },
                },
            ],
            alerts: vec![],
            provider_errors: vec![],
        };

        let status = format_quota_statusline(&snap);
        assert!(status.contains("cpa:hub:team-alpha 5h 90% left (1h 0m) [PUSH!]"));
        assert!(status.contains("claude/est 5h 75% left (3h 0m) [OK]"));

        let table = console::strip_ansi_codes(&format_quota_table(&snap, Some(160))).to_string();
        assert!(table.contains("cliproxy:hub:team-alpha (Home-CLIProxyAPI)"));
        assert!(table.contains("claude (local-est)"));
        assert!(table.contains("5h (est)"));

        let json_str = format_quota_json(&snap);
        let decoded: QuotaSnapshot = serde_json::from_str(&json_str).unwrap();
        assert_eq!(decoded, snap);
    }

    #[test]
    fn test_configured_account_name_and_badge_labels() {
        let snap = sample_snapshot();
        let mut b = snap.buckets[0].clone();
        b.provider = "omp".to_string();
        b.account = "anthropic-98".to_string();
        b.group = None;
        assert_eq!(format_provider_cell(&b), "omp:anthropic-98");
        b.account_name = Some("Work".to_string());
        assert_eq!(format_provider_cell(&b), "omp:Work");
        assert_eq!(format_statusline_provider(&b), "omp:Work");
        b.account_short = Some("W".to_string());
        assert_eq!(format_provider_cell(&b), "omp:Work");
        assert_eq!(format_statusline_provider(&b), "omp:W");
        b.provider = "cliproxy".to_string();
        b.account = "acct-1".to_string();
        assert_eq!(format_statusline_provider(&b), "cpa:W");
        b.account_short = None;
        b.account_name = None;
        assert_eq!(format_statusline_provider(&b), "cpa:acct-1");
    }

    #[test]
    fn test_format_quota_watch_frame() {
        let snap = sample_snapshot();
        let frame = format_quota_watch_frame(&snap, 5, Some(120));
        let plain = console::strip_ansi_codes(&frame);
        assert!(plain.contains("ccstat · quota"));
        assert!(plain.contains("Watching every 5s"));
        assert!(plain.contains("Ctrl+C to exit"));
    }
}
