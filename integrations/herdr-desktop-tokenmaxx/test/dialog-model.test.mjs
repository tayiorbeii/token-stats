// The quota dialog's model: logins in a fixed order, model caps, verdicts, reset times.
// Wall-clock formatting is local time; pin it so the expected strings hold anywhere.
process.env.TZ = "UTC";

import assert from "node:assert/strict";
import test from "node:test";

import {
  buildNoDataDrawer,
  buildSummary,
  describeResetCredits,
  resetAvailableText,
  verdictVisible,
  buildVerdicts,
  compareHighlightIds,
  compareLabel,
  describeWindowVerdict,
  formatSidebarPills,
  formatDataAge,
  formatResetExact,
  formatResetsIn,
  groupQuotaByLogin,
  includedQuotaNote,
  loginScope,
  paceTickPct,
  parseQuotaSnapshot,
  shortProviderLabel,
  sharedTargetConflicts,
  snapshotIsStale,
  toastForSender,
  verdictStatusText,
  windowName,
  windowTooltip,
} from "../quota-logic.js";

const NOW = "2026-12-20T20:08:12Z";
const NOW_MS = Date.parse(NOW);

const omp = (account, key, name, short, order, window_label, remaining_pct, state, extra = {}) => ({
  id: `omp:${account}:${window_label}${extra.group ? `:${extra.group}` : ""}`,
  provider: "omp",
  account,
  account_key: key,
  account_name: name,
  account_short: short,
  account_order: order,
  group: null,
  window_label,
  window_minutes: window_label === "5h" ? 300 : 10_080,
  remaining_pct,
  plan_type: "Team 5x",
  pacing: { state },
  ...extra,
});
const work1 = (...a) => omp("anthropic-98", "org:0000000000a1", "Work 1", "1", 1, ...a);
const work2 = (...a) => omp("anthropic-99", "org:0000000000b2", "Work 2", "2", 2, ...a);
const agy = (id, group, window_label, remaining_pct, state, resets_at) => ({
  id: `antigravity:${id}`,
  provider: "antigravity",
  account: "default",
  group,
  window_label,
  window_minutes: window_label === "5h" ? 300 : 10_080,
  remaining_pct,
  ...(resets_at ? { resets_at } : {}),
  pacing: { state },
});

// The 12 buckets ccstat reported on 2026-12-20 (two Claude Team logins with Fable caps,
// Codex, Antigravity's two pools, Copilot's monthly premium requests).
function realisticBuckets() {
  return [
    agy("3p-5h", "Claude and GPT models", "5h", 100, "unknown"),
    agy("gemini-5h", "Gemini Models", "5h", 89.75, "upgrade_tier", "2026-12-20T22:41:30Z"),
    agy("3p-weekly", "Claude and GPT models", "7d", 100, "unknown"),
    agy("gemini-weekly", "Gemini Models", "7d", 81.19, "on_pace", "2026-12-25T15:52:41Z"),
    work1("5h", 40, "push_hard", { resets_at: "2026-12-20T20:20:00Z", pacing: { state: "push_hard", time_remaining_pct: 3.93 } }),
    work1("7d", 73, "on_pace", { resets_at: "2026-12-27T08:00:00Z" }),
    work1("7d", 75, "on_pace", { group: "fable", resets_at: "2026-12-27T08:00:00Z" }),
    work2("5h", 100, "on_pace", { resets_at: "2026-12-21T00:40:00Z" }),
    work2("7d", 13, "on_pace", { resets_at: "2026-12-22T08:00:00Z" }),
    work2("7d", 0, "exhausted", { group: "fable", resets_at: "2026-12-22T08:00:00Z" }),
    {
      id: "omp:github-copilot-48:copilot:premium",
      provider: "omp",
      account: "github-copilot-48",
      window_label: "Monthly",
      remaining_pct: 98.53,
      plan_type: "individual",
      resets_at: "2027-01-01T00:00:00Z",
      pacing: { state: "unknown" },
    },
    {
      id: "omp:openai-codex-91:primary",
      provider: "omp",
      account: "openai-codex-91",
      account_key: "org:0000000000c3",
      window_label: "7d",
      window_minutes: 10_080,
      remaining_pct: 62,
      plan_type: "self_serve_business_prolite",
      resets_at: "2026-12-26T21:50:23Z",
      pacing: { state: "on_pace" },
    },
  ];
}

