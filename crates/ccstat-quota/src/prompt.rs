//! Editable tokenmaxx kickoff prompt.
//!
//! One template file, stored next to the quota config, is shared by every
//! integration (Pi, Herdr, Herdr Desktop, T3). `{{targets}}` in the template is
//! replaced with one line per quota window worth spending now.

use crate::config::QuotaConfig;
use crate::types::{PacingState, QuotaBucket, QuotaSnapshot, SuggestedAction};
use ccstat_core::error::{CcstatError, Result};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};

/// File name of the user's prompt template, next to `config.toml`.
pub const PROMPT_TEMPLATE_FILE: &str = "tokenmaxx-prompt.md";

/// Placeholder replaced with the list of quota windows to spend.
pub const TARGETS_PLACEHOLDER: &str = "{{targets}}";

/// Template used until the user saves their own.
pub const DEFAULT_PROMPT_TEMPLATE: &str = "\
Tokenmaxx window active — prioritize high-value work on our highest-headroom provider/tier before quota resets:
{{targets}}
Switch to flagship / fast mode (highest reasoning effort or parallel delegates) for approved backlog items.
";

/// Largest template accepted, so a stray paste can't bloat every prompt.
pub const MAX_PROMPT_TEMPLATE_BYTES: usize = 64 * 1024;

const NO_DATA_LINE: &str =
    "- No quota data yet. Run `ccstat quota` to check remaining subscription capacity.";
const MAX_TARGETS: usize = 3;
const FALLBACK_TARGETS: usize = 2;

/// The active template and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PromptTemplate {
    /// Where a custom template is (or would be) stored.
    pub path: PathBuf,
    /// Template text in effect (the default when `custom` is false).
    pub template: String,
    /// Whether the text came from the user's file rather than the default.
    pub custom: bool,
}

/// Resolve the template path: next to `--config` when given, else next to the
/// default config file (`~/Library/Application Support/ccstat/` on macOS,
/// `~/.config/ccstat/` on Linux, `%APPDATA%\ccstat\` on Windows).
pub fn prompt_template_path(config_path: Option<&Path>) -> PathBuf {
    let config = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(QuotaConfig::default_config_path);
    match config.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(PROMPT_TEMPLATE_FILE),
        _ => PathBuf::from(PROMPT_TEMPLATE_FILE),
    }
}

/// Load the template at `path`, falling back to the default when the file is
/// missing or blank.
pub fn load_prompt_template(path: &Path) -> Result<PromptTemplate> {
    let default = || PromptTemplate {
        path: path.to_path_buf(),
        template: DEFAULT_PROMPT_TEMPLATE.to_string(),
        custom: false,
    };
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(default()),
        Ok(text) => Ok(PromptTemplate {
            path: path.to_path_buf(),
            template: text,
            custom: true,
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(default()),
        Err(err) => Err(CcstatError::Io(err)),
    }
}

/// Save `text` as the user's template (atomic replace; creates the directory).
pub fn save_prompt_template(path: &Path, text: &str) -> Result<()> {
    let normalized = text.replace("\r\n", "\n");
    if normalized.trim().is_empty() {
        return Err(CcstatError::InvalidArgument(
            "the tokenmaxx prompt template is empty; use `ccstat quota prompt reset` to restore the default"
                .to_string(),
        ));
    }
    if normalized.len() > MAX_PROMPT_TEMPLATE_BYTES {
        return Err(CcstatError::InvalidArgument(format!(
            "the tokenmaxx prompt template is {} bytes; the limit is {MAX_PROMPT_TEMPLATE_BYTES}",
            normalized.len()
        )));
    }
    let mut body = normalized.trim_end().to_string();
    body.push('\n');

    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Delete the user's template so the default applies again. Returns whether a
/// file was removed.
pub fn reset_prompt_template(path: &Path) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(CcstatError::Io(err)),
    }
}

/// Windows worth naming in the prompt: every `push_hard`/`upgrade_tier` window
/// (most urgent first, up to three), else the two most urgent windows.
pub fn select_prompt_targets(snapshot: &QuotaSnapshot) -> Vec<&QuotaBucket> {
    let mut sorted: Vec<&QuotaBucket> = snapshot.buckets.iter().collect();
    sorted.sort_by(|a, b| {
        b.pacing
            .state
            .urgency_rank()
            .cmp(&a.pacing.state.urgency_rank())
            .then_with(|| b.remaining_pct.total_cmp(&a.remaining_pct))
            .then_with(|| a.id.cmp(&b.id))
    });
    let surplus: Vec<&QuotaBucket> = sorted
        .iter()
        .copied()
        .filter(|b| {
            matches!(
                b.pacing.state,
                PacingState::PushHard | PacingState::UpgradeTier
            )
        })
        .collect();
    if surplus.is_empty() {
        sorted.into_iter().take(FALLBACK_TARGETS).collect()
    } else {
        surplus.into_iter().take(MAX_TARGETS).collect()
    }
}

