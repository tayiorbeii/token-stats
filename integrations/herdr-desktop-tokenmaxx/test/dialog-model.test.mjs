// The quota dialog's model: logins in a fixed order, model caps, verdicts, reset times.
// Wall-clock formatting is local time; pin it so the expected strings hold anywhere.
process.env.TZ = "UTC";

import assert from "node:assert/strict";
import test from "node:test";

import {
  buildVerdicts,
  describeNoData,
  formatSidebarPills,
  formatDataAge,
  formatResetClock,
  formatResetText,
  groupQuotaByLogin,
  paceTickPct,
  parseQuotaSnapshot,
  shortProviderLabel,
  sharedTargetConflicts,
  snapshotIsStale,
  toastForSender,
  verdictStatusText,
  windowName,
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

test("windows without reset data collapse into one line", () => {
  const { noData } = groupQuotaByLogin(snapshotOf(realisticBuckets()));
  assert.equal(
    describeNoData(noData),
    "2 windows without reset data: Antigravity Claude and GPT (5 hours, Week)",
  );
  assert.equal(describeNoData([]), null);
});

test("verdicts come from ccstat's pacing state and name the login and window", () => {
  const verdicts = buildVerdicts(snapshotOf(realisticBuckets()), NOW_MS);
  assert.deepEqual(verdicts.useNow, [
    {
      id: "omp:anthropic-98:5h",
      state: "push_hard",
      title: "Claude Work 1 · 5 hours",
      detail: "40% left · resets 20:20 (11m)",
    },
    {
      id: "antigravity:gemini-5h",
      state: "upgrade_tier",
      title: "Antigravity Gemini · 5 hours",
      detail: "90% left · resets 22:41 (2h 33m)",
    },
  ]);
  assert.deepEqual(verdicts.easeOff, []);
  // An empty Fable cap is not an empty login.
  assert.deepEqual(verdicts.modelCap, [
    {
      id: "omp:anthropic-99:7d:fable",
      state: "exhausted",
      title: "Fable on Work 2",
      detail: "until Tue 08:00 (1d 11h) · other models fine",
    },
  ]);
});

test("an empty or throttled login window is an ease-off verdict; its empty cap stays a cap", () => {
  const buckets = realisticBuckets().map((b) => {
    if (b.id === "omp:anthropic-99:7d") return { ...b, remaining_pct: 0, pacing: { state: "exhausted" } };
    if (b.id === "omp:openai-codex-91:primary") return { ...b, pacing: { state: "throttle" } };
    return b;
  });
  const verdicts = buildVerdicts(snapshotOf(buckets), NOW_MS);
  assert.deepEqual(
    verdicts.easeOff.map((v) => `${v.title}: ${v.detail}`),
    [
      "Claude Work 2 · Week: empty · back Tue 08:00 (1d 11h)",
      "Codex · Week: burning fast · 62% left · resets Sat 21:50 (6d 1h)",
    ],
  );
  assert.deepEqual(
    verdicts.modelCap.map((v) => v.detail),
    ["until Tue 08:00 (1d 11h)"],
  );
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

test("reset times read as a clock today, a weekday this week, else a date", () => {
  assert.equal(formatResetClock(null, "2026-12-20T21:37:00Z", NOW_MS), "21:37");
  assert.equal(formatResetClock(null, "2026-12-22T09:14:00Z", NOW_MS), "Tue 09:14");
  assert.equal(formatResetClock(null, "2027-01-01T00:00:00Z", NOW_MS), "Jan 1");
  assert.equal(formatResetClock(5_340, null, NOW_MS), "21:37");
  assert.equal(formatResetClock(null, null, NOW_MS), null);
  assert.equal(formatResetText({ resets_at: "2026-12-20T21:37:00Z" }, NOW_MS), "21:37 (1h 28m)");
  assert.equal(formatResetText({ resets_at: "2026-12-20T20:08:42Z" }, NOW_MS), "20:08 (<1m)");
  assert.equal(formatResetText({ resets_at: null }, NOW_MS), "no reset");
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
  assert.equal(verdicts.modelCap[0].detail.includes("other models fine"), false);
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
  assert.match(capDetail([row("7d", null, "on_pace", 40), row("7d-opus", "opus", "exhausted", 0)])[0], /other models fine/);
  assert.doesNotMatch(capDetail([row("7d", null, "stale", 40), row("7d-opus", "opus", "exhausted", 0)])[0], /other models fine/);
  const both = capDetail([
    row("7d", null, "on_pace", 40),
    row("7d-opus", "opus", "exhausted", 0),
    row("7d-sonnet", "sonnet", "exhausted", 0),
  ]);
  assert.equal(both.some((d) => d.includes("other models fine")), false);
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
  assert.doesNotMatch(capped.modelCap[0].detail, /other models fine/);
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
