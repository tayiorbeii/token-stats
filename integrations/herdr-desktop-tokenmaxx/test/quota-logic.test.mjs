import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  alertDeliveryPlan,
  budgetWindow,
  buildKickoffPrompt,
  classifySummary,
  evaluateDesktopAlerts,
  formatCountdown,
  formatPctText,
  formatSidebarPills,
  snapshotOutlivedReset,
  isEstimateBucket,
  naturalCompare,
  ompService,
  parseQuotaSnapshot,
  shortProviderLabel,
  stateColorKey,
} from "../quota-logic.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const MOD_ROOT = path.resolve(__dirname, "..");

function sampleRawSnapshot(generatedAt = "2026-12-11T08:00:00Z") {
  return {
    schema_version: 1,
    generated_at: generatedAt,
    stale_after_secs: 60,
    from_cache: true,
    buckets: [
      {
        id: "antigravity:gemini-5h",
        provider: "antigravity",
        account: "default",
        group: "Gemini Models",
        window_label: "5h",
        window_minutes: 300,
        used_pct: 20,
        remaining_pct: 80,
        resets_at: "2026-12-11T10:30:00Z",
        resets_in_secs: 9000,
        plan_type: "pro",
        pacing: {
          state: "on_pace",
          recommendation: "antigravity on pace",
          suggested_action: "maintain",
        },
      },
      {
        id: "codex:default:5h",
        provider: "codex",
        account: "default",
        group: null,
        window_label: "5h",
        window_minutes: 300,
        used_pct: 12,
        remaining_pct: 88,
        resets_at: "2026-12-11T08:42:00Z",
        resets_in_secs: 2520,
        plan_type: "pro",
        pacing: {
          surplus_pct: 74,
          state: "push_hard",
          recommendation: "codex 5h has 88% left before reset in 42m; push flagship/fast",
          suggested_action: "push_flagship_fast",
        },
      },
    ],
    alerts: [
      {
        alert_id: "codex:default:5h:push_hard",
        bucket_id: "codex:default:5h",
        provider: "codex",
        account: "default",
        window_label: "5h",
        state: "push_hard",
        suggested_action: "push_flagship_fast",
        headline: "[PUSH!] codex 5h (88% left, resets in 42m)",
        detail: "codex 5h has 88% left before reset in 42m; push flagship/fast",
        remaining_pct: 88,
        resets_at: "2026-12-11T08:42:00Z",
        emitted_at: generatedAt,
      },
    ],
    provider_errors: [],
  };
}

test("mod.json and install script structure are valid", () => {
  const modJson = JSON.parse(fs.readFileSync(path.join(MOD_ROOT, "mod.json"), "utf8"));
  assert.equal(modJson.place, "none");
  assert.equal(modJson.overlay.kind, "window");
  assert.equal(modJson.overlay.key, budgetWindow({}).key, "the palette and the card open the same window");
  assert.ok(Array.isArray(modJson.palette));
  assert.ok(modJson.palette.some((p) => p.command === "mod.open"));
  assert.ok(modJson.palette.some((p) => p.command === "tokenmaxx.refresh"));

  const installStat = fs.statSync(path.join(MOD_ROOT, "install.sh"));
  assert.notEqual(installStat.mode & 0o111, 0, "install.sh must be executable");
});

test("budgetWindow reopens one window in place; minimize keeps the width restore returns to", () => {
  const target = { machine: "linux-box", ccstatBin: "/opt/ccstat" };
  const normal = budgetWindow(target);
  const expanded = budgetWindow(target, "expanded");
  assert.equal(normal.key, expanded.key);
  assert.ok(expanded.width > normal.width && expanded.height > normal.height);
  assert.deepEqual(normal.props, { view: "overlay", ccstatBin: "/opt/ccstat", machine: "linux-box", windowState: "normal" });

  const minFromExpanded = budgetWindow(target, "min", "expanded");
  assert.equal(minFromExpanded.width, expanded.width);
  assert.ok(minFromExpanded.height < 80);
  assert.equal(minFromExpanded.props.restoreState, "expanded");
  assert.equal(budgetWindow(target, "min").width, normal.width);

  // Unknown states fall back to normal; a raw bad machine passes through for the window to reject.
  assert.equal(budgetWindow(target, "toString").props.windowState, "normal");
  assert.equal(budgetWindow({ machine: 42 }).props.machine, 42);
});