fn action_text(action: SuggestedAction) -> &'static str {
    match action {
        SuggestedAction::PushFlagshipFast => "Push flagship / fast mode",
        SuggestedAction::UpgradeTier => "Upgrade model tier",
        SuggestedAction::Maintain => "Maintain pace",
        SuggestedAction::DowngradeTier => "Step down tier",
        SuggestedAction::SwitchProvider => "Switch provider",
    }
}

fn countdown(bucket: &QuotaBucket, now: DateTime<Utc>) -> String {
    let secs = bucket
        .resets_at
        .map(|at| (at - now).num_seconds())
        .or(bucket.resets_in_secs);
    match secs {
        None => "-".to_string(),
        Some(s) => crate::types::format_duration_short(s),
    }
}

/// Scope of a window beyond its account (model family, product pool), so the
/// Fable-only weekly limit doesn't read as the all-models week. Parts already
/// in the account name (a CLIProxyAPI hub label) are dropped.
fn scope_suffix(bucket: &QuotaBucket) -> String {
    let Some(group) = bucket.group.as_deref() else {
        return String::new();
    };
    let parts: Vec<&str> = group
        .split(" · ")
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "local-est" && !bucket.account.contains(*p))
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" · {}", parts.join(" · "))
    }
}

/// One `{{targets}}` line, e.g.
/// `- claude (default/7d): 65% left, resets in 12h 33m (+57% surplus) — Push flagship / fast mode`.
pub fn format_prompt_target(bucket: &QuotaBucket, now: DateTime<Utc>) -> String {
    let pct = if bucket.remaining_pct.is_finite() {
        format!("{}%", bucket.remaining_pct.clamp(0.0, 100.0).round())
    } else {
        "n/a".to_string()
    };
    let estimate = if bucket.is_estimate() {
        ", estimate"
    } else {
        ""
    };
    let surplus = bucket
        .pacing
        .surplus_pct
        .filter(|s| s.is_finite())
        .map(|s| format!(" ({:+}% surplus)", s.round()))
        .unwrap_or_default();
    format!(
        "- {} ({}/{}{}{estimate}): {pct} left, resets in {}{surplus} — {}",
        bucket.provider,
        bucket.account,
        bucket.window_label,
        scope_suffix(bucket),
        countdown(bucket, now),
        action_text(bucket.pacing.suggested_action),
    )
}