const snapshotOf = (buckets) =>
  parseQuotaSnapshot({ generated_at: NOW, from_cache: true, buckets, alerts: [] }, NOW_MS);

const outline = (snapshot) =>
  groupQuotaByLogin(snapshot).logins.map((login) => ({
    title: login.title,
    plan: login.plan,
    rows: login.rows.map((r) =>
      [r.label, r.pool, ...r.caps.map((c) => `cap:${c.model}`)].filter(Boolean).join(" "),
    ),
  }));

test("labels CLIProxy logins by their upstream services and distinguishes peers without exposing login IDs", () => {
  const proxy = (upstream_provider, account) => ({
    id: `cliproxy:${account}:7d`,
    provider: "cliproxy",
    upstream_provider,
    account,
    group: "Demo Hub",
    window_label: "7d",
    window_minutes: 10_080,
    remaining_pct: 95,
    resets_at: "2026-12-22T20:00:00Z",
    pacing: { state: "push_hard" },
  });
  const snapshot = snapshotOf([
    proxy("codex", "demo-hub:internal-a"),
    proxy("claude", "demo-hub:internal-a:2"),
    proxy("claude", "demo-hub:internal-b"),
  ]);

  const titles = ["CLIProxy Claude Demo Hub A", "CLIProxy Claude Demo Hub B", "CLIProxy Codex Demo Hub"];
  assert.deepEqual(groupQuotaByLogin(snapshot).logins.map((row) => row.title).sort(), titles);
  assert.deepEqual(buildVerdicts(snapshot, NOW_MS).useNow.map((row) => row.title).sort(), titles.map((title) => `${title} · Week`));
  const codex = snapshot.buckets.find((bucket) => bucket.upstream_provider === "codex");
  assert.equal(shortProviderLabel({ bucket_id: codex.id }, snapshot.buckets), "cpa:codex Demo Hub");
  assert.deepEqual(formatSidebarPills(snapshot, 3, NOW_MS).map((row) => row.label).sort(), [
    "cpa:claude Demo Hub A 7d",
    "cpa:claude Demo Hub B 7d",
    "cpa:codex Demo Hub 7d",
  ]);
});

test("a blocked Gemini session stays in the breakdown but offers no push advice", () => {
  const snapshot = snapshotOf([
    agy("gemini-5h", "Gemini Models", "5h", 95.8, "blocked", "2026-12-20T22:00:00Z"),
    agy("gemini-weekly", "Gemini Models", "7d", 0.176, "exhausted", "2026-12-25T15:00:00Z"),
  ]);

  const verdicts = buildVerdicts(snapshot, NOW_MS);
  assert.deepEqual(verdicts.useNow, []);
  assert.deepEqual(verdicts.easeOff.map((row) => row.title), ["Antigravity Gemini · Week"]);
  assert.equal(groupQuotaByLogin(snapshot).logins[0].rows.length, 2);
});

test("logins come in a fixed order with model caps under their login window", () => {
  assert.deepEqual(outline(snapshotOf(realisticBuckets())), [
    { title: "Claude Work 1", plan: "Team 5x", rows: ["5 hours", "Week cap:Fable"] },
    { title: "Claude Work 2", plan: "Team 5x", rows: ["5 hours", "Week cap:Fable"] },
    // A lone login's upstream org/plan id is not a name.
    { title: "Codex", plan: "self_serve_business_prolite", rows: ["Week"] },
    { title: "Antigravity", plan: null, rows: ["5 hours Gemini", "Week Gemini"] },
    { title: "Copilot", plan: "individual", rows: ["Month"] },
  ]);
});

test("the order never depends on the numbers", () => {
  const flipped = realisticBuckets()
    .reverse()
    .map((b) => ({ ...b, remaining_pct: 100 - b.remaining_pct, pacing: { state: "exhausted" } }));
  assert.deepEqual(
    outline(snapshotOf(flipped)).map((l) => l.title),
    ["Claude Work 1", "Claude Work 2", "Codex", "Antigravity", "Copilot"],
  );
});

test("windows without reset data go into a drawer that lists each window", () => {
  const { noData } = groupQuotaByLogin(snapshotOf(realisticBuckets()));
  assert.deepEqual(buildNoDataDrawer(noData), {
    count: 2,
    label: "2 windows without reset data",
    items: ["Antigravity · Claude and GPT (5 hours, Week)"],
  });
  assert.equal(buildNoDataDrawer([{ loginTitle: "Codex", pool: null, label: "Week" }]).label, "1 window without reset data");
  assert.equal(buildNoDataDrawer([]), null);
});

