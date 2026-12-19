//! Pi data loader
//!
//! Discovers and parses Pi session JSONL files from
//! `~/.pi/agent/sessions/{project}/{session_id}.jsonl`, plus transcripts that
//! agents write below a session, such as subagent runs in
//! `{project}/{session_id}/.../*.jsonl`. Nested usage is attributed to the
//! top-level session.

use async_trait::async_trait;
use ccstat_core::error::{CcstatError, Result};
use ccstat_core::provider::ProviderDataLoader;
use ccstat_core::types::{ISOTimestamp, ModelName, SessionId, TokenCounts, UsageEntry};
use chrono::DateTime;
use futures::stream::Stream;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::{debug, warn};

/// Data loader for Pi usage data.
pub struct DataLoader {
    sessions_dir: PathBuf,
}

#[async_trait]
impl ProviderDataLoader for DataLoader {
    async fn new() -> Result<Self> {
        let base = if let Ok(agent_dir) = std::env::var("PI_AGENT_DIR") {
            PathBuf::from(agent_dir)
        } else {
            dirs::home_dir()
                .ok_or_else(|| CcstatError::Config("Cannot determine home directory".into()))?
                .join(".pi")
                .join("agent")
        };

        let sessions_dir = base.join("sessions");
        if !sessions_dir.exists() {
            debug!(
                "Pi sessions directory not found: {}",
                sessions_dir.display()
            );
        }

        Ok(DataLoader { sessions_dir })
    }

    fn load_entries(&self) -> Pin<Box<dyn Stream<Item = Result<UsageEntry>> + Send + '_>> {
        Box::pin(async_stream::try_stream! {
            if !self.sessions_dir.exists() {
                return;
            }

            let mut jsonl_files = Vec::new();
            for entry in walkdir::WalkDir::new(&self.sessions_dir)
                .min_depth(2)
                .sort_by_file_name()
                .into_iter()
                .filter_map(|e| e.ok())
            {
                let path = entry.path().to_path_buf();
                if path.extension().is_some_and(|ext| ext == "jsonl") {
                    jsonl_files.push(path);
                }
            }

            debug!("Found {} Pi session files", jsonl_files.len());

            // A forked or relocated session copies earlier entries into another file.
            let mut seen = HashSet::new();
            for path in jsonl_files {
                let (project, session_id) = session_location(&self.sessions_dir, &path);

                let entries =
                    parse_session_file(&path, &session_id, project.as_deref(), &mut seen).await;
                match entries {
                    Ok(parsed) => {
                        for entry in parsed {
                            yield entry;
                        }
                    }
                    Err(e) => {
                        warn!("Failed to parse Pi session {}: {}", path.display(), e);
                    }
                }
            }
        })
    }
}

/// Project and session for a file under `sessions_dir`: the first two path
/// components, so a nested agent transcript counts toward its parent session.
fn session_location(sessions_dir: &Path, path: &Path) -> (Option<String>, String) {
    let mut parts = path
        .strip_prefix(sessions_dir)
        .unwrap_or(path)
        .components()
        .filter_map(|c| c.as_os_str().to_str());
    let project = parts.next().map(str::to_string);
    let session_id = parts
        .next()
        .map(|s| s.strip_suffix(".jsonl").unwrap_or(s).to_string())
        .unwrap_or_else(|| "unknown".to_string());
    (project, session_id)
}

// ---------------------------------------------------------------------------
// Entry schema
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PiEntry {
    /// Entry id, unique within a session; copies keep it along with the timestamp.
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(default)]
    message: Option<PiMessage>,
}

#[derive(Deserialize)]
struct PiMessage {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<PiUsage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PiUsage {
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    #[serde(default)]
    cache_read: u64,
    #[serde(default)]
    cache_write: u64,
    #[serde(default)]
    cost: Option<PiCost>,
}

#[derive(Deserialize)]
struct PiCost {
    #[serde(default)]
    total: Option<f64>,
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse one session file. `seen` holds `(entry id, timestamp)` pairs already
/// counted, so an entry copied into several files is counted once.
async fn parse_session_file(
    path: &PathBuf,
    session_id: &str,
    project: Option<&str>,
    seen: &mut HashSet<(String, String)>,
) -> Result<Vec<UsageEntry>> {
    let file = tokio::fs::File::open(path).await.map_err(|e| {
        CcstatError::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {}", path.display(), e),
        ))
    })?;
    let reader = BufReader::new(file);
    let mut lines = reader.lines();

