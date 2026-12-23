//! Self-contained MCP App HTML renderer (`ui://ccstat/quota`) for T3 Code Nightly/Beta.

use ccstat_quota::QuotaSnapshot;
use serde::Serialize;

/// MCP App resource URI for the interactive Tokenmaxx Quota Dashboard.
pub const QUOTA_APP_URI: &str = "ui://ccstat/quota";

/// Required MIME type for T3 Code's MCP App sandboxed iframe renderer.
pub const MCP_APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// Escape JSON for safe inline embedding inside `<script>` tags.
pub fn safe_embed_json<T: Serialize>(value: &T) -> String {
    let raw = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out
}

/// Render a self-contained HTML5 MCP App dashboard for `ccstat_quota` / `ccstat_alerts`.
///
/// Uses T3 Code theme CSS custom properties (`--background`, `--foreground`, `--card`,
/// `--muted`, `--muted-foreground`, `--border`, `--chart-1`..`--chart-5`, `--warning`,
/// `--destructive`) with crisp dark fallbacks and zero external network dependencies.
pub fn render_quota_mcp_app_html(snapshot: &QuotaSnapshot) -> String {
    let embedded_snapshot = safe_embed_json(snapshot);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>ccstat · Tokenmaxx Quota</title>
<style>
  :root {{
    color-scheme: dark light;
    --bg: var(--background, #0e1015);
    --fg: var(--foreground, #eef2f7);
    --panel: var(--card, #161a22);
    --panel-alt: var(--muted, #1e2430);
    --text-dim: var(--muted-foreground, #96a0b5);
    --line: var(--border, #2a3140);
    --c-push: var(--warning, var(--chart-3, #f59e0b));
    --c-ok: var(--chart-2, #22c55e);
    --c-upgrade: var(--chart-1, #38bdf8);
    --c-warn: var(--destructive, var(--chart-5, #ef4444));
    --c-muted: #64748b;
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    padding: 14px;
    font-family: ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    background: var(--bg);
    color: var(--fg);
    font-size: 13px;
    line-height: 1.4;
  }}
  .wrap {{ display: flex; flex-direction: column; gap: 12px; }}
  .head {{
    display: flex; align-items: center; justify-content: space-between;
    gap: 10px; flex-wrap: wrap;
    padding: 10px 12px; border: 1px solid var(--line); border-radius: 10px;
    background: var(--panel);
  }}
  .title-row {{ display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }}
  .title {{ font-size: 15px; font-weight: 600; }}
  .pill {{
    display: inline-flex; align-items: center; gap: 5px;
    padding: 2px 8px; border-radius: 999px; font-size: 11px; font-weight: 700;
    background: var(--panel-alt); border: 1px solid var(--line);
  }}
  .pill.push_hard {{ color: var(--c-push); border-color: var(--c-push); }}
  .pill.upgrade_tier {{ color: var(--c-upgrade); border-color: var(--c-upgrade); }}
  .pill.on_pace {{ color: var(--c-ok); }}
  .pill.throttle, .pill.exhausted, .pill.blocked {{ color: var(--c-warn); border-color: var(--c-warn); }}
  .sub {{ font-size: 11.5px; color: var(--text-dim); margin-top: 2px; }}
  .actions {{ display: flex; gap: 6px; flex-wrap: wrap; }}
  button, a.btn {{
    appearance: none; cursor: pointer; text-decoration: none;
    border: 1px solid var(--line); border-radius: 7px;
    background: var(--panel-alt); color: var(--fg);
    padding: 5px 10px; font-size: 12px; font-weight: 500;
  }}
  button:hover, a.btn:hover {{ filter: brightness(1.12); }}
  a.btn.primary, button.primary {{
    background: var(--c-push); color: #111318; border-color: var(--c-push); font-weight: 600;
  }}
  .banner {{
    display: flex; align-items: center; justify-content: space-between;
    gap: 12px; flex-wrap: wrap;
    padding: 11px 12px; border-radius: 10px;
    border: 1px solid var(--c-push); background: var(--panel);
  }}
  .banner-title {{ font-weight: 700; color: var(--c-push); font-size: 13px; }}
  .banner-detail {{ color: var(--text-dim); font-size: 12px; margin-top: 2px; }}
  .grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 9px; }}
  .card {{
    display: flex; flex-direction: column; gap: 7px;
    padding: 10px 12px; border: 1px solid var(--line); border-radius: 9px;
    background: var(--panel);
  }}
  .card-top {{ display: flex; justify-content: space-between; align-items: baseline; gap: 8px; }}
  .prov {{ font-weight: 600; font-size: 13px; }}
  .win {{ font-size: 11px; color: var(--text-dim); }}
  .bar-track {{
    width: 100%; height: 7px; border-radius: 999px; background: var(--panel-alt); overflow: hidden;
  }}
  .bar-fill {{ height: 100%; border-radius: 999px; transition: width 0.25s ease; }}
  .meta-row {{ display: flex; justify-content: space-between; font-size: 11.5px; color: var(--text-dim); }}
  .rec {{ font-size: 11.5px; color: var(--text-dim); }}
  .warn-list {{
    padding: 8px 10px; border: 1px solid var(--c-warn); border-radius: 8px;
    background: var(--panel); font-size: 11.5px; color: var(--c-warn);
  }}
</style>
</head>
<body>
<div id="app" class="wrap"></div>
<script>
(() => {{
  const INITIAL_SNAPSHOT = {embedded_snapshot};
  const root = document.getElementById("app");
  let snapshot = INITIAL_SNAPSHOT;
  let copied = false;
  let refreshing = false;
  let statusNote = "";
  let rpcSeq = 1;
  const pendingRpc = new Map();

  function esc(val) {{
    return String(val ?? "").replace(/[&<>"']/g, (c) => (
      {{ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }}[c]
    ));
  }}

  function stateRank(st) {{
    switch (st) {{
      case "push_hard": return 5;
      case "exhausted": return 4;
      case "throttle": return 3;
      case "upgrade_tier": return 2;
      case "on_pace": return 1;
      default: return 0;
    }}
  }}

  function stateTag(st) {{
    switch (st) {{
      case "push_hard": return "PUSH!";
      case "upgrade_tier": return "UPGRADE";
      case "on_pace": return "OK";
      case "throttle": return "THROTTLE";
      case "exhausted": return "EMPTY";
      case "blocked": return "BLOCKED";
      case "stale": return "STALE";
      default: return "?";
    }}
  }}

  function stateColor(st) {{
    switch (st) {{
      case "push_hard": return "var(--c-push)";
      case "upgrade_tier": return "var(--c-upgrade)";
      case "on_pace": return "var(--c-ok)";
      case "throttle":
      case "blocked":
      case "exhausted": return "var(--c-warn)";
      default: return "var(--c-muted)";
    }}
  }}

  function formatCountdown(resetsAt, fallbackSecs) {{
    let secs = null;
    if (resetsAt) {{
      const ms = Date.parse(resetsAt);
      if (Number.isFinite(ms)) secs = Math.trunc((ms - Date.now()) / 1000);
    }}
    if (secs === null && typeof fallbackSecs === "number" && Number.isFinite(fallbackSecs)) {{
      secs = Math.trunc(fallbackSecs);
    }}
    if (secs === null) return "-";
    if (secs <= 0) return "now";
    if (secs < 3600) return `${{Math.floor(secs / 60)}}m`;
    if (secs < 86400) return `${{Math.floor(secs / 3600)}}h ${{Math.floor((secs % 3600) / 60)}}m`;
    return `${{Math.floor(secs / 86400)}}d ${{Math.floor((secs % 86400) / 3600)}}h`;
  }}

  function sortedBuckets(snap) {{
    return (Array.isArray(snap?.buckets) ? snap.buckets : [])
      .slice()
      .sort((a, b) => stateRank(b?.pacing?.state) - stateRank(a?.pacing?.state) || (b.remaining_pct || 0) - (a.remaining_pct || 0));
  }}

  function buildPrompt(buckets) {{
    const active = buckets.filter((b) => ["push_hard", "upgrade_tier"].includes(b?.pacing?.state));
    const list = active.length > 0 ? active : buckets.slice(0, 2);
    if (list.length === 0) return "Inspect quota via ccstat_quota before starting a flagship session.";
    const lines = list.slice(0, 3).map((b) =>
      `- ${{b.provider}} (${{b.account}}/${{b.window_label}}${{b.group ? ` · ${{b.group}}` : ""}}): ${{Math.round(b.remaining_pct)}}% left, resets in ${{formatCountdown(b.resets_at, b.resets_in_secs)}} — ${{b.pacing?.recommendation || b.pacing?.suggested_action || "push"}}`
    );
    return `Tokenmaxx window active — use highest-tier / fast mode on approved tasks before reset:\\n${{lines.join("\\n")}}`;
  }}

  function mapDeepLinkProvider(provider) {{
    switch (String(provider || "").toLowerCase()) {{
      case "codex": return "codex";
      case "antigravity": return "antigravity";
      case "claude":
      case "cliproxy": return "claude";
      default: return "";
    }}
  }}

  function buildDeepLink(topBucket, promptText) {{
    const url = new URL("t3code://new");
    url.searchParams.set("prompt", promptText.slice(0, 7800));
    const drv = mapDeepLinkProvider(topBucket?.provider);
    if (drv) url.searchParams.set("provider", drv);
    return url.toString();
  }}

  function notifyHostSize() {{
    try {{
      if (window.parent && window.parent !== window) {{
        window.parent.postMessage({{
          jsonrpc: "2.0",
          method: "ui/notifications/size-changed",
          params: {{ width: document.documentElement.scrollWidth, height: document.documentElement.scrollHeight }}
        }}, "*");
      }}
    }} catch {{}}
  }}

  function callHostRpc(method, params) {{
    if (!window.parent || window.parent === window) return Promise.reject(new Error("standalone"));
    const id = `ccstat-${{rpcSeq++}}`;
    return new Promise((resolve, reject) => {{
      const timer = setTimeout(() => {{
        pendingRpc.delete(id);
        reject(new Error("Host RPC timed out"));
      }}, 15000);
      pendingRpc.set(id, {{ resolve, reject, timer }});
      window.parent.postMessage({{ jsonrpc: "2.0", id, method, params }}, "*");
    }});
  }}

  window.addEventListener("message", (event) => {{
    const msg = event?.data;
    if (!msg || typeof msg !== "object") return;
    if (msg.id && pendingRpc.has(msg.id)) {{
      const entry = pendingRpc.get(msg.id);
      pendingRpc.delete(msg.id);
      clearTimeout(entry.timer);
      if (msg.error) entry.reject(new Error(msg.error.message || "RPC error"));
      else entry.resolve(msg.result);
      return;
    }}
    if (msg.method === "ui/notifications/tool-result" && msg.params?.structuredContent?.buckets) {{
      snapshot = msg.params.structuredContent;
      render();
    }}
    if (msg.method === "ui/notifications/host-context-changed" && msg.params?.styles?.variables) {{
      for (const [k, v] of Object.entries(msg.params.styles.variables)) {{
        if (typeof k === "string" && k.startsWith("--") && typeof v === "string") {{
          document.documentElement.style.setProperty(k, v);
        }}
      }}
    }}
  }});

  function render() {{
    const buckets = sortedBuckets(snapshot);
    const alerts = Array.isArray(snapshot?.alerts) ? snapshot.alerts : [];
    const errors = Array.isArray(snapshot?.provider_errors) ? snapshot.provider_errors : [];
    const push = buckets.filter((b) => ["push_hard", "upgrade_tier"].includes(b?.pacing?.state));
    const top = buckets[0] ?? null;
    const topState = top?.pacing?.state || "on_pace";
    const promptText = buildPrompt(buckets);
    const deepLink = buildDeepLink(push[0] || top, promptText);
    const topTag = top ? stateTag(topState) : "EMPTY";

    const cardsHtml = buckets.length === 0
      ? `<div class="card"><div class="prov">No active quota buckets discovered</div><div class="sub">Configure Codex, Antigravity, Z.ai, CLIProxyAPI, or Claude in ~/.config/ccstat/config.toml.</div></div>`
      : buckets.map((b) => {{
          const pct = Math.round(Math.max(0, Math.min(100, Number(b.remaining_pct) || 0)));
          const st = b?.pacing?.state || "unknown";
          const color = stateColor(st);
          const weekly = b.window_minutes === 10080 || b.window_label === "7d";
          const win = weekly ? "Weekly (7d)" : b.window_label;
          const resetDate = Date.parse(b.resets_at);
          const reset = weekly && Number.isFinite(resetDate)
            ? new Intl.DateTimeFormat(undefined, {{
                weekday: "short", month: "short", day: "numeric",
                hour: "numeric", minute: "2-digit", timeZoneName: "short",
              }}).format(resetDate)
            : formatCountdown(b.resets_at, b.resets_in_secs);
          const prov = !b.account || b.account === "default" || b.account === b.provider ? b.provider : `${{b.provider}}:${{b.account}}`;
          const grp = b.group ? ` · ${{b.group}}` : "";
          const surplus = typeof b.pacing?.surplus_pct === "number" ? ` · +${{Math.round(b.pacing.surplus_pct)}}% surplus` : "";
          return `
            <div class="card">
              <div class="card-top">
                <div><div class="prov">${{esc(prov)}}${{esc(grp)}}</div><div class="win">${{esc(win)}}${{b.plan_type ? ` (${{esc(b.plan_type)}})` : ""}}</div></div>
                <span class="pill ${{esc(st)}}">${{esc(stateTag(st))}}</span>
              </div>
              <div class="bar-track"><div class="bar-fill" style="width:${{pct}}%;background:${{color}}"></div></div>
              <div class="meta-row"><strong>${{pct}}% left</strong><span>resets ${{esc(reset)}}${{esc(surplus)}}</span></div>
              <div class="rec">${{esc(b?.pacing?.recommendation || "")}}</div>
            </div>`;
        }}).join("");

    const bannerHtml = push.length > 0 ? `
      <div class="banner">
        <div>
          <div class="banner-title">Tokenmaxx Window Ready (${{push.length}} surplus bucket${{push.length > 1 ? "s" : ""}})</div>
          <div class="banner-detail">${{esc(alerts[0]?.detail || push[0]?.pacing?.recommendation || "Push flagship / fast mode before reset.")}}</div>
        </div>
        <div class="actions">
          <button id="copy-btn">${{copied ? "Copied Prompt" : "Copy Prompt"}}</button>
          <a id="open-t3-btn" class="btn primary" href="${{esc(deepLink)}}">Launch Flagship Draft</a>
        </div>
      </div>` : "";

    const warningsHtml = errors.length > 0
      ? `<div class="warn-list">${{errors.map((e) => `<div>! ${{esc(e.provider)}}: ${{esc(e.message)}}</div>`).join("")}}</div>`
      : "";

    root.innerHTML = `
      <div class="head">
        <div>
          <div class="title-row">
            <span class="title">ccstat · Tokenmaxx Quota</span>
            <span class="pill ${{esc(topState)}}">${{esc(topTag)}}</span>
          </div>
          <div class="sub">${{buckets.length}} bucket(s) · ${{snapshot?.from_cache ? "cached" : "live"}} · ${{alerts.length}} alert(s)${{statusNote ? ` · ${{esc(statusNote)}}` : ""}}</div>
        </div>
        <div class="actions">
          <button id="refresh-btn">${{refreshing ? "Refreshing..." : "Refresh Live"}}</button>
        </div>
      </div>
      ${{bannerHtml}}
      <div class="grid">${{cardsHtml}}</div>
      ${{warningsHtml}}
    `;

    const refreshBtn = document.getElementById("refresh-btn");
    if (refreshBtn) {{
      refreshBtn.addEventListener("click", async () => {{
        refreshing = true;
        statusNote = "";
        render();
        try {{
          const res = await callHostRpc("tools/call", {{ name: "ccstat_quota", arguments: {{ no_cache: true }} }});
          if (res?.structuredContent?.buckets) {{
            snapshot = res.structuredContent;
            statusNote = "updated live";
          }}
        }} catch {{
          statusNote = "refresh requires agent tool turn";
        }} finally {{
          refreshing = false;
          render();
        }}
      }});
    }}

    const copyBtn = document.getElementById("copy-btn");
    if (copyBtn) {{
      copyBtn.addEventListener("click", async () => {{
        try {{
          await navigator.clipboard.writeText(promptText);
          copied = true;
          render();
        }} catch {{
          statusNote = "clipboard unavailable";
          render();
        }}
      }});
    }}

    const openBtn = document.getElementById("open-t3-btn");
    if (openBtn) {{
      openBtn.addEventListener("click", (e) => {{
        if (window.parent && window.parent !== window) {{
          e.preventDefault();
          window.parent.postMessage({{ jsonrpc: "2.0", method: "ui/open-link", params: {{ url: deepLink }} }}, "*");
        }}
      }});
    }}

    notifyHostSize();
  }}

  render();
  setInterval(render, 30000);
}})();
</script>
</body>
</html>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ccstat_quota::{
        PacingMetrics, PacingState, QUOTA_SCHEMA_VERSION, QuotaBucket, SuggestedAction,
    };
    use chrono::Utc;

    #[test]
    fn test_safe_embed_json_escapes_script_breakers() {
        let val = serde_json::json!({ "evil": "</script><img src=x>&\u{2028}\u{2029}" });
        let escaped = safe_embed_json(&val);
        assert!(!escaped.contains("</script>"));
        assert!(!escaped.contains('<'));
        assert!(!escaped.contains('>'));
        assert!(!escaped.contains('&'));
        assert!(escaped.contains("\\u003c/script\\u003e"));
    }

    #[test]
    fn test_render_quota_mcp_app_html_under_5mb_and_contains_t3_bridge() {
        let now = Utc::now();
        let snap = QuotaSnapshot {
            schema_version: QUOTA_SCHEMA_VERSION,
            generated_at: now,
            stale_after_secs: 60,
            from_cache: false,
            buckets: vec![QuotaBucket {
                id: "codex:default:5h".to_string(),
                provider: "codex".to_string(),
                account: "default".to_string(),
                group: None,
                window_label: "5h".to_string(),
                window_minutes: Some(300),
                used_pct: 10.0,
                remaining_pct: 90.0,
                resets_at: Some(now + chrono::Duration::minutes(30)),
                resets_in_secs: Some(1800),
                credits_balance: None,
                plan_type: Some("pro".to_string()),
                source: "mock".to_string(),
                fetched_at: now,
                account_name: None,
                account_short: None,
                account_order: None,
                upstream_provider: None,
                account_key: None,
                reset_credits: None,
                pacing: PacingMetrics {
                    time_elapsed_pct: Some(90.0),
                    time_remaining_pct: Some(10.0),
                    surplus_pct: Some(80.0),
                    burn_multiplier_needed: Some(4.0),
                    state: PacingState::PushHard,
                    recommendation: "</script> safe recommendation".to_string(),
                    suggested_action: SuggestedAction::PushFlagshipFast,
                },
            }],
            alerts: vec![],
            provider_errors: vec![],
        };

        let html = render_quota_mcp_app_html(&snap);
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.len() < 5 * 1024 * 1024);
        assert!(html.contains("ui/notifications/size-changed"));
        assert!(html.contains("ui/open-link"));
        assert!(html.contains("t3code://new"));
        // Embedded JSON must not create an extra closing script tag.
        assert_eq!(html.matches("</script>").count(), 1);
    }
}