test("verdicts come from ccstat's pacing state, with a plain reason and the raw key in the tip", () => {
  const verdicts = buildVerdicts(snapshotOf(realisticBuckets()), NOW_MS);
  assert.deepEqual(verdicts.useNow, [
    {
      id: "omp:anthropic-98:5h",
      state: "push_hard",
      title: "Claude Work 1 · 5 hours",
      detail: "40% left · resets in 11m",
      reason: "ahead of 5-hour pace",
      tip: "Resets 20:20 · ccstat: push_hard",
      loginKey: "claude|org:0000000000a1",
      left: "40% left · 11m",
    },
    {
      id: "antigravity:gemini-5h",
      state: "upgrade_tier",
      title: "Antigravity Gemini · 5 hours",
      detail: "90% left · resets in 2h 33m",
      reason: "far under 5-hour pace, room for a bigger model",
      tip: "Resets 22:41 · ccstat: upgrade_tier",
      loginKey: "antigravity|antigravity:default",
      left: "90% left · 2h 33m",
    },
  ]);
  assert.deepEqual(verdicts.easeOff, []);
  // An empty Fable cap is not an empty login; the reason names the other seat's tradeoff.
  assert.deepEqual(verdicts.modelCap, [
    {
      id: "omp:anthropic-99:7d:fable",
      state: "exhausted",
      model: "Fable",
      title: "Fable on Work 2",
      detail: "Capped · resets in 1d 11h · other models still available",
      reason: "Work 1 Fable has 75% left, but its 5h window is at 40% (resets in 11m).",
      tip: "Resets Tue 08:00 · ccstat: exhausted",
      loginKey: "claude|org:0000000000b2",
      left: "0% left · 1d 11h",
    },
  ]);
});

test("a cap never claims other models are fine when the seat's account windows are empty", () => {
  const buckets = realisticBuckets().map((b) =>
    b.id === "omp:anthropic-99:7d" ? { ...b, remaining_pct: 0, pacing: { state: "exhausted" } } : b,
  );
  assert.equal(buildVerdicts(snapshotOf(buckets), NOW_MS).modelCap[0].detail, "Capped · resets in 1d 11h");
});

test("a cap with no other seat to fall back on says so", () => {
  const buckets = realisticBuckets().filter((b) => b.id !== "omp:anthropic-98:7d:fable");
  assert.equal(
    buildVerdicts(snapshotOf(buckets), NOW_MS).modelCap[0].reason,
    "No other login has Fable quota left.",
  );
});

test("an empty or throttled login window is an ease-off verdict; its empty cap stays a cap", () => {
  const buckets = realisticBuckets().map((b) => {
    if (b.id === "omp:anthropic-99:7d") return { ...b, remaining_pct: 0, pacing: { state: "exhausted" } };
    if (b.id === "omp:openai-codex-91:primary") return { ...b, pacing: { state: "throttle" } };
    return b;
  });
  const verdicts = buildVerdicts(snapshotOf(buckets), NOW_MS);
  assert.deepEqual(
    verdicts.easeOff.map((v) => `${v.title}: ${v.detail} · ${v.reason}`),
    [
      "Claude Work 2 · Week: 0% left · resets in 1d 11h · window is empty",
      "Codex · Week: 62% left · resets in 6d 1h · burning faster than weekly pace",
    ],
  );
  assert.deepEqual(
    verdicts.modelCap.map((v) => v.detail),
    ["Capped · resets in 1d 11h"],
  );
});

test("comparing a model highlights its cap rows on every login and nothing else", () => {
  const { logins } = groupQuotaByLogin(snapshotOf(realisticBuckets()));
  assert.deepEqual(
    [...compareHighlightIds(logins, "Fable")].sort(),
    ["omp:anthropic-98:7d:fable", "omp:anthropic-99:7d:fable"],
  );
  assert.equal(compareHighlightIds(logins, null).size, 0);
  assert.equal(compareHighlightIds(logins, "Opus").size, 0);
  assert.equal(compareLabel("Fable"), "Compare Fable allowances");
});