test("parseQuotaSnapshot sorts by urgency, tracks staleness, and recalculates reset seconds", () => {
  const nowMs = Date.parse("2026-12-11T08:02:00Z");
  const snap = parseQuotaSnapshot(JSON.stringify(sampleRawSnapshot("2026-12-11T08:00:00Z")), nowMs);
  assert.equal(snap.is_fresh, false); // 120s > 60s
  assert.equal(snap.is_stale, false); // 120s <= 180s
  assert.equal(snap.buckets[0].id, "codex:default:5h");
  assert.equal(snap.buckets[0].resets_in_secs, 40 * 60); // recalculated against nowMs
  assert.equal(formatCountdown(999, "2026-12-11T08:42:00Z", nowMs), "40m");

  const veryOld = parseQuotaSnapshot(sampleRawSnapshot("2026-12-11T07:50:00Z"), nowMs);
  assert.equal(veryOld.is_stale, true);
});

test("classifySummary, formatSidebarPills, and buildKickoffPrompt prioritize surplus buckets", () => {
  const nowMs = Date.parse("2026-12-11T08:00:00Z");
  const snap = parseQuotaSnapshot(sampleRawSnapshot(), nowMs);
  const summary = classifySummary(snap, nowMs);
  assert.equal(summary.level, "warning");
  assert.equal(summary.badge, "PUSH! (1)");
  assert.match(summary.headline, /^PUSH! codex 5h \(88% · 42m\)$/);

  const pills = formatSidebarPills(snap, 2, nowMs);
  assert.equal(pills.length, 2);
  assert.equal(pills[0].label, "codex 5h");
  assert.equal(pills[0].colorKey, "ansi2");
  assert.equal(stateColorKey("exhausted"), "blocked");

  const prompt = buildKickoffPrompt(snap, nowMs);
  assert.match(prompt, /Tokenmaxx window active/);
  assert.match(prompt, /codex \(default\/5h\): 88% left, resets in 42m/);
});

test("evaluateDesktopAlerts handles cooldown, escalation, reset rollover, and dock badge", () => {
  const t0 = Date.parse("2026-12-11T08:00:00Z");
  const snap = parseQuotaSnapshot(sampleRawSnapshot(), t0);

  // First evaluation fires toast opening mod overlay
  const r1 = evaluateDesktopAlerts(snap, null, { nowMs: t0 });
  assert.equal(r1.newAlerts.length, 1);
  assert.equal(r1.toast.level, "warning");
  assert.equal(r1.toast.timeout, 8000);
  assert.deepEqual(r1.toast.action, { name: "mod.open", args: { name: "tokenmaxx" } });
  assert.equal(r1.sound, "done");
  assert.equal(r1.dockBadge, "MAX");

  // Inside cooldown -> suppressed toast, dockBadge persists
  const r2 = evaluateDesktopAlerts(snap, r1.nextState, { nowMs: t0 + 300_000 });
  assert.equal(r2.newAlerts.length, 0);
  assert.equal(r2.toast, null);
  assert.equal(r2.dockBadge, "MAX");

  // Escalate from upgrade_tier -> push_hard bypasses cooldown
  const upgradedFirst = {
    ...snap,
    alerts: [{ ...snap.alerts[0], state: "upgrade_tier", suggested_action: "upgrade_tier" }],
  };
  const baseUp = evaluateDesktopAlerts(upgradedFirst, null, { nowMs: t0 });
  const rEscalated = evaluateDesktopAlerts(snap, baseUp.nextState, { nowMs: t0 + 60_000 });
  assert.equal(rEscalated.newAlerts.length, 1);

  // Reset rollover bypasses cooldown
  const rolledSnap = {
    ...snap,
    alerts: [{ ...snap.alerts[0], resets_at: "2026-12-11T13:42:00Z" }],
  };
  const rRolled = evaluateDesktopAlerts(rolledSnap, r1.nextState, { nowMs: t0 + 120_000 });
  assert.equal(rRolled.newAlerts.length, 1);
});

