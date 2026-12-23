//! Atomic JSON snapshot cache with TTL validation.

use crate::types::{QUOTA_SCHEMA_VERSION, QuotaBucket, QuotaSnapshot};
use ccstat_core::error::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::debug;

/// On-disk cache layout: the snapshot plus, when present, the readings it withheld (hidden
/// accounts and cross-provider withheld, see `account::resolve_accounts`). Readers of the snapshot fields alone (such as
/// the Herdr extension) see the same document as before.
#[derive(Serialize)]
struct CacheFileRef<'a> {
    #[serde(flatten)]
    snapshot: &'a QuotaSnapshot,
    #[serde(skip_serializing_if = "<[QuotaBucket]>::is_empty")]
    withheld_buckets: &'a [QuotaBucket],
}

#[derive(Deserialize)]
struct CacheFile {
    #[serde(flatten)]
    snapshot: QuotaSnapshot,
    #[serde(default)]
    withheld_buckets: Vec<QuotaBucket>,
}

/// File-backed cache for [`QuotaSnapshot`].
#[derive(Debug, Clone)]
pub struct QuotaCache {
    path: PathBuf,
}

impl QuotaCache {
    /// Create a cache handle pointing at `path`.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Return the configured cache file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read a cached snapshot if it exists, matches schema version, and is within `ttl_secs`.
    pub fn read_fresh(&self, now: DateTime<Utc>, ttl_secs: u64) -> Option<QuotaSnapshot> {
        self.read_fresh_with_withheld(now, ttl_secs)
            .map(|(snapshot, _)| snapshot)
    }

    /// [`Self::read_fresh`], plus the withheld readings cached with the snapshot.
    pub fn read_fresh_with_withheld(
        &self,
        now: DateTime<Utc>,
        ttl_secs: u64,
    ) -> Option<(QuotaSnapshot, Vec<QuotaBucket>)> {
        if ttl_secs == 0 || !self.path.exists() {
            return None;
        }
        let raw = std::fs::read_to_string(&self.path).ok()?;
        let CacheFile {
            mut snapshot,
            withheld_buckets: mut withheld,
        } = match serde_json::from_str(&raw) {
            Ok(s) => s,
            Err(e) => {
                debug!(
                    "Ignoring unreadable quota cache {}: {e}",
                    self.path.display()
                );
                return None;
            }
        };

        if snapshot.schema_version != QUOTA_SCHEMA_VERSION {
            return None;
        }

        let age_secs = (now - snapshot.generated_at).num_seconds();
        if age_secs < 0 || age_secs > ttl_secs as i64 {
            return None;
        }

        snapshot.from_cache = true;
        for bucket in snapshot.buckets.iter_mut().chain(withheld.iter_mut()) {
            bucket.resets_in_secs = bucket.resets_at.map(|reset| (reset - now).num_seconds());
        }

        Some((snapshot, withheld))
    }

    /// Write `snapshot` atomically to disk.
    pub fn write(&self, snapshot: &QuotaSnapshot) -> Result<()> {
        self.write_with_withheld(snapshot, &[])
    }

    /// Write `snapshot` and the readings it withheld atomically to disk.
    pub fn write_with_withheld(
        &self,
        snapshot: &QuotaSnapshot,
        withheld: &[QuotaBucket],
    ) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let payload = serde_json::to_string_pretty(&CacheFileRef {
            snapshot,
            withheld_buckets: withheld,
        })?;
        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("quota-snapshot.json");
        let tmp_path = self
            .path
            .with_file_name(format!("{file_name}.tmp.{}", std::process::id()));
        std::fs::write(&tmp_path, payload)?;
        std::fs::rename(&tmp_path, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{PacingMetrics, PacingState, QuotaBucket, SuggestedAction};
    use chrono::{Duration, TimeZone};
    use tempfile::TempDir;

    fn sample_snapshot(generated_at: DateTime<Utc>, resets_at: DateTime<Utc>) -> QuotaSnapshot {
        QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at,
            stale_after_secs: 60,
            from_cache: false,
            buckets: vec![QuotaBucket {
                id: "codex:codex:7d".to_string(),
                provider: "codex".to_string(),
                account: "codex".to_string(),
                group: None,
                window_label: "7d".to_string(),
                window_minutes: Some(10080),
                used_pct: 10.0,
                remaining_pct: 90.0,
                resets_at: Some(resets_at),
                resets_in_secs: Some((resets_at - generated_at).num_seconds()),
                credits_balance: Some(100.0),
                plan_type: Some("pro".to_string()),
                source: "local_codex_jsonl".to_string(),
                fetched_at: generated_at,
                account_name: None,
                account_short: None,
                account_order: None,
                upstream_provider: None,
                account_key: None,
                reset_credits: None,
                pacing: PacingMetrics {
                    time_elapsed_pct: Some(20.0),
                    time_remaining_pct: Some(80.0),
                    surplus_pct: Some(10.0),
                    burn_multiplier_needed: Some(1.125),
                    state: PacingState::OnPace,
                    recommendation: "ok".to_string(),
                    suggested_action: SuggestedAction::Maintain,
                },
            }],
            alerts: vec![],
            provider_errors: vec![],
        }
    }

    #[test]
    fn test_cache_keeps_withheld_beside_the_snapshot() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("quota-snapshot.json");
        let cache = QuotaCache::new(path.clone());
        let t0 = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let snap = sample_snapshot(t0, t0 + Duration::days(6));
        let mut dup = snap.buckets[0].clone();
        dup.id = "dup".to_string();
        cache.write_with_withheld(&snap, &[dup]).unwrap();

        // The document still parses as a plain snapshot.
        let plain: QuotaSnapshot =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(plain.buckets.len(), 1);

        let (hit, dups) = cache
            .read_fresh_with_withheld(t0 + Duration::seconds(30), 60)
            .unwrap();
        assert_eq!(hit.buckets.len(), 1);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].id, "dup");
        assert_eq!(dups[0].resets_in_secs, Some(6 * 86_400 - 30));

        // A cache written without withheld has none.
        cache.write(&snap).unwrap();
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("withheld_buckets")
        );
        let (_, dups) = cache
            .read_fresh_with_withheld(t0 + Duration::seconds(30), 60)
            .unwrap();
        assert!(dups.is_empty());
    }

    #[test]
    fn test_cache_write_hit_and_ttl_expiry() {
        let dir = TempDir::new().unwrap();
        let cache = QuotaCache::new(dir.path().join("quota-snapshot.json"));

        let t0 = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let resets_at = t0 + Duration::days(6);
        let snap = sample_snapshot(t0, resets_at);
        cache.write(&snap).unwrap();

        // Hit within TTL and verify countdown refreshes relative to now
        let t1 = t0 + Duration::seconds(30);
        let hit = cache.read_fresh(t1, 60).expect("expected fresh cache hit");
        assert!(hit.from_cache);
        assert_eq!(
            hit.buckets[0].resets_in_secs,
            Some((resets_at - t1).num_seconds())
        );

        // Miss past TTL
        let t2 = t0 + Duration::seconds(61);
        assert!(cache.read_fresh(t2, 60).is_none());
    }

    #[test]
    fn test_corrupt_cache_returns_none() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("quota-snapshot.json");
        std::fs::write(&path, "{not valid json").unwrap();
        let cache = QuotaCache::new(path);
        assert!(cache.read_fresh(Utc::now(), 60).is_none());
    }
}