test("row verdicts are plain words with ccstat's key kept for the tooltip", () => {
  const v = (state, opts) => describeWindowVerdict({ pacing: { state } }, opts);
  assert.deepEqual(
    ["push_hard", "upgrade_tier", "on_pace", "throttle", "exhausted", "unknown"].map((s) => v(s).text),
    ["Use now", "Use now", "On pace", "Ease off", "Empty", "No pace"],
  );
  assert.equal(v("exhausted", { isCap: true }).text, "Capped");
  assert.equal(v("push_hard").tip, "ccstat: push_hard");
  assert.equal(v("push_hard").colorKey, "ansi2");
  assert.equal(v("exhausted").colorKey, "blocked");
});

test("Command Code (OMP login) sorts with the others, is named plainly and never reads as a hard stop", () => {
  const cc = (label, remaining_pct, state) => ({
    id: `omp:commandcode-102:${label}`,
    provider: "omp",
    account: "commandcode-102",
    window_label: label,
    window_minutes: label === "5h" ? 300 : 10_080,
    remaining_pct,
    resets_at: "2026-12-20T22:00:00Z",
    pacing: { state },
  });
  const snapshot = snapshotOf([cc("5h", 0, "exhausted"), cc("7d", 40, "on_pace"), ...realisticBuckets()]);
  const { logins } = groupQuotaByLogin(snapshot);
  assert.equal(logins.at(-1).title, "Command Code");
  assert.deepEqual(logins.slice(0, 5).map((l) => l.family), ["claude", "claude", "codex", "antigravity", "copilot"]);
  assert.equal(shortProviderLabel(cc("5h", 0, "exhausted")), "cmd");

  const capped = snapshot.buckets.find((b) => b.id === "omp:commandcode-102:5h");
  assert.equal(includedQuotaNote(capped), "Included quota capped · extra credits may be used");
  const verdict = describeWindowVerdict(capped);
  assert.equal(verdict.text, "Capped");
  assert.equal(verdict.note, "Included quota capped · extra credits may be used");
  assert.equal(
    buildVerdicts(snapshot, NOW_MS).easeOff.find((v) => v.id === capped.id).reason,
    "Included quota capped · extra credits may be used",
  );
  // Other services' empty windows stay ordinary empty windows.
  const codexEmpty = { ...capped, account: "openai-codex-1", id: "omp:openai-codex-1:5h" };
  assert.equal(includedQuotaNote(codexEmpty), null);
  assert.equal(describeWindowVerdict(codexEmpty).text, "Empty");
});

test("Claude groups: `<group> · <model>` is a cap of `<group>`; estimates and pools are not caps", () => {
  const claude = (id, group, extra = {}) => ({
    id: `claude:home:${id}`,
    provider: "claude",
    account: "home",
    group,
    window_label: "7d",
    window_minutes: 10_080,
    remaining_pct: 50,
    resets_at: "2026-12-22T08:00:00Z",
    pacing: { state: "on_pace" },
    ...extra,
  });
  const snapshot = snapshotOf([
    claude("7d", "Home"),
    claude("7d-opus", "Home · opus"),
    claude("local:5h", "local-est", { window_label: "5h", window_minutes: 300, source: "claude_local_5h_block_estimate" }),
  ]);
  assert.deepEqual(outline(snapshot), [
    { title: "Claude home", plan: null, rows: ["5 hours estimate", "Week Home cap:Opus"] },
  ]);
});

test("reset times: countdown first, exact local time for the tooltip", () => {
  assert.equal(formatResetExact(null, "2026-12-20T21:37:00Z", NOW_MS), "21:37");
  assert.equal(formatResetExact(null, "2026-12-22T09:14:00Z", NOW_MS), "Tue 09:14");
  assert.equal(formatResetExact(null, "2027-01-01T00:00:00Z", NOW_MS), "Jan 1 00:00");
  assert.equal(formatResetExact(5_340, null, NOW_MS), "21:37");
  assert.equal(formatResetExact(null, null, NOW_MS), null);
  assert.equal(formatResetsIn({ resets_at: "2026-12-20T21:37:00Z" }, NOW_MS), "resets in 1h 28m");
  assert.equal(formatResetsIn({ resets_at: "2026-12-24T01:08:17Z" }, NOW_MS), "resets in 3d 5h");
  assert.equal(formatResetsIn({ resets_at: "2026-12-20T20:08:42Z" }, NOW_MS), "resets in <1m");
  assert.equal(formatResetsIn({ resets_at: "2026-12-20T20:00:00Z" }, NOW_MS), "resets now");
  assert.equal(formatResetsIn({ resets_at: null }, NOW_MS), "no reset");
  assert.equal(
    windowTooltip({ resets_at: "2026-12-25T10:52:00Z", pacing: { state: "push_hard" } }, NOW_MS),
    "Resets Fri 10:52 · ccstat: push_hard",
  );
  assert.equal(windowTooltip({}, NOW_MS), "");
});