test("estimate buckets are labelled /est and unknown percentages render n/a, never 0%", () => {
  const nowMs = Date.parse("2026-12-11T08:00:00Z");
  const raw = {
    schema_version: 1,
    generated_at: "2026-12-11T08:00:00Z",
    stale_after_secs: 60,
    buckets: [
      {
        id: "claude:local:5h",
        provider: "claude",
        account: "default",
        group: "local-est",
        window_label: "5h",
        remaining_pct: 80,
        used_pct: 20,
        plan_type: "est",
        source: "claude_local_5h_block_estimate",
        pacing: { state: "on_track" },
      },
      {
        id: "zai:default:7d",
        provider: "zai",
        account: "default",
        window_label: "7d",
        remaining_pct: null,
        used_pct: null,
        pacing: { state: "on_track" },
      },
    ],
    alerts: [],
    provider_errors: [],
  };

  const snap = parseQuotaSnapshot(raw, nowMs);
  const est = snap.buckets.find((b) => b.id === "claude:local:5h");
  const unknown = snap.buckets.find((b) => b.id === "zai:default:7d");
  assert.equal(est.is_estimate, true);
  assert.equal(shortProviderLabel(est), "claude/est");
  assert.equal(isEstimateBucket({ bucket_id: "claude:local:5h", provider: "claude" }), true);
  assert.equal(isEstimateBucket({ id: "cliproxy:acct:5h", provider: "cliproxy", account: "acct" }), false);

  assert.equal(unknown.remaining_pct, null);
  assert.equal(formatPctText(unknown.remaining_pct), "n/a");
  assert.equal(formatPctText(0), "0%");
  // Known values sort ahead of unknown ones.
  assert.equal(snap.buckets[snap.buckets.length - 1].id, "zai:default:7d");

  const pills = formatSidebarPills(snap, 3, nowMs);
  assert.deepEqual(
    pills.map((p) => `${p.label} ${p.pctText}`),
    ["claude/est 5h 80%", "zai 7d n/a"],
  );
});

test("model-scoped Claude windows are tagged so they differ from the all-models window", () => {
  assert.equal(shortProviderLabel({ provider: "claude", account: "default", window_label: "7d" }), "claude");
  assert.equal(
    shortProviderLabel({ provider: "claude", account: "default", group: "fable", window_label: "7d" }),
    "claude/fable",
  );
  assert.equal(
    shortProviderLabel({ provider: "claude", account: "default", group: "local-est", source: "claude_local_5h_block_estimate" }),
    "claude/est",
  );
});