    let mut entries = Vec::new();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }

        let entry: PiEntry = match serde_json::from_str(&line) {
            Ok(e) => e,
            Err(_) => continue,
        };

        let Some(message) = &entry.message else {
            continue;
        };

        // Only process assistant messages with usage data
        if message.role.as_deref() != Some("assistant") {
            continue;
        }
        let Some(usage) = &message.usage else {
            continue;
        };

        // Skip zero-token entries
        if usage.input == 0 && usage.output == 0 {
            continue;
        }

        let timestamp = entry
            .timestamp
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| ISOTimestamp::new(dt.to_utc()));

        let Some(timestamp) = timestamp else {
            continue;
        };

        if let (Some(id), Some(ts)) = (&entry.id, &entry.timestamp)
            && !seen.insert((id.clone(), ts.clone()))
        {
            continue;
        }

        // Add [pi] prefix to model name
        let model_name = message
            .model
            .as_deref()
            .map(|m| format!("[pi] {}", m))
            .unwrap_or_else(|| "[pi] unknown".to_string());

        let total_cost = usage.cost.as_ref().and_then(|c| c.total);

        entries.push(UsageEntry {
            session_id: SessionId::new(session_id.to_string()),
            timestamp,
            model: ModelName::new(model_name),
            tokens: TokenCounts::new(
                usage.input,
                usage.output,
                usage.cache_write,
                usage.cache_read,
            ),
            total_cost,
            project: project.map(|s| s.to_string()),
            instance_id: None,
        });
    }

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn make_pi_entry(
        ts: &str,
        role: &str,
        model: &str,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        cost: Option<f64>,
    ) -> String {
        let cost_json = match cost {
            Some(c) => format!(r#","cost":{{"total":{}}}"#, c),
            None => String::new(),
        };
        format!(
            r#"{{"timestamp":"{}","message":{{"role":"{}","model":"{}","usage":{{"input":{},"output":{},"cacheRead":{},"cacheWrite":{}{}}}}}}}"#,
            ts, role, model, input, output, cache_read, cache_write, cost_json
        )
    }

    #[tokio::test]
    async fn test_parse_assistant_entry() {
        let dir = TempDir::new().unwrap();
        let sessions_dir = dir.path().join("sessions");
        let project_dir = sessions_dir.join("my-project");
        std::fs::create_dir_all(&project_dir).unwrap();

        let session_file = project_dir.join("sess1.jsonl");
        let mut f = std::fs::File::create(&session_file).unwrap();
        writeln!(
            f,
            "{}",
            make_pi_entry(
                "2025-01-01T10:00:00Z",
                "assistant",
                "claude-opus-4",
                500,
                200,
                50,
                10,
                Some(0.05)
            )
        )
        .unwrap();

        let entries = parse_session_file(
            &session_file,
            "sess1",
            Some("my-project"),
            &mut HashSet::new(),
        )
        .await
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].model.as_str(), "[pi] claude-opus-4");
        assert_eq!(entries[0].tokens.input_tokens, 500);
        assert_eq!(entries[0].tokens.output_tokens, 200);
        assert_eq!(entries[0].tokens.cache_read_tokens, 50);
        assert_eq!(entries[0].tokens.cache_creation_tokens, 10);
        assert_eq!(entries[0].total_cost, Some(0.05));
        assert_eq!(entries[0].project.as_deref(), Some("my-project"));
    }

    #[tokio::test]
    async fn test_skip_non_assistant() {
        let dir = TempDir::new().unwrap();
        let sessions_dir = dir.path().join("sessions");
        let project_dir = sessions_dir.join("proj");
        std::fs::create_dir_all(&project_dir).unwrap();

        let session_file = project_dir.join("sess2.jsonl");
        let mut f = std::fs::File::create(&session_file).unwrap();
        // User message should be skipped
        writeln!(
            f,
            "{}",
            make_pi_entry(
                "2025-01-01T10:00:00Z",
                "user",
                "claude-opus-4",
                100,
                50,
                0,
                0,
                None
            )
        )
        .unwrap();
        // Assistant message should be included
        writeln!(
            f,
            "{}",
            make_pi_entry(
                "2025-01-01T10:01:00Z",
                "assistant",
                "claude-opus-4",
                200,
                100,
                0,
                0,
                None
            )
        )
        .unwrap();

        let entries = parse_session_file(&session_file, "sess2", Some("proj"), &mut HashSet::new())
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tokens.input_tokens, 200);
    }

    #[tokio::test]
    async fn test_model_prefix() {
        let dir = TempDir::new().unwrap();
        let sessions_dir = dir.path().join("sessions");
        let project_dir = sessions_dir.join("proj");
        std::fs::create_dir_all(&project_dir).unwrap();

        let session_file = project_dir.join("sess3.jsonl");
        let mut f = std::fs::File::create(&session_file).unwrap();
        writeln!(
            f,
            "{}",
            make_pi_entry(
                "2025-01-01T10:00:00Z",
                "assistant",
                "claude-sonnet-4",
                100,
                50,
                0,
                0,
                None
            )
        )
        .unwrap();

        let entries = parse_session_file(&session_file, "sess3", Some("proj"), &mut HashSet::new())
            .await
            .unwrap();
        assert_eq!(entries[0].model.as_str(), "[pi] claude-sonnet-4");
    }

    #[tokio::test]
    async fn test_no_dir() {
        let loader = DataLoader {
            sessions_dir: PathBuf::from("/tmp/nonexistent-pi-dir"),
        };
        let entries: Vec<_> = futures::StreamExt::collect::<Vec<_>>(loader.load_entries()).await;
        assert!(entries.is_empty());
    }

    /// One assistant entry with an id, as Pi and its forks write them.
    fn entry_with_id(id: &str, ts: &str, input: u64) -> String {
        format!(
            r#"{{"type":"message","id":"{id}","timestamp":"{ts}","message":{{"role":"assistant","model":"m","usage":{{"input":{input},"output":1}}}}}}"#
        )
    }

    fn write_lines(path: &Path, lines: &[String]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n")).unwrap();
    }

    async fn load_all(sessions_dir: PathBuf) -> Vec<UsageEntry> {
        let loader = DataLoader { sessions_dir };
        futures::StreamExt::collect::<Vec<_>>(loader.load_entries())
            .await
            .into_iter()
            .map(|e| e.unwrap())
            .collect()
    }

    #[tokio::test]
    async fn test_nested_agent_sessions_count_toward_parent() {
        let dir = TempDir::new().unwrap();
        let sessions = dir.path().join("sessions");
        let parent = sessions.join("proj").join("2025-01-01_s1.jsonl");
        write_lines(&parent, &[entry_with_id("a1", "2025-01-01T10:00:00Z", 100)]);
        // A subagent transcript one level down, and a deeper run directory.
        write_lines(
            &sessions
                .join("proj")
                .join("2025-01-01_s1")
                .join("Explore.jsonl"),
            &[entry_with_id("b1", "2025-01-01T10:01:00Z", 20)],
        );
        write_lines(
            &sessions
                .join("proj")
                .join("2025-01-01_s1")
                .join("run-uuid")
                .join("run-0")
                .join("session.jsonl"),
            &[entry_with_id("c1", "2025-01-01T10:02:00Z", 3)],
        );

        let entries = load_all(sessions).await;
        let input: u64 = entries.iter().map(|e| e.tokens.input_tokens).sum();
        assert_eq!(input, 123);
        assert!(
            entries
                .iter()
                .all(|e| e.session_id.as_str() == "2025-01-01_s1")
        );
        assert!(entries.iter().all(|e| e.project.as_deref() == Some("proj")));
    }

    #[tokio::test]
    async fn test_entry_copied_into_another_file_counts_once() {
        let dir = TempDir::new().unwrap();
        let sessions = dir.path().join("sessions");
        let original = entry_with_id("a1", "2025-01-01T10:00:00Z", 100);
        write_lines(
            &sessions.join("proj").join("s1.jsonl"),
            std::slice::from_ref(&original),
        );
        // A fork keeps the copied entry and adds its own; ids are only unique per session.
        write_lines(
            &sessions.join("proj").join("s2.jsonl"),
            &[original, entry_with_id("a1", "2025-01-02T09:00:00Z", 7)],
        );

        let entries = load_all(sessions).await;
        let input: u64 = entries.iter().map(|e| e.tokens.input_tokens).sum();
        assert_eq!(entries.len(), 2);
        assert_eq!(input, 107);
    }
}