test("window names and the even-pace tick", () => {
  assert.deepEqual(
    [{ window_label: "5h", window_minutes: 300 }, { window_label: "7d" }, { window_label: "Monthly" }, { window_label: "spend-cap" }].map(windowName),
    ["5 hours", "Week", "Month", "spend-cap"],
  );
  // ccstat's own time-left share wins; otherwise it follows from the reset and the window length.
  assert.equal(paceTickPct({ pacing: { time_remaining_pct: 21.3 } }, NOW_MS), 21.3);
  assert.equal(
    paceTickPct({ window_minutes: 300, resets_at: "2026-12-20T21:23:12Z", pacing: {} }, NOW_MS),
    25,
  );
  assert.equal(paceTickPct({ window_label: "Monthly", pacing: {} }, NOW_MS), null);
});

test("data age says live for a fresh uncached read, else how old it is", () => {
  assert.equal(formatDataAge({ generated_at: NOW, from_cache: false }, NOW_MS + 10_000), "live");
  assert.equal(formatDataAge({ generated_at: NOW, from_cache: true }, NOW_MS + 10_000), "updated just now");
  assert.equal(formatDataAge({ generated_at: NOW, from_cache: true }, NOW_MS + 150_000), "updated 2 min ago");
  assert.equal(formatDataAge(null, NOW_MS), "");
});

test("a native Claude model cap stays a cap when its all-models window is missing", () => {
  const snapshot = snapshotOf([
    {
      id: "claude:default:7d-opus",
      provider: "claude",
      account: "default",
      group: "opus",
      window_label: "7d",
      window_minutes: 10_080,
      remaining_pct: 0,
      resets_at: "2026-12-22T08:00:00Z",
      pacing: { state: "exhausted" },
    },
  ]);
  const verdicts = buildVerdicts(snapshot, NOW_MS);
  assert.deepEqual(verdicts.easeOff, []);
  assert.deepEqual(verdicts.modelCap.map((v) => v.title), ["Opus on Claude"]);
  assert.equal(verdicts.modelCap[0].detail.includes("other models still available"), false);
});

test("advice waits for current readings: old snapshots and reset windows give none", () => {
  const push = (id, resetsAt) => ({
    id,
    provider: "codex",
    account: "default",
    window_label: "5h",
    window_minutes: 300,
    remaining_pct: 80,
    resets_at: resetsAt,
    pacing: { state: "push_hard" },
  });
  const snapshot = snapshotOf([push("codex:default:5h", "2026-12-20T21:00:00Z")]);
  assert.equal(buildVerdicts(snapshot, NOW_MS).useNow.length, 1);
  // Parsed fresh, rendered ten minutes later after refreshes failed.
  const later = NOW_MS + 10 * 60_000;
  assert.equal(snapshotIsStale(snapshot, later), true);
  const stale = buildVerdicts(snapshot, later);
  assert.deepEqual([stale.useNow, stale.status], [[], "stale"]);
  assert.match(verdictStatusText(stale), /out of date/);
  // A window whose reset has passed gives no advice even while the snapshot is current.
  const elapsed = buildVerdicts(snapshotOf([push("codex:default:5h", "2026-12-20T20:00:00Z")]), NOW_MS);
  assert.deepEqual([elapsed.useNow, elapsed.status], [[], "quiet"]);
  assert.equal(verdictStatusText(elapsed), "Nothing to act on right now.");
});

test("the on-pace line needs windows that report on pace", () => {
  const empty = buildVerdicts(snapshotOf([]), NOW_MS);
  assert.equal(empty.status, "empty");
  assert.equal(verdictStatusText(empty), null);
  const unknown = buildVerdicts(
    snapshotOf([{ id: "c:1", provider: "copilot", account: "a", window_label: "Monthly", resets_at: "2027-01-01T00:00:00Z", pacing: { state: "unknown" } }]),
    NOW_MS,
  );
  assert.equal(verdictStatusText(unknown), "Nothing to act on right now.");
  const fine = buildVerdicts(
    snapshotOf([{ id: "c:1", provider: "copilot", account: "a", window_label: "Monthly", resets_at: "2027-01-01T00:00:00Z", pacing: { state: "on_pace" } }]),
    NOW_MS,
  );
  assert.equal(verdictStatusText(fine), "Nothing to act on: every window is on pace.");
});