test("sidebar pills show every account once, naming OMP logins claude A/B and codex", () => {
  const nowMs = Date.parse("2026-12-11T08:00:00Z");
  const b = (account, window_label, remaining_pct, state, group = null) => ({
    id: `omp:${account}:${window_label}${group ? `:${group}` : ""}`,
    provider: "omp",
    account,
    group,
    window_label,
    remaining_pct,
    pacing: { state },
  });
  const snap = parseQuotaSnapshot(
    {
      generated_at: "2026-12-11T08:00:00Z",
      buckets: [
        { id: "antigravity:gemini-5h", provider: "antigravity", account: "default", window_label: "5h", remaining_pct: 86, pacing: { state: "push_hard" } },
        { id: "antigravity:gemini-7d", provider: "antigravity", account: "default", window_label: "7d", remaining_pct: 90, pacing: { state: "push_hard" } },
        b("anthropic-99", "5h", 100, "upgrade_tier"),
        b("anthropic-99", "7d", 0, "exhausted", "fable"),
        b("anthropic-98", "5h", 87, "on_pace"),
        b("anthropic-98", "7d", 98, "on_pace"),
        b("openai-codex-91", "7d", 93, "on_pace"),
      ],
    },
    nowMs,
  );
  assert.deepEqual(
    formatSidebarPills(snap, 8, nowMs).map((p) => `${p.label} ${p.pctText}`),
    // Each account shows its most binding window: lowest remaining among equal states.
    ["agy 5h 86%", "claude B/fable 7d 0%", "claude A 5h 87%", "codex 7d 93%"],
  );
  // A lone login of a service gets no letter.
  assert.equal(shortProviderLabel(b("anthropic-98", "5h", 1, "on_pace"), [b("anthropic-98", "5h", 1, "on_pace")]), "claude");
});

test("account_name/account_short beat the A/B letters; null keeps old labels", () => {
  const omp = (account) => ({ provider: "omp", account, window_label: "5h" });
  const peers = [omp("anthropic-98"), omp("anthropic-99")];
  assert.equal(shortProviderLabel(omp("anthropic-98"), peers), "claude A");
  assert.equal(shortProviderLabel({ ...omp("anthropic-98"), account_name: null, account_short: null }, peers), "claude A");
  const named = { ...omp("anthropic-98"), account_name: "Work 1", account_short: "1" };
  assert.equal(shortProviderLabel(named, peers), "claude Work 1");
  assert.equal(shortProviderLabel(named, peers, { compact: true }), "claude 1");
  assert.equal(shortProviderLabel({ ...named, account_short: null }, peers, { compact: true }), "claude Work 1");
  assert.equal(shortProviderLabel({ ...named, group: "fable" }, peers), "claude Work 1/fable");
  // Non-OMP providers keep `provider:account`, or use the name when one is set.
  assert.equal(shortProviderLabel({ provider: "cliproxy", account: "x" }), "cpa:x");
  assert.equal(shortProviderLabel({ provider: "cliproxy", account: "x", account_name: "Hub" }), "cpa:Hub");
});

test("account_order sorts pills ahead of unordered accounts, ties keep current order", () => {
  const mk = (id, order) => ({
    id,
    provider: "omp",
    account: id,
    window_label: "5h",
    remaining_pct: 50,
    account_order: order,
    pacing: { state: "on_pace" },
  });
  const snap = { buckets: [mk("a", null), mk("b", 2), mk("c", 1), mk("d", null), mk("e", 2)] };
  assert.deepEqual(
    formatSidebarPills(snap, 5).map((p) => p.id),
    ["c", "b", "e", "a", "d"],
  );
  const unordered = { buckets: [mk("x", null), mk("y", null)] };
  assert.deepEqual(formatSidebarPills(unordered, 5).map((p) => p.id), ["x", "y"]);
});

function pillBucket(provider, account, window_label, remaining_pct, state, extra = {}) {
  return {
    id: `${provider}:${account}:${window_label}${extra.group ? `:${extra.group}` : ""}`,
    provider,
    account,
    window_label,
    remaining_pct,
    pacing: { state },
    ...extra,
  };
}