/// Fill `template` from `snapshot`. Text without `{{targets}}` is returned as is.
pub fn render_kickoff_prompt(
    template: &str,
    snapshot: &QuotaSnapshot,
    now: DateTime<Utc>,
) -> String {
    let targets = select_prompt_targets(snapshot);
    let lines = if targets.is_empty() {
        NO_DATA_LINE.to_string()
    } else {
        targets
            .iter()
            .map(|b| format_prompt_target(b, now))
            .collect::<Vec<_>>()
            .join("\n")
    };
    template
        .replace(TARGETS_PLACEHOLDER, &lines)
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{PacingMetrics, QUOTA_SCHEMA_VERSION};
    use chrono::TimeZone;
    use tempfile::TempDir;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 15, 20, 0, 0).unwrap()
    }

    fn bucket(id: &str, provider: &str, state: PacingState, remaining: f64) -> QuotaBucket {
        QuotaBucket {
            id: id.to_string(),
            provider: provider.to_string(),
            account: "default".to_string(),
            account_name: None,
            account_short: None,
            account_order: None,
            upstream_provider: None,
            account_key: None,
            reset_credits: None,
            group: None,
            window_label: "7d".to_string(),
            window_minutes: Some(10_080),
            used_pct: 100.0 - remaining,
            remaining_pct: remaining,
            resets_at: Some(now() + chrono::Duration::minutes(12 * 60 + 33)),
            resets_in_secs: None,
            credits_balance: None,
            plan_type: None,
            source: "test".to_string(),
            fetched_at: now(),
            pacing: PacingMetrics {
                time_elapsed_pct: None,
                time_remaining_pct: None,
                surplus_pct: Some(57.2),
                burn_multiplier_needed: None,
                state,
                recommendation: String::new(),
                suggested_action: match state {
                    PacingState::PushHard => SuggestedAction::PushFlagshipFast,
                    PacingState::UpgradeTier => SuggestedAction::UpgradeTier,
                    _ => SuggestedAction::Maintain,
                },
            },
        }
    }

    fn snapshot(buckets: Vec<QuotaBucket>) -> QuotaSnapshot {
        QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at: now(),
            stale_after_secs: 60,
            from_cache: false,
            buckets,
            alerts: vec![],
            provider_errors: vec![],
        }
    }

    #[test]
    fn test_default_template_renders_surplus_windows_first() {
        let snap = snapshot(vec![
            bucket("codex:7d", "codex", PacingState::OnPace, 95.0),
            bucket("zai:5h", "zai", PacingState::UpgradeTier, 90.0),
            bucket("claude:7d", "claude", PacingState::PushHard, 65.4),
        ]);
        let out = render_kickoff_prompt(DEFAULT_PROMPT_TEMPLATE, &snap, now());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 4, "{out}");
        assert!(lines[0].starts_with("Tokenmaxx window active"));
        assert_eq!(
            lines[1],
            "- claude (default/7d): 65% left, resets in 12h 33m (+57% surplus) — Push flagship / fast mode"
        );
        assert!(lines[2].starts_with("- zai (default/7d): 90% left"));
        assert!(lines[2].ends_with("— Upgrade model tier"));
        assert!(lines[3].starts_with("Switch to flagship"));
        assert!(
            !out.contains("codex"),
            "on-pace windows are left out when surplus exists"
        );
    }

    #[test]
    fn test_without_surplus_uses_two_most_urgent_windows() {
        let snap = snapshot(vec![
            bucket("a", "codex", PacingState::OnPace, 50.0),
            bucket("b", "zai", PacingState::Throttle, 10.0),
            bucket("c", "claude", PacingState::OnPace, 80.0),
        ]);
        let ids: Vec<&str> = select_prompt_targets(&snap)
            .iter()
            .map(|b| b.id.as_str())
            .collect();
        assert_eq!(ids, vec!["b", "c"]);
    }

    #[test]
    fn test_custom_template_placeholder_and_no_data() {
        let tpl = "Use spare quota:\n{{targets}}\nOnly approved repos.";
        let out = render_kickoff_prompt(tpl, &snapshot(vec![]), now());
        assert_eq!(
            out,
            format!("Use spare quota:\n{NO_DATA_LINE}\nOnly approved repos.")
        );
        let verbatim = render_kickoff_prompt("Just go.", &snapshot(vec![]), now());
        assert_eq!(verbatim, "Just go.");
    }

    #[test]
    fn test_estimate_and_unknown_percent_are_labelled() {
        let mut b = bucket("claude:local:5h", "claude", PacingState::PushHard, f64::NAN);
        b.source = "claude_local_estimate".to_string();
        b.pacing.surplus_pct = None;
        b.resets_at = None;
        let line = format_prompt_target(&b, now());
        assert_eq!(
            line,
            "- claude (default/7d, estimate): n/a left, resets in - — Push flagship / fast mode"
        );
    }

    #[test]
    fn test_scope_names_model_windows_without_repeating_the_hub() {
        let mut fable = bucket(
            "claude:default:7d-fable",
            "claude",
            PacingState::PushHard,
            96.0,
        );
        fable.group = Some("fable".to_string());
        assert!(
            format_prompt_target(&fable, now())
                .starts_with("- claude (default/7d · fable): 96% left")
        );

        let mut hub = bucket(
            "cliproxy:home:a:7d-fable",
            "cliproxy",
            PacingState::PushHard,
            96.0,
        );
        hub.account = "home:a".to_string();
        hub.group = Some("home · fable".to_string());
        assert!(format_prompt_target(&hub, now()).starts_with("- cliproxy (home:a/7d · fable): "));

        hub.group = Some("home".to_string());
        assert!(format_prompt_target(&hub, now()).starts_with("- cliproxy (home:a/7d): "));
    }

    #[test]
    fn test_template_save_load_reset_roundtrip() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested").join(PROMPT_TEMPLATE_FILE);

        let initial = load_prompt_template(&path).unwrap();
        assert!(!initial.custom);
        assert_eq!(initial.template, DEFAULT_PROMPT_TEMPLATE);

        save_prompt_template(&path, "Mine:\r\n{{targets}}\n\n\n").unwrap();
        let saved = load_prompt_template(&path).unwrap();
        assert!(saved.custom);
        assert_eq!(saved.template, "Mine:\n{{targets}}\n");

        assert!(save_prompt_template(&path, "  \n").is_err());
        assert!(save_prompt_template(&path, &"x".repeat(MAX_PROMPT_TEMPLATE_BYTES + 1)).is_err());
        assert_eq!(
            load_prompt_template(&path).unwrap().template,
            "Mine:\n{{targets}}\n"
        );

        assert!(reset_prompt_template(&path).unwrap());
        assert!(!reset_prompt_template(&path).unwrap());
        assert!(!load_prompt_template(&path).unwrap().custom);
    }

    #[test]
    fn test_blank_file_falls_back_to_default() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(PROMPT_TEMPLATE_FILE);
        std::fs::write(&path, "\n  \n").unwrap();
        assert!(!load_prompt_template(&path).unwrap().custom);
    }

    #[test]
    fn test_template_path_sits_next_to_config() {
        let p = prompt_template_path(Some(Path::new("/etc/ccstat/config.toml")));
        assert_eq!(p, PathBuf::from("/etc/ccstat").join(PROMPT_TEMPLATE_FILE));
        let bare = prompt_template_path(Some(Path::new("config.toml")));
        assert_eq!(bare, PathBuf::from(PROMPT_TEMPLATE_FILE));
        let default = prompt_template_path(None);
        assert_eq!(default.file_name().unwrap(), PROMPT_TEMPLATE_FILE);
        assert_eq!(
            default.parent().unwrap(),
            QuotaConfig::default_config_path().parent().unwrap()
        );
    }
}