test("other models are vouched for only on a current shared window with no other cap out", () => {
  const row = (id, group, state, remaining) => ({
    id: `claude:home:${id}`,
    provider: "claude",
    account: "home",
    group,
    window_label: "7d",
    window_minutes: 10_080,
    remaining_pct: remaining,
    resets_at: "2026-12-22T08:00:00Z",
    pacing: { state },
  });
  const capDetail = (buckets) => buildVerdicts(snapshotOf(buckets), NOW_MS).modelCap.map((v) => v.detail);
  assert.match(capDetail([row("7d", null, "on_pace", 40), row("7d-opus", "opus", "exhausted", 0)])[0], /other models still available/);
  assert.doesNotMatch(capDetail([row("7d", null, "stale", 40), row("7d-opus", "opus", "exhausted", 0)])[0], /other models still available/);
  const both = capDetail([
    row("7d", null, "on_pace", 40),
    row("7d-opus", "opus", "exhausted", 0),
    row("7d-sonnet", "sonnet", "exhausted", 0),
  ]);
  assert.equal(both.some((d) => d.includes("other models still available")), false);
});

test("a login's name and order do not follow its most urgent window", () => {
  const twin = (provider, account, state) => ({
    id: `${provider}:${account}:5h`,
    provider,
    account,
    account_key: "org:000000000aaa",
    window_label: provider === "omp" ? "5h-omp" : "5h",
    window_minutes: 300,
    remaining_pct: 50,
    resets_at: "2026-12-20T22:00:00Z",
    pacing: { state },
  });
  const other = { ...twin("omp", "anthropic-2", "on_pace"), account_key: "org:000000000bbb", id: "omp:anthropic-2:5h" };
  const titles = (a, b) => groupQuotaByLogin(snapshotOf([twin("claude", "default", a), twin("omp", "anthropic-1", b), other])).logins.map((l) => l.title);
  assert.deepEqual(titles("push_hard", "on_pace"), titles("on_pace", "push_hard"));
  // A configured name shows for a lone OMP login even without a badge or order.
  const named = groupQuotaByLogin(snapshotOf([{ ...twin("omp", "anthropic-1", "on_pace"), account_name: "Work" }]));
  assert.equal(named.logins[0].title, "Claude Work");
});

test("a toast whose sender cannot vouch for the dialog target loses its click action", () => {
  const toast = { title: "[box-a] Quota", body: "b", action: { name: "mod.open", args: { name: "tokenmaxx" } } };
  assert.equal(toastForSender(toast, { opensSharedTarget: true }), toast);
  const dialogToast = toastForSender(toast, { opensSharedTarget: false });
  assert.equal("action" in dialogToast, false);
  assert.equal(dialogToast.title, "[box-a] Quota");
  assert.equal(toastForSender(null), null);
});

test("only another live sidebar's different target makes a sidebar toast unclickable", () => {
  const mine = { machine: "box-a", ccstatBin: "ccstat" };
  const now = NOW_MS;
  assert.equal(sharedTargetConflicts(null, mine, now), false);
  assert.equal(sharedTargetConflicts({ machine: "box-a", ccstatBin: null, seenAt: now - 1_000 }, mine, now), false);
  assert.equal(sharedTargetConflicts({ machine: "box-b", ccstatBin: null, seenAt: now - 1_000 }, mine, now), true);
  assert.equal(sharedTargetConflicts({ machine: null, ccstatBin: null, seenAt: now - 1_000 }, mine, now), true);
  // A stamp nobody refreshed is from a removed sidebar or an earlier session.
  assert.equal(sharedTargetConflicts({ machine: "box-b", ccstatBin: null, seenAt: now - 600_000 }, mine, now), false);
});