test("an account's pill prefers blocking states, then lowest remaining, then the shorter window", () => {
  const nowMs = Date.parse("2026-12-11T08:00:00Z");
  const snap = parseQuotaSnapshot(
    {
      generated_at: "2026-12-11T08:00:00Z",
      buckets: [
        // PushHard ranks first globally but must not hide an Exhausted window.
        pillBucket("codex", "default", "5h", 90, "push_hard"),
        pillBucket("codex", "default", "7d", 0, "exhausted"),
        // Equal warnings: the tighter window wins, not the looser one.
        pillBucket("zai", "default", "5h", 40, "throttle"),
        pillBucket("zai", "default", "7d", 20, "throttle"),
        // Equal state and remaining: the shorter window wins.
        pillBucket("kimi", "default", "7d", 50, "on_pace", { window_minutes: 10080 }),
        pillBucket("kimi", "default", "5h", 50, "on_pace", { window_minutes: 300 }),
        // Throttle beats PushHard; an unknown percentage loses to a known one.
        pillBucket("agy", "default", "5h", 95, "push_hard"),
        pillBucket("agy", "default", "7d", null, "throttle"),
        pillBucket("agy", "default", "1d", 60, "throttle"),
      ],
    },
    nowMs,
  );
  // The global ordering other code relies on is unchanged.
  assert.equal(snap.buckets[0].pacing.state, "push_hard");

  const labels = formatSidebarPills(snap, 8, nowMs).map((p) => `${p.label} ${p.pctText}`);
  assert.deepEqual(labels, ["agy 1d 60%", "codex 7d 0%", "zai 7d 20%", "kimi 5h 50%"]);
});

test("ompService splits at the last dash; upstreams may contain dashes, suffixes never do", () => {
  assert.equal(ompService("github-copilot-3"), "github-copilot");
  assert.equal(ompService("anthropic-h1a2b3c4d"), "anthropic");
  assert.equal(ompService("openai-codex-91"), "openai-codex");
  assert.equal(ompService("google-antigravity-work_2"), "google-antigravity");
  assert.equal(ompService("anthropic"), null);
  assert.equal(shortProviderLabel(pillBucket("omp", "github-copilot-3", "5h", 50, "on_pace")), "copilot");
  assert.equal(shortProviderLabel(pillBucket("omp", "anthropic-h1a2b3c4d", "5h", 50, "on_pace")), "claude");
});

test("naturalCompare orders numeric runs by value without Intl", () => {
  assert.ok(naturalCompare("2", "10") < 0);
  assert.ok(naturalCompare("anthropic-2", "anthropic-10") < 0);
  assert.deepEqual(["anthropic-10", "anthropic-9", "anthropic-1"].sort(naturalCompare), [
    "anthropic-1",
    "anthropic-9",
    "anthropic-10",
  ]);
  // Equal value: the shorter run first, in either argument order.
  assert.ok(naturalCompare("1", "01") < 0);
  assert.ok(naturalCompare("01", "1") > 0);
  assert.deepEqual(["x-01", "x-1"].sort(naturalCompare), ["x-1", "x-01"]);
  assert.equal(naturalCompare("a-1", "a-1"), 0);
  assert.ok(naturalCompare("h1a", "h1b") < 0);
  // Digits longer than Number precision still compare by value.
  assert.ok(naturalCompare("90071992547409919", "90071992547409920") < 0);

  // Letters follow numeric order: anthropic-2 is A, anthropic-10 is B.
  const peers = [
    pillBucket("omp", "anthropic-10", "5h", 50, "on_pace"),
    pillBucket("omp", "anthropic-2", "5h", 50, "on_pace"),
  ];
  assert.equal(shortProviderLabel(peers[1], peers), "claude A");
  assert.equal(shortProviderLabel(peers[0], peers), "claude B");
});

test("an OMP login is prefixed omp: only when a native bucket would share its label", () => {
  const nowMs = Date.parse("2026-12-11T08:00:00Z");
  const native = pillBucket("claude", "default", "5h", 70, "on_pace");
  const omp = pillBucket("omp", "anthropic-7", "5h", 60, "on_pace");
  const snap = parseQuotaSnapshot({ generated_at: "2026-12-11T08:00:00Z", buckets: [native, omp] }, nowMs);
  assert.deepEqual(
    formatSidebarPills(snap, 8, nowMs).map((p) => p.label),
    ["claude 5h", "omp:claude 5h"],
  );
  // Without a native Claude bucket the OMP login keeps the plain service name.
  assert.equal(shortProviderLabel(omp, [omp]), "claude");
  // A native bucket of another service does not trigger the prefix.
  assert.equal(shortProviderLabel(omp, [omp, pillBucket("codex", "default", "5h", 1, "on_pace")]), "claude");
  // agy (native antigravity) vs OMP google-antigravity also collide.
  const ompAgy = pillBucket("omp", "google-antigravity-1", "5h", 50, "on_pace");
  assert.equal(shortProviderLabel(ompAgy, [ompAgy, pillBucket("antigravity", "default", "5h", 1, "on_pace")]), "omp:agy");
});