test("saved fallback readings, other exhausted limits and missing data all withhold assurance", () => {
  const w = (id, extra) => ({
    id: `claude:home:${id}`,
    provider: "claude",
    account: "home",
    window_label: "7d",
    window_minutes: 10_080,
    remaining_pct: 40,
    resets_at: "2026-12-22T08:00:00Z",
    pacing: { state: "on_pace" },
    ...extra,
  });
  // A last-good reading in a fresh snapshot gives no advice.
  const lastGood = buildVerdicts(
    snapshotOf([w("7d", { pacing: { state: "push_hard" }, source: "claude_oauth_api_last_good" })]),
    NOW_MS,
  );
  assert.deepEqual(lastGood.useNow, []);
  // An exhausted shared 5h window means the other models are not fine.
  const capped = buildVerdicts(
    snapshotOf([
      w("5h", { window_label: "5h", window_minutes: 300, remaining_pct: 0, resets_at: "2026-12-20T22:00:00Z", pacing: { state: "exhausted" } }),
      w("7d"),
      w("7d-opus", { group: "opus", remaining_pct: 0, pacing: { state: "exhausted" } }),
    ]),
    NOW_MS,
  );
  assert.equal(capped.modelCap.length, 1);
  assert.doesNotMatch(capped.modelCap[0].detail, /other models still available/);
  // A CLIProxy Claude cap without its shared week stays a cap.
  const hub = buildVerdicts(
    snapshotOf([
      { ...w("7d-opus", { group: "Hub · opus", remaining_pct: 0, pacing: { state: "exhausted" } }), id: "cliproxy:hub:7d-opus", provider: "cliproxy", account: "hub" },
    ]),
    NOW_MS,
  );
  assert.deepEqual([hub.easeOff.length, hub.modelCap.length], [0, 1]);
  // One on-pace window plus one without reset data is not "every window on pace".
  const mixed = buildVerdicts(
    snapshotOf([w("7d"), { id: "copilot:a:m", provider: "copilot", account: "a", window_label: "Monthly", pacing: { state: "unknown" } }]),
    NOW_MS,
  );
  assert.equal(verdictStatusText(mixed), "Nothing to act on right now.");
});

test("a merged login keeps a name and an order configured on different sources", () => {
  const row = (provider, account, label, extra) => ({
    id: `${provider}:${account}:${label}`,
    provider,
    account,
    account_key: "org:000000000aaa",
    window_label: label,
    remaining_pct: 50,
    resets_at: "2026-12-21T08:00:00Z",
    pacing: { state: "on_pace" },
    ...extra,
  });
  const other = (order) => ({ ...row("omp", "anthropic-2", "7d", { account_name: "Home", account_order: order }), account_key: "org:000000000bbb" });
  const titles = (otherOrder) =>
    groupQuotaByLogin(
      snapshotOf([
        row("claude", "default", "5h", { account_order: 2 }),
        row("omp", "anthropic-1", "7d", { account_name: "Work" }),
        other(otherOrder),
      ]),
    ).logins.map((l) => l.title);
  // The native row's order and the OMP twin's name both apply to the merged login.
  assert.deepEqual(titles(3), ["Claude Work", "Claude Home"]);
  assert.deepEqual(titles(1), ["Claude Home", "Claude Work"]);
});

const RESET = { usable: 1, saved: 4, expires_at: "2026-12-25T07:59:00Z", clears: ["5h", "7d"] };

test("saved resets: one pill, tooltip, urgent only when a usable reset expires within 48h", () => {
  const info = describeResetCredits(RESET, NOW_MS);
  assert.equal(info.pill, "1 reset");
  assert.equal(info.urgent, false);
  assert.equal(info.tip, "1 usable now · 4 saved · expires Fri 7:59 AM · clears 5h + weekly");
  const tomorrow = describeResetCredits({ ...RESET, expires_at: "2026-12-21T07:59:00Z" }, NOW_MS);
  assert.deepEqual([tomorrow.pill, tomorrow.urgent], ["1 reset · expires tomorrow", true]);
  assert.equal(describeResetCredits({ ...RESET, expires_at: "2026-12-20T23:00:00Z" }, NOW_MS).pill, "1 reset · expires today");
  // 2 days out, still inside 48h: the weekday.
  assert.equal(describeResetCredits({ ...RESET, expires_at: "2026-12-22T06:00:00Z" }, NOW_MS).pill, "1 reset · expires Tue");
  // Just past 48h: no urgency.
  assert.equal(describeResetCredits({ ...RESET, expires_at: "2026-12-22T21:00:00Z" }, NOW_MS).urgent, false);
  // Nothing usable: no urgency, the pill falls back to the saved count.
  const none = describeResetCredits({ usable: 0, saved: 2, expires_at: "2026-12-21T07:59:00Z" }, NOW_MS);
  assert.deepEqual([none.pill, none.urgent, none.tip], ["2 saved", false, "0 usable now · 2 saved"]);
  assert.equal(describeResetCredits(null, NOW_MS), null);
});