test("accountLetters keeps OMP account labels distinct past Z", async () => {
  const { accountLetters, shortProviderLabel } = await import("../quota-logic.js");
  assert.deepEqual([0, 1, 25, 26, 27, 51, 52, 701, 702].map(accountLetters), [
    "A", "B", "Z", "AA", "AB", "AZ", "BA", "ZZ", "AAA",
  ]);
  const peers = Array.from({ length: 28 }, (_, i) => ({ provider: "omp", account: `anthropic-${i + 1}` }));
  const labels = peers.map((b) => shortProviderLabel(b, peers));
  assert.equal(new Set(labels).size, 28);
  assert.equal(labels[26], "claude AA");
  assert.equal(labels[27], "claude AB");
});

test("alertDeliveryPlan keeps the dock badge independent of toast ownership", () => {
  // Regression: `toastOwner: false` + `dockBadge: true` used to drop the badge.
  assert.deepEqual(alertDeliveryPlan({ toastOwner: false, dockBadge: true }), {
    evaluate: true,
    toast: false,
    badge: true,
  });
  assert.deepEqual(alertDeliveryPlan({ toastOwner: true, dockBadge: false }), {
    evaluate: true,
    toast: true,
    badge: false,
  });
  // Forced (Test Alert) still toasts on a non-owner.
  assert.equal(alertDeliveryPlan({ toastOwner: false, force: true }).toast, true);
  assert.equal(alertDeliveryPlan({ toastOwner: false, dockBadge: false }).evaluate, false);
  // Only a literal `true` opts into the badge.
  assert.equal(alertDeliveryPlan({ toastOwner: false, dockBadge: "yes" }).badge, false);

  const mainSrc = fs.readFileSync(path.join(MOD_ROOT, "main.js"), "utf8");
  assert.match(mainSrc, /alertDeliveryPlan\(/, "main.js must route alert delivery through alertDeliveryPlan");
  assert.match(mainSrc, /this\.lastDockBadge = undefined;/, "a new card must write (and so clear) the shared dock badge on its first evaluation");
});

test("one account seen through native Claude and OMP gets one pill", () => {
  const nowMs = Date.parse("2026-12-11T08:00:00Z");
  const bucket = (provider, account, window_label, remaining_pct, state) => ({
    id: `${provider}:${account}:${window_label}`,
    provider,
    account,
    account_key: "org:aaaaaaaaaaaa",
    window_label,
    remaining_pct,
    pacing: { state },
  });
  const pills = formatSidebarPills(
    {
      buckets: [
        bucket("omp", "anthropic-98", "5h", 60, "on_pace"),
        bucket("claude", "default", "7d", 0, "exhausted"),
      ],
    },
    8,
    nowMs,
  );
  assert.equal(pills.length, 1);
  assert.equal(pills[0].id, "claude:default:7d");
});

test("a cached snapshot whose window already reset is re-read", () => {
  const nowMs = Date.parse("2026-12-11T08:00:00Z");
  const snap = (resets_at) => ({ buckets: [{ id: "omp:anthropic-98:5h", resets_at }] });
  assert.equal(snapshotOutlivedReset(snap("2026-12-11T07:59:00Z"), nowMs), true);
  assert.equal(snapshotOutlivedReset(snap("2026-12-11T09:00:00Z"), nowMs), false);
  assert.equal(snapshotOutlivedReset(snap(null), nowMs), false);
  assert.equal(snapshotOutlivedReset(null, nowMs), false);
});