test("a usable reset is mentioned only for throttled or empty windows of that login", () => {
  assert.equal(resetAvailableText(RESET, "throttle"), "1 reset available");
  assert.equal(resetAvailableText(RESET, "exhausted"), "1 reset available");
  assert.equal(resetAvailableText(RESET, "on_pace"), null);
  assert.equal(resetAvailableText({ ...RESET, usable: 0 }, "throttle"), null);
  const buckets = realisticBuckets().map((b) => {
    if (b.id === "omp:anthropic-99:7d") return { ...b, reset_credits: RESET, remaining_pct: 0, pacing: { state: "exhausted" } };
    if (b.account === "anthropic-99") return { ...b, reset_credits: RESET };
    return b;
  });
  const verdicts = buildVerdicts(snapshotOf(buckets), NOW_MS);
  assert.equal(verdicts.easeOff[0].reason, "window is empty · 1 reset available");
  assert.match(verdicts.modelCap[0].reason, /· 1 reset available$/);
  // Other logins keep their plain reasons.
  assert.equal(buildVerdicts(snapshotOf(realisticBuckets()), NOW_MS).useNow[0].reason, "ahead of 5-hour pace");
  assert.equal(groupQuotaByLogin(snapshotOf(buckets)).logins.find((l) => l.name === "Work 2").resetCredits.saved, 4);
  assert.equal(groupQuotaByLogin(snapshotOf(buckets)).logins.find((l) => l.name === "Work 1").resetCredits, null);
});

test("row verdict text hides on pace and unpaced windows only; scope names model caps", () => {
  const v = (state) => verdictVisible(describeWindowVerdict({ pacing: { state } }));
  assert.deepEqual(
    ["push_hard", "upgrade_tier", "on_pace", "throttle", "exhausted", "unknown"].map(v),
    [true, true, false, true, true, false],
  );
  const { logins } = groupQuotaByLogin(snapshotOf(realisticBuckets()));
  assert.equal(loginScope(logins[0]), "All models · Fable capped separately");
  assert.equal(loginScope(logins.find((l) => l.family === "codex")), null);
});

test("summary: one short line per item, reason in the tooltip, +N more points at the first hidden login", () => {
  const snapshot = snapshotOf(realisticBuckets());
  const { logins } = groupQuotaByLogin(snapshot);
  const groups = buildSummary(buildVerdicts(snapshot, NOW_MS), logins);
  assert.deepEqual(groups.map((g) => [g.key, g.label, g.items.length, g.more]), [
    ["use", "USE NOW", 2, 0],
    ["cap", "MODEL CAP", 1, 0],
  ]);
  const first = groups[0].items[0];
  assert.deepEqual([first.text, first.left, first.resetNote], ["Claude Work 1 · 5 hours", "40% left · 11m", null]);
  assert.equal(first.tip, "ahead of 5-hour pace\nResets 20:20 · ccstat: push_hard");
  assert.equal(logins[first.loginIndex].key, "claude|org:0000000000a1");
  // Cap lines also carry the capped/other-models detail in the tooltip.
  assert.match(groups[1].items[0].tip, /Capped · resets in 1d 11h · other models still available/);
  // Past the limit the rest collapse into "+N more" aimed at the first hidden item's login.
  const clipped = buildSummary(buildVerdicts(snapshot, NOW_MS), logins, 1)[0];
  assert.deepEqual([clipped.items.length, clipped.more], [1, 1]);
  assert.equal(logins[clipped.moreLoginIndex].key, "antigravity|antigravity:default");
  assert.deepEqual(buildSummary(buildVerdicts(snapshotOf([]), NOW_MS), []), []);
});

test("summary keeps a saved-reset note visible on throttled or empty windows", () => {
  const buckets = realisticBuckets().map((b) =>
    b.account === "anthropic-99" ? { ...b, reset_credits: { usable: 1, saved: 4 }, ...(b.id === "omp:anthropic-99:7d" ? { remaining_pct: 0, pacing: { state: "exhausted" } } : {}) } : b,
  );
  const snapshot = snapshotOf(buckets);
  const { logins } = groupQuotaByLogin(snapshot);
  const ease = buildSummary(buildVerdicts(snapshot, NOW_MS), logins).find((g) => g.key === "ease");
  assert.equal(ease.items[0].resetNote, "1 reset available");
  assert.match(ease.items[0].tip, /window is empty · 1 reset available/);
});
