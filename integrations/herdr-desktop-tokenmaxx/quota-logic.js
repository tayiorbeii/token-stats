export const DEFAULT_DESKTOP_COOLDOWN_SECS = 1800;

/** Urgency rank aligned with `ccstat_quota::PacingState::urgency_rank`. */
export function stateUrgencyRank(state) {
  switch (state) {
    case "push_hard":
      return 5;
    case "exhausted":
      return 4;
    case "throttle":
      return 3;
    case "upgrade_tier":
      return 2;
    case "on_pace":
      return 1;
    default:
      return 0;
  }
}

/** Compact label for pacing state. */
export function stateShortTag(state) {
  switch (state) {
    case "push_hard":
      return "PUSH!";
    case "upgrade_tier":
      return "UPGRADE";
    case "on_pace":
      return "OK";
    case "throttle":
      return "THROTTLE";
    case "exhausted":
      return "EMPTY";
    case "blocked":
      return "BLOCKED";
    case "stale":
      return "STALE";
    default:
      return "?";
  }
}

/**
 * Map ccstat's own pacing state to a Herdr theme color key: surplus (push/upgrade) is `ansi2`
 * green (Herdr's `done` is blue in some themes), on pace `accent`, throttle `working` amber,
 * exhausted `blocked` red, else `muted`.
 */
export function stateColorKey(state) {
  switch (state) {
    case "push_hard":
    case "upgrade_tier":
      return "ansi2";
    case "on_pace":
      return "accent";
    case "throttle":
      return "working";
    case "exhausted":
    case "blocked":
      return "blocked";
    default:
      return "muted";
  }
}

/** Human-readable kickoff action label matching `SuggestedAction`. */
export function actionLabel(suggestedAction) {
  switch (suggestedAction) {
    case "push_flagship_fast":
      return "Push flagship / fast mode";
    case "upgrade_tier":
      return "Upgrade model tier";
    case "maintain":
      return "Maintain pace";
    case "downgrade_tier":
      return "Step down tier";
    case "switch_provider":
      return "Switch provider";
    default:
      return String(suggestedAction || "Maintain pace");
  }
}

/** Format compact countdown favoring live `resets_at` over static `resets_in_secs`. */
export function formatCountdown(resetsInSecs, resetsAt = null, nowMs = Date.now()) {
  let secs = null;
  if (resetsAt) {
    const targetMs = Date.parse(resetsAt);
    if (Number.isFinite(targetMs)) {
      secs = Math.trunc((targetMs - nowMs) / 1000);
    }
  }
  if (secs === null && typeof resetsInSecs === "number" && Number.isFinite(resetsInSecs)) {
    secs = Math.trunc(resetsInSecs);
  }
  if (secs === null) {
    return "-";
  }
  if (secs <= 0) {
    return "now";
  }
  if (secs < 60) {
    return "<1m";
  }
  if (secs < 3600) {
    return `${Math.floor(secs / 60)}m`;
  }
  if (secs < 86400) {
    const h = Math.floor(secs / 3600);
    const m = Math.floor((secs % 3600) / 60);
    return `${h}h ${m}m`;
  }
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  return `${d}d ${h}h`;
}

/**
 * Whether a bucket (or alert) is a local heuristic estimate rather than a real
 * provider quota read, e.g. ccstat's `claude:local:5h` direct-plan block estimate.
 */
export function isEstimateBucket(bucket) {
  if (!bucket) return false;
  return (
    bucket.group === "local-est" ||
    bucket.plan_type === "est" ||
    String(bucket.source || "").endsWith("_estimate") ||
    /:local:/.test(String(bucket.bucket_id || bucket.id || ""))
  );
}

/** Finite 0–100 percentage, or `null` when the value is missing/unknown (never coerced to 0). */
export function clampPctOrNull(value) {
  if (value === null || value === undefined || value === "") return null;
  const n = Number(value);
  if (!Number.isFinite(n)) return null;
  return Math.max(0, Math.min(100, n));
}

/** Rounded `NN%` text, or `n/a` when the percentage is unknown. */
export function formatPctText(value) {
  const pct = clampPctOrNull(value);
  return pct === null ? "n/a" : `${Math.round(pct)}%`;
}

// OMP accounts are `<upstream>-<credentialId>` (see the omp provider); name them by service.
const OMP_SERVICE_NAMES = {
  anthropic: "claude",
  "openai-codex": "codex",
  "github-copilot": "copilot",
  "google-antigravity": "agy",
  commandcode: "cmd",
};

/**
 * Upstream service of an OMP account. Contract with the OMP quota provider:
 * accounts are `{upstream}-{suffix}`, where the upstream may contain dashes
 * (`github-copilot`, `openai-codex`) but the suffix never does (a numeric id,
 * an alphanumeric/underscore id, `h` + 8 hex hash, or an ordinal). So the
 * split at the last dash is exact: `github-copilot-3` -> `github-copilot`,
 * `anthropic-h1a2b3c4d` -> `anthropic`.
 */
export function ompService(account) {
  const m = /^(.+)-([^-]+)$/.exec(String(account || ""));
  return m ? m[1] : null;
}

function nativeProviderBase(prov) {
  return prov === "antigravity" ? "agy" : prov === "cliproxy" ? "cpa" : prov;
}

/**
 * Deterministic natural-order compare that does not depend on `Intl` (QuickJS
 * ignores `localeCompare`'s `numeric` option). Digit runs compare by numeric
 * value, then the shorter run first (`1` < `01`); other runs compare with `<`;
 * the exact strings break any remaining tie.
 */
export function naturalCompare(a, b) {
  const sa = String(a);
  const sb = String(b);
  const ra = sa.match(/\d+|\D+/g) || [];
  const rb = sb.match(/\d+|\D+/g) || [];
  const n = Math.min(ra.length, rb.length);
  for (let i = 0; i < n; i++) {
    const x = ra[i];
    const y = rb[i];
    const xNum = /^\d/.test(x);
    const yNum = /^\d/.test(y);
    if (xNum && yNum) {
      // Compare by value without Number(), so long ids keep full precision.
      const xv = x.replace(/^0+(?=\d)/, "");
      const yv = y.replace(/^0+(?=\d)/, "");
      if (xv.length !== yv.length) return xv.length - yv.length;
      if (xv !== yv) return xv < yv ? -1 : 1;
      if (x.length !== y.length) return x.length - y.length;
    } else if (x !== y) {
      return x < y ? -1 : 1;
    }
  }
  if (ra.length !== rb.length) return ra.length - rb.length;
  return sa < sb ? -1 : sa > sb ? 1 : 0;
}

/**
 * Configured/upstream account name (`account_name`), or the compact badge (`account_short`)
 * when `compact` and one is set. `null` when ccstat reported neither.
 */
export function accountLabel(bucket, { compact = false } = {}) {
  const clean = (v) => (typeof v === "string" && v.trim() ? v.trim() : null);
  const name = clean(bucket?.account_name);
  return compact ? (clean(bucket?.account_short) ?? name) : name;
}

/** Stable sort by `account_order` (lower first, unset last); ties keep the current order. */
export function sortByAccountOrder(buckets) {
  const order = (b) => (Number.isFinite(b?.account_order) ? b.account_order : Number.POSITIVE_INFINITY);
  return buckets
    .map((b, i) => [b, i])
    .sort(([a, ai], [b, bi]) => {
      const oa = order(a);
      const ob = order(b);
      return oa === ob ? ai - bi : oa < ob ? -1 : 1;
    })
    .map(([b]) => b);
}

/** Spreadsheet-style account letters: 0 -> A, 25 -> Z, 26 -> AA, 27 -> AB. */
export function accountLetters(index) {
  let n = Math.floor(index) + 1;
  let out = "";
  while (n > 0) {
    const rem = (n - 1) % 26;
    out = String.fromCharCode(65 + rem) + out;
    n = Math.floor((n - 1) / 26);
  }
  return out;
}

/**
 * Short display label for a provider bucket. Pass the snapshot's buckets as `peers`
 * so two OMP logins of one service read `claude A` / `claude B` (ordered by account),
 * or by their ccstat `account_name` (`account_short` when `compact`) when set. A lone
 * login of a service is just the service: its default name is the upstream org, which
 * says nothing there (Codex reports a plan id such as `self_serve_business_prolite`).
 * An OMP login reads `omp:claude` when a native `claude` bucket is also present.
 */
export function shortProviderLabel(bucket, peers = null, { compact = false } = {}) {
  // Alerts refer back to the bucket where ccstat keeps display metadata.
  if (bucket?.bucket_id) {
    bucket = peers?.find((peer) => peer.id === bucket.bucket_id) ?? bucket;
  }
  const prov = String(bucket?.provider || "quota");
  const service = prov === "omp" ? ompService(bucket?.account) : null;
  const named = accountLabel(bucket, { compact });
  let base;
  let acct = "";
  const proxyService = cliproxyService(bucket);
  if (proxyService) {
    base = `cpa:${proxyService}`;
    const label = named ?? cliproxyLoginName(bucket, peers);
    if (label) acct = ` ${label}`;
  } else if (service) {
    const peerList = Array.isArray(peers) ? peers : [];
    base = OMP_SERVICE_NAMES[service] ?? service;
    if (peerList.some((p) => p?.provider && p.provider !== "omp" && nativeProviderBase(String(p.provider)) === base)) {
      base = `omp:${base}`;
    }
    const accounts = [
      ...new Set(
        peerList
          .filter((p) => p?.provider === "omp" && ompService(p.account) === service)
          .map((p) => String(p.account)),
      ),
    ].sort(naturalCompare);
    const several = accounts.length > 1 || !Array.isArray(peers);
    if (named && several) {
      acct = ` ${named}`;
    } else {
      const idx = accounts.indexOf(String(bucket.account));
      if (accounts.length > 1 && idx >= 0) acct = ` ${accountLetters(idx)}`;
    }
  } else {
    base = nativeProviderBase(prov);
    acct = named
      ? `:${named}`
      : bucket?.account && bucket.account !== "default" && bucket.account !== bucket.provider
        ? `:${bucket.account}`
        : "";
  }
  if (isEstimateBucket(bucket)) return `${base}${acct}/est`;
  // Model-scoped Claude windows (e.g. the Fable weekly limit) get their own tag so
  // they don't read as a second copy of the all-models window.
  const scoped = prov === "claude" || service === "anthropic";
  const scope =
    scoped && bucket?.group && bucket.group !== bucket.account
      ? `/${String(bucket.group).split(" · ").pop()}`
      : "";
  return `${base}${acct}${scope}`;
}

// ── Dialog model: logins in a fixed order, their windows, model caps, verdicts ──

const FAMILY_ALIASES = {
  anthropic: "claude",
  "openai-codex": "codex",
  "google-antigravity": "antigravity",
  "github-copilot": "copilot",
  commandcode: "command_code",
};
const FAMILY_ORDER = ["claude", "codex", "antigravity", "copilot"];
const FAMILY_TITLES = {
  claude: "Claude",
  codex: "Codex",
  antigravity: "Antigravity",
  copilot: "Copilot",
  cliproxy: "CLIProxy",
  zai: "Z.ai",
  command_code: "Command Code",
};
const LABEL_MINUTES = { daily: 1_440, weekly: 10_080, monthly: 43_200 };
const WINDOW_UNIT_MINUTES = { m: 1, h: 60, d: 1_440, w: 10_080 };
const DAY_NAMES = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTH_NAMES = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

function cliproxyService(bucket) {
  if (bucket?.provider !== "cliproxy") return null;
  const service = bucket.upstream_provider;
  return service === "claude" || service === "codex" ? service : null;
}

function cliproxyHub(bucket) {
  return String(bucket?.group ?? "").split(" · ")[0].trim();
}

function cliproxyLoginName(bucket, peers) {
  const service = cliproxyService(bucket);
  const hub = cliproxyHub(bucket);
  const accounts = [...new Set((peers ?? [])
    .filter((peer) => cliproxyService(peer) === service && cliproxyHub(peer) === hub)
    .map((peer) => peer.account))].sort(naturalCompare);
  const index = accounts.indexOf(bucket.account);
  return [hub, accounts.length > 1 && index >= 0 ? accountLetters(index) : ""]
    .filter(Boolean).join(" ");
}

/** The service a bucket's login belongs to (`claude`, `codex`, ...), through OMP's `<upstream>-<id>` accounts. */
export function serviceFamily(bucket) {
  const prov = String(bucket?.provider || "quota");
  const service = prov === "omp" ? (ompService(bucket?.account) ?? prov) : prov;
  return FAMILY_ALIASES[service] ?? service;
}

function familyTitle(family) {
  return FAMILY_TITLES[family] ?? `${family.charAt(0).toUpperCase()}${family.slice(1)}`;
}

function windowMinutes(bucket) {
  if (Number.isFinite(bucket?.window_minutes) && bucket.window_minutes > 0) return bucket.window_minutes;
  const label = String(bucket?.window_label || "").trim().toLowerCase();
  const m = /^(\d+)\s*([mhdw])$/.exec(label);
  if (m) return Number(m[1]) * WINDOW_UNIT_MINUTES[m[2]];
  return LABEL_MINUTES[label] ?? null;
}

/** Plain-words window name: `5 hours`, `Day`, `Week`, `Month`, else ccstat's label. */
export function windowName(bucket) {
  const minutes = windowMinutes(bucket);
  if (minutes === null) return String(bucket?.window_label || "Window");
  if (minutes === 1_440) return "Day";
  if (minutes === 10_080) return "Week";
  if (minutes >= 40_320 && minutes <= 44_640) return "Month";
  if (minutes < 1_440 && minutes % 60 === 0) return minutes === 60 ? "1 hour" : `${minutes / 60} hours`;
  if (minutes % 1_440 === 0) return `${minutes / 1_440} days`;
  return String(bucket?.window_label || "Window");
}

function capitalize(text) {
  return text ? `${text.charAt(0).toUpperCase()}${text.slice(1)}` : text;
}

/**
 * The model a cap bucket limits, or `null` when `bucket` is not a model cap of `parent`.
 * ccstat tags a model-scoped window by its `group`: the model alone when the login window
 * has no group (`fable` under the all-models 7d), else `<login group> · <model>`.
 */
function capModelOf(bucket, parent) {
  const group = bucket?.group;
  if (!group || isEstimateBucket(bucket) || bucket === parent) return null;
  if (parent) {
    if (parent.window_label !== bucket.window_label || isEstimateBucket(parent)) return null;
    if (!parent.group) return capitalize(String(group).split(" · ").pop());
    const prefix = `${parent.group} · `;
    return String(group).startsWith(prefix) ? capitalize(String(group).slice(prefix.length)) : null;
  }
  // OMP only sets `group` for a tier-scoped (per-model) window, even without its login window.
  if (bucket.provider === "omp") return capitalize(String(group));
  // Native Claude (and CLIProxy's Claude accounts, through the same parser) names a model-scoped window's id `<window>-<model>` and ends its group with
  // that model (`opus`, `<login group> · opus`); its login window's group is the bare login group.
  if (bucket.provider === "claude" || bucket.provider === "cliproxy") {
    const tag = String(group).split(" · ").pop().trim();
    return tag && String(bucket.id ?? "").toLowerCase().endsWith(`-${tag.toLowerCase()}`) ? capitalize(tag) : null;
  }
  return null;
}

/** A window ccstat could not pace and cannot say when it resets: nothing to act on. */
function lacksResetData(bucket) {
  const state = bucket?.pacing?.state;
  const hasReset =
    Number.isFinite(Date.parse(bucket?.resets_at ?? "")) || Number.isFinite(bucket?.resets_in_secs);
  return !hasReset && (!state || state === "unknown" || state === "stale");
}

function poolName(bucket) {
  if (isEstimateBucket(bucket)) return "estimate";
  if (cliproxyService(bucket)) return null;
  const group = typeof bucket?.group === "string" ? bucket.group.trim() : "";
  return group ? group.replace(/\s+models?$/i, "") : null;
}

function loginName(rep, familyAccounts, peers) {
  const several = familyAccounts.length > 1;
  // ccstat only sets `account_name` from the user's config, so it is always a chosen name.
  const named = accountLabel(rep);
  if (named) return named;
  if (cliproxyService(rep)) return cliproxyLoginName(rep, peers) || null;
  const account = String(rep?.account ?? "");
  if (!several) {
    return rep?.provider !== "omp" && account && account !== "default" && account !== rep?.provider
      ? account
      : null;
  }
  if (rep?.provider === "omp") {
    const idx = familyAccounts.indexOf(account);
    if (idx >= 0 && idx < 26) return String.fromCharCode(65 + idx);
  }
  return account || null;
}

function compareWindows(a, b) {
  const ma = windowMinutes(a) ?? Number.POSITIVE_INFINITY;
  const mb = windowMinutes(b) ?? Number.POSITIVE_INFINITY;
  if (ma !== mb) return ma < mb ? -1 : 1;
  const pa = isEstimateBucket(a) ? 1 : 0;
  const pb = isEstimateBucket(b) ? 1 : 0;
  if (pa !== pb) return pa - pb;
  const ga = String(a?.group ?? "");
  const gb = String(b?.group ?? "");
  if (ga !== gb) return ga.localeCompare(gb);
  return String(a?.id ?? "").localeCompare(String(b?.id ?? ""));
}

/**
 * The bucket a login's name, plan and order come from, picked by a fixed precedence so it
 * never depends on which window is most urgent: configured metadata, then a real reading
 * over an estimate, then the native provider over OMP, then the bucket id.
 */
function loginRepresentative(members) {
  const configured = (b) =>
    accountLabel(b) !== null || Boolean(String(b?.account_short ?? "").trim()) || Number.isFinite(b?.account_order);
  const rank = (b) => [configured(b) ? 0 : 1, isEstimateBucket(b) ? 1 : 0, b?.provider === "omp" ? 1 : 0];
  let best = members[0];
  for (const b of members.slice(1)) {
    const [x, y] = [rank(b), rank(best)];
    const cmp = x[0] - y[0] || x[1] - y[1] || x[2] - y[2] || String(b?.id ?? "").localeCompare(String(best?.id ?? ""));
    if (cmp < 0) best = b;
  }
  return best;
}

/**
 * Group a snapshot's windows by login in a fixed order that never depends on the numbers:
 * Claude logins (by `account_order`, then name), Codex, Antigravity, Copilot, then others.
 * A login is its service plus `account_key` (else provider + account). Each login's windows
 * run shortest first; model caps (`group` tags, see `capModelOf`) hang under their login
 * window as `caps`. Windows without reset data and pacing go to `noData` instead.
 */
export function groupQuotaByLogin(snapshot) {
  const buckets = Array.isArray(snapshot?.buckets) ? snapshot.buckets : [];
  const byKey = new Map();
  for (const bucket of buckets) {
    const family = serviceFamily(bucket);
    const key = `${family}|${bucket?.account_key || `${bucket?.provider}:${bucket?.account}`}`;
    if (!byKey.has(key)) byKey.set(key, { key, family, members: [] });
    byKey.get(key).members.push(bucket);
  }
  for (const entry of byKey.values()) {
    // Each configured field may come from a different source of the same login (a native row
    // configured by `provider:account`, its OMP twin by key): take each from the first that has it.
    const base = loginRepresentative(entry.members);
    const pick = (has) => [base, ...entry.members].find(has);
    entry.rep = {
      ...base,
      account_name: pick((b) => accountLabel(b) !== null)?.account_name ?? null,
      account_short: pick((b) => Boolean(String(b?.account_short ?? "").trim()))?.account_short ?? null,
      account_order: pick((b) => Number.isFinite(b?.account_order))?.account_order ?? null,
    };
  }

  const numeric = (a, b) => a.localeCompare(b, undefined, { numeric: true });
  const familyAccounts = new Map();
  for (const entry of byKey.values()) {
    const list = familyAccounts.get(entry.family) ?? [];
    list.push(String(entry.rep?.account ?? ""));
    familyAccounts.set(entry.family, list);
  }
  for (const list of familyAccounts.values()) list.sort(numeric);

  const familyRank = (family) => {
    const idx = FAMILY_ORDER.indexOf(family);
    return idx >= 0 ? idx : FAMILY_ORDER.length;
  };
  const entries = [...byKey.values()].map((entry) => {
    const rep = entry.rep;
    const name = loginName(rep, familyAccounts.get(entry.family), buckets);
    const proxyService = cliproxyService(rep);
    const title = proxyService ? `CLIProxy ${familyTitle(proxyService)}` : familyTitle(entry.family);
    const plan = typeof rep?.plan_type === "string" ? rep.plan_type.trim() : "";
    const resetCredits = entry.members.find((b) => b?.reset_credits)?.reset_credits ?? null;
    return {
      key: entry.key,
      resetCredits,
      family: entry.family,
      familyTitle: title,
      name,
      title: name ? `${title} ${name}` : title,
      plan: plan && plan !== "est" && plan !== accountLabel(rep) ? plan : null,
      order: Number.isFinite(rep?.account_order) ? rep.account_order : Number.POSITIVE_INFINITY,
      account: String(rep?.account ?? ""),
      members: entry.members,
    };
  });
  entries.sort((a, b) => {
    const fr = familyRank(a.family) - familyRank(b.family);
    if (fr !== 0) return fr;
    if (a.family !== b.family) return a.family.localeCompare(b.family);
    if (a.order !== b.order) return a.order < b.order ? -1 : 1;
    const na = a.name ?? "";
    const nb = b.name ?? "";
    if (na !== nb) return numeric(na, nb);
    return numeric(a.account, b.account);
  });

  const logins = [];
  const noData = [];
  for (const entry of entries) {
    const members = [...entry.members].sort(compareWindows);
    const parentOf = new Map();
    const capModel = new Map();
    for (const bucket of members) {
      const parent = members.find((p) => capModelOf(bucket, p) !== null) ?? null;
      const model = capModelOf(bucket, parent);
      if (model !== null) {
        parentOf.set(bucket, parent);
        capModel.set(bucket, model);
      }
    }
    const rows = [];
    const rowOf = new Map();
    for (const bucket of members) {
      if (capModel.has(bucket)) continue;
      if (lacksResetData(bucket)) {
        noData.push({ bucket, loginTitle: entry.title, pool: poolName(bucket), label: windowName(bucket) });
        continue;
      }
      const row = { bucket, label: windowName(bucket), pool: poolName(bucket), model: null, caps: [] };
      rows.push(row);
      rowOf.set(bucket, row);
    }
    for (const bucket of members) {
      const model = capModel.get(bucket);
      if (model === undefined) continue;
      const parentRow = rowOf.get(parentOf.get(bucket));
      if (parentRow) {
        parentRow.caps.push({ bucket, model });
      } else {
        rows.push({ bucket, label: windowName(bucket), pool: null, model, caps: [] });
      }
    }
    rows.sort((a, b) => compareWindows(a.bucket, b.bucket));
    for (const row of rows) row.caps.sort((a, b) => a.model.localeCompare(b.model));
    if (rows.length > 0) {
      const { members: _members, order: _order, account: _account, ...login } = entry;
      logins.push({ ...login, rows });
    }
  }
  return { logins, noData };
}

/**
 * The drawer for windows ccstat could not pace and cannot say when they reset. Collapsed by
 * default in the view; `label` names the count, `items` list every window, grouped by pool.
 * `null` when there is none.
 */
export function buildNoDataDrawer(noData) {
  if (!Array.isArray(noData) || noData.length === 0) return null;
  const parts = new Map();
  for (const item of noData) {
    const owner = item.pool ? `${item.loginTitle} · ${item.pool}` : item.loginTitle;
    const labels = parts.get(owner) ?? [];
    labels.push(item.label);
    parts.set(owner, labels);
  }
  const count = noData.length;
  return {
    count,
    label: `${count} window${count === 1 ? "" : "s"} without reset data`,
    items: [...parts].map(([owner, labels]) => `${owner} (${labels.join(", ")})`),
  };
}

function resetTargetMs(resetsInSecs, resetsAt, nowMs) {
  const at = resetsAt ? Date.parse(resetsAt) : Number.NaN;
  if (Number.isFinite(at)) return at;
  return typeof resetsInSecs === "number" && Number.isFinite(resetsInSecs) ? nowMs + resetsInSecs * 1000 : null;
}

/**
 * Exact local reset time for a tooltip: `11:02` within a day, `Fri 10:52` within a week, else
 * `Jan 1 00:00`. `null` when the reset is unknown.
 */
export function formatResetExact(resetsInSecs, resetsAt = null, nowMs = Date.now()) {
  const target = resetTargetMs(resetsInSecs, resetsAt, nowMs);
  if (target === null) return null;
  const d = new Date(target);
  const pad = (n) => String(n).padStart(2, "0");
  const clock = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  const secs = (target - nowMs) / 1000;
  if (secs < 86_400) return clock;
  if (secs < 7 * 86_400) return `${DAY_NAMES[d.getDay()]} ${clock}`;
  return `${MONTH_NAMES[d.getMonth()]} ${d.getDate()} ${clock}`;
}

/** Countdown first: `resets in 3d 17h`, `resets now`, or `no reset` when ccstat does not know. */
export function formatResetsIn(bucket, nowMs = Date.now()) {
  const countdown = formatCountdown(bucket?.resets_in_secs, bucket?.resets_at ?? null, nowMs);
  if (countdown === "-") return "no reset";
  if (countdown === "now") return "resets now";
  return `resets in ${countdown}`;
}

/** Tooltip for a window: its exact reset time and ccstat's own verdict key. */
export function windowTooltip(bucket, nowMs = Date.now()) {
  const exact = formatResetExact(bucket?.resets_in_secs, bucket?.resets_at ?? null, nowMs);
  const state = bucket?.pacing?.state;
  return [exact ? `Resets ${exact}` : null, state ? `ccstat: ${state}` : null].filter(Boolean).join(" · ");
}

const CLEARS_NAMES = { "1d": "daily", "7d": "weekly", "30d": "monthly" };

/** `2:59 AM` style clock for a Date in local time. */
function clock12(d) {
  const h = d.getHours();
  return `${h % 12 === 0 ? 12 : h % 12}:${String(d.getMinutes()).padStart(2, "0")} ${h < 12 ? "AM" : "PM"}`;
}

/**
 * A login's saved resets as the dialog shows them, or `null` without any. `pill` is the one
 * header pill (`1 reset`, or `1 reset · expires tomorrow` when a usable reset expires within
 * 48h, which also sets `urgent`); `tip` is its tooltip.
 */
export function describeResetCredits(rc, nowMs = Date.now()) {
  if (!rc || typeof rc !== "object") return null;
  const usable = Number.isFinite(rc.usable) ? rc.usable : 0;
  const saved = Number.isFinite(rc.saved) ? rc.saved : usable;
  if (usable <= 0 && saved <= 0) return null;
  const expiresMs = rc.expires_at ? Date.parse(rc.expires_at) : Number.NaN;
  const hasExpiry = usable > 0 && Number.isFinite(expiresMs);
  const expiry = hasExpiry ? new Date(expiresMs) : null;
  const clears =
    Array.isArray(rc.clears) && rc.clears.length > 0
      ? rc.clears.map((c) => CLEARS_NAMES[String(c).toLowerCase()] ?? String(c)).join(" + ")
      : null;
  let soon = null;
  if (hasExpiry && expiresMs - nowMs <= 48 * 3_600_000) {
    const startOfDay = (ms) => {
      const d = new Date(ms);
      return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
    };
    const days = Math.round((startOfDay(expiresMs) - startOfDay(nowMs)) / 86_400_000);
    soon = days <= 0 ? "today" : days === 1 ? "tomorrow" : DAY_NAMES[expiry.getDay()];
  }
  const tip = [
    `${usable} usable now`,
    `${saved} saved`,
    expiry ? `expires ${DAY_NAMES[expiry.getDay()]} ${clock12(expiry)}` : null,
    clears ? `clears ${clears}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  const count = usable > 0 ? `${usable} reset${usable === 1 ? "" : "s"}` : `${saved} saved`;
  return {
    usable,
    saved,
    pill: soon ? `${count} · expires ${soon}` : count,
    urgent: Boolean(soon),
    tip,
  };
}

/** `1 reset available` when this login can spend a reset and the window is throttled or empty. */
export function resetAvailableText(rc, state) {
  const usable = Number.isFinite(rc?.usable) ? rc.usable : 0;
  if (usable <= 0 || (state !== "throttle" && state !== "exhausted")) return null;
  return `${usable} reset${usable === 1 ? "" : "s"} available`;
}

/** Muted one-line scope of a login's windows: which models its cap rows limit separately. */
export function loginScope(login) {
  const models = new Set();
  let accountWide = false;
  for (const row of login?.rows ?? []) {
    if (row.model) models.add(row.model);
    else accountWide = true;
    for (const cap of row.caps) models.add(cap.model);
  }
  if (models.size === 0) return null;
  const list = [...models].sort().join(", ");
  return accountWide ? `All models · ${list} capped separately` : `${list} only`;
}

/** Whether a row shows its verdict text: only when the window is not simply on pace or unpaced. */
export function verdictVisible(verdict) {
  return verdict.text !== "On pace" && verdict.text !== "No pace";
}

/**
 * Where an even-pace tick sits on a remaining-quota bar: the share of the window's time still
 * left (ccstat's `pacing.time_remaining_pct`, else from the reset and window length), 0–100.
 * A visual reference only; the bar's colour and every verdict come from `pacing.state`.
 */
export function paceTickPct(bucket, nowMs = Date.now()) {
  const known = clampPctOrNull(bucket?.pacing?.time_remaining_pct);
  if (known !== null) return known;
  const minutes = windowMinutes(bucket);
  const target = resetTargetMs(bucket?.resets_in_secs, bucket?.resets_at ?? null, nowMs);
  if (!minutes || target === null) return null;
  return clampPctOrNull(((target - nowMs) / 1000 / (minutes * 60)) * 100);
}

/** `live` for a fresh uncached read, else `updated 2 min ago`; empty without a snapshot. */
export function formatDataAge(snapshot, nowMs = Date.now()) {
  if (!snapshot) return "";
  const generated = Date.parse(snapshot.generated_at ?? "");
  if (!Number.isFinite(generated)) return "age unknown";
  const secs = Math.max(0, (nowMs - generated) / 1000);
  if (!snapshot.from_cache && secs < 60) return "live";
  if (secs < 60) return "updated just now";
  if (secs < 3_600) return `updated ${Math.floor(secs / 60)} min ago`;
  if (secs < 86_400) return `updated ${Math.floor(secs / 3_600)} h ago`;
  return `updated ${Math.floor(secs / 86_400)} d ago`;
}

/** `5-hour`, `weekly`, ... for a window's pace phrase; `null` when the length is unknown. */
function paceAdjective(bucket) {
  const m = windowMinutes(bucket);
  if (m === null) return null;
  if (m < 1_440 && m % 60 === 0) return `${m / 60}-hour`;
  if (m === 1_440) return "daily";
  if (m === 10_080) return "weekly";
  if (m >= 40_320 && m <= 44_640) return "monthly";
  return null;
}

/** `5h` for hour/day labels, else the plain window name in lower case. */
function windowTag(bucket) {
  const label = String(bucket?.window_label ?? "");
  return /^\d+[hd]$/i.test(label) ? label.toLowerCase() : windowName(bucket).toLowerCase();
}

/**
 * Command Code keeps working past its included 5h/weekly caps on purchased credits, when the
 * account has any. ccstat cannot see that balance (OMP reports only the window's own credits),
 * so an exhausted Command Code window says "may" instead of reading as a hard stop.
 */
export function includedQuotaNote(bucket) {
  if (serviceFamily(bucket) !== "command_code" || bucket?.pacing?.state !== "exhausted") return null;
  return "Included quota capped · extra credits may be used";
}

/** Plain-words reason for a ccstat pacing state; the raw key stays in the tooltip. */
function stateReason(bucket) {
  const adj = paceAdjective(bucket);
  const pace = adj ? `${adj} pace` : "pace";
  switch (bucket?.pacing?.state) {
    case "push_hard":
      return `ahead of ${pace}`;
    case "upgrade_tier":
      return `far under ${pace}, room for a bigger model`;
    case "throttle":
      return `burning faster than ${pace}`;
    case "exhausted":
      return includedQuotaNote(bucket) ?? "window is empty";
    default:
      return "";
  }
}

/**
 * The row verdict: plain label, tooltip (ccstat's key), colour key from ccstat's state, and a
 * secondary note line when the label alone would hide something (Command Code extra credits).
 */
export function describeWindowVerdict(bucket, { isCap = false } = {}) {
  const state = bucket?.pacing?.state;
  const note = includedQuotaNote(bucket);
  let text;
  switch (state) {
    case "push_hard":
    case "upgrade_tier":
      text = "Use now";
      break;
    case "on_pace":
      text = "On pace";
      break;
    case "throttle":
      text = "Ease off";
      break;
    case "exhausted":
      text = isCap || note ? "Capped" : "Empty";
      break;
    default:
      text = "No pace";
  }
  return {
    text,
    tip: state ? `ccstat: ${state}` : "ccstat: no pacing state",
    colorKey: stateColorKey(state),
    note,
  };
}

/** Model name -> the highlight toggle's label, e.g. `Compare Fable allowances`. */
export function compareLabel(model) {
  return `Compare ${model} allowances`;
}

/** Bucket ids of every login's cap rows for `model`; empty without a model. Never picks an account. */
export function compareHighlightIds(logins, model) {
  const ids = new Set();
  if (!model) return ids;
  for (const login of logins ?? []) {
    for (const row of login.rows) {
      if (row.model === model) ids.add(row.bucket.id);
      for (const cap of row.caps) if (cap.model === model) ids.add(cap.bucket.id);
    }
  }
  return ids;
}

function loginOwner(login) {
  return login.name ?? login.title;
}

/**
 * Why another login's allowance for `model` may not help: its cap has quota, but one of its
 * account-wide windows might be nearly empty.
 */
function modelCapReason(logins, login, model, nowMs) {
  let best = null;
  for (const other of logins) {
    if (other === login) continue;
    for (const row of other.rows) {
      const caps = row.model === model ? [{ bucket: row.bucket }] : row.caps.filter((c) => c.model === model);
      for (const cap of caps) {
        const pct = cap.bucket.remaining_pct;
        if (typeof pct === "number" && pct > 0 && cap.bucket.pacing?.state !== "exhausted" && (!best || pct > best.pct)) {
          best = { login: other, pct };
        }
      }
    }
  }
  if (!best) return `No other login has ${model} quota left.`;
  let binding = null;
  for (const row of best.login.rows) {
    const pct = row.bucket.remaining_pct;
    if (row.model !== null || isEstimateBucket(row.bucket) || typeof pct !== "number") continue;
    if (!binding || pct < binding.remaining_pct) binding = row.bucket;
  }
  const head = `${loginOwner(best.login)} ${model} has ${formatPctText(best.pct)} left`;
  if (binding && binding.remaining_pct < best.pct) {
    return `${head}, but its ${windowTag(binding)} window is at ${formatPctText(binding.remaining_pct)} (${formatResetsIn(binding, nowMs)}).`;
  }
  return `${head} and its other windows have room.`;
}

/**
 * The answer first: what to use now (ccstat says push / surplus), what to ease off
 * (throttle, or a login window that is empty) and which model caps are empty. Every
 * verdict is ccstat's own `pacing.state`; items keep the fixed login order within a
 * state, most urgent state first. `reason` is plain words; `tip` carries the exact reset
 * time and ccstat's raw key.
 */
/**
 * Whether a snapshot is too old to act on, measured at `nowMs` (not when it was parsed):
 * older than three of ccstat's `stale_after_secs`, as `parseQuotaSnapshot` marks `is_stale`.
 */
export function snapshotIsStale(snapshot, nowMs = Date.now()) {
  if (!snapshot) return false;
  const staleAfterSecs = Math.max(5, Number(snapshot.stale_after_secs) || 60);
  const generatedMs = Date.parse(snapshot.generated_at ?? "");
  if (!Number.isFinite(generatedMs)) return false;
  return (nowMs - generatedMs) / 1000 > staleAfterSecs * 3;
}

/** A window whose reset time has passed: its numbers describe a window that is over. */
function windowElapsed(bucket, nowMs) {
  const target = resetTargetMs(bucket?.resets_in_secs, bucket?.resets_at ?? null, nowMs);
  return target !== null && target <= nowMs;
}

/** A saved reading ccstat serves while the provider's live read fails (e.g. `claude_oauth_api_last_good`). */
function isFallbackReading(bucket) {
  return /_last_good$/.test(String(bucket?.source ?? ""));
}

const CURRENT_STATES = new Set(["on_pace", "push_hard", "upgrade_tier", "throttle"]);

/**
 * Sort a snapshot's windows into what to do now. `status` says why the lists may be empty:
 * `stale` (readings too old to advise on; every list is empty), `empty` (no windows),
 * `on_pace` (every window reports on pace), or `quiet` (nothing actionable, but not every
 * window is known to be on pace).
 */
export function buildVerdicts(snapshot, nowMs = Date.now()) {
  const { logins, noData } = groupQuotaByLogin(snapshot);
  const useNow = [];
  const easeOff = [];
  const modelCap = [];
  if (snapshotIsStale(snapshot, nowMs)) {
    return { useNow, easeOff, modelCap, status: "stale" };
  }
  const left = (b) => `${formatPctText(b.remaining_pct)} left · ${formatResetsIn(b, nowMs)}`;
  let windows = 0;
  let onPace = 0;
  const withReset = (reason, login, state) => {
    const avail = resetAvailableText(login.resetCredits, state);
    return avail ? `${reason} · ${avail}` : reason;
  };

  const place = (bucket, title, cap, login) => {
    windows += 1;
    // A window that already reset has no advice until ccstat reads the new one, and neither
    // does a saved reading ccstat serves while the live read fails.
    if (windowElapsed(bucket, nowMs) || isFallbackReading(bucket)) return;
    const state = bucket?.pacing?.state;
    if (state === "on_pace") onPace += 1;
    const countdown = formatCountdown(bucket?.resets_in_secs, bucket?.resets_at ?? null, nowMs);
    const resetNote = resetAvailableText(login.resetCredits, state);
    const item = {
      id: bucket.id,
      state,
      title,
      tip: windowTooltip(bucket, nowMs),
      loginKey: login.key,
      left: `${formatPctText(bucket.remaining_pct)} left · ${countdown === "-" ? "no reset" : countdown}`,
      ...(resetNote ? { resetNote } : {}),
    };
    if (state === "push_hard" || state === "upgrade_tier") {
      useNow.push({ ...item, detail: left(bucket), reason: stateReason(bucket) });
    } else if (state === "throttle") {
      easeOff.push({ ...item, detail: left(bucket), reason: withReset(stateReason(bucket), login, state) });
    } else if (state === "exhausted" && cap) {
      // Only vouch for the other models when every other limit on the login (each shared
      // window and each other model cap) is a current reading with quota left.
      const usable = (b) =>
        CURRENT_STATES.has(b?.pacing?.state) &&
        typeof b?.remaining_pct === "number" &&
        b.remaining_pct > 0 &&
        !windowElapsed(b, nowMs) &&
        !isFallbackReading(b);
      const others = cap.loginBuckets.filter((b) => b !== bucket);
      const othersFine = Boolean(cap.parent) && others.length > 0 && others.every(usable);
      modelCap.push({
        ...item,
        model: cap.model,
        title: `${cap.model} on ${loginOwner(login)}`,
        detail: `Capped · ${formatResetsIn(bucket, nowMs)}${othersFine ? " · other models still available" : ""}`,
        reason: withReset(modelCapReason(logins, login, cap.model, nowMs), login, state),
      });
    } else if (state === "exhausted") {
      easeOff.push({ ...item, detail: left(bucket), reason: withReset(stateReason(bucket), login, state) });
    }
  };

  for (const login of logins) {
    const owner = login.name ?? login.title;
    const loginBuckets = login.rows.flatMap((row) => [row.bucket, ...row.caps.map((c) => c.bucket)]);
    for (const row of login.rows) {
      const where = `${login.title}${row.pool ? ` ${row.pool}` : ""}`;
      place(
        row.bucket,
        row.model ? `${where} · ${row.model} ${row.label.toLowerCase()}` : `${where} · ${row.label}`,
        row.model ? { model: row.model, owner, parent: null, loginBuckets } : null,
        login,
      );
      for (const cap of row.caps) {
        place(
          cap.bucket,
          `${where} · ${cap.model} cap`,
          { model: cap.model, owner, parent: row.bucket, loginBuckets },
          login,
        );
      }
    }
  }
  const byUrgency = (a, b) => stateUrgencyRank(b.state) - stateUrgencyRank(a.state);
  useNow.sort(byUrgency);
  easeOff.sort(byUrgency);
  const known = windows === 0 ? "empty" : onPace === windows ? "on_pace" : "quiet";
  // Windows without reset data are windows too: "every window is on pace" cannot hold over them.
  const status = known !== "quiet" && noData.length > 0 ? "quiet" : known;
  return { useNow, easeOff, modelCap, status };
}

const SUMMARY_GROUPS = [
  ["use", "USE NOW", "useNow"],
  ["ease", "EASE OFF", "easeOff"],
  ["cap", "MODEL CAP", "modelCap"],
];

/**
 * The dialog's compact summary: one line per verdict item under USE NOW / EASE OFF / MODEL CAP,
 * at most `max` per group. The plain-words reason (and exact reset time) is the line's tooltip;
 * only a saved-reset note stays visible. `more` counts the hidden items and `moreLoginIndex` is
 * the index in `logins` of the first one, so "+N more" can scroll to that login. Groups without
 * items are left out.
 */
export function buildSummary(verdicts, logins, max = 4) {
  const indexOf = (key) => (logins ?? []).findIndex((l) => l.key === key);
  const groups = [];
  for (const [key, label, list] of SUMMARY_GROUPS) {
    const items = verdicts?.[list] ?? [];
    if (items.length === 0) continue;
    const hidden = items.slice(max);
    groups.push({
      key,
      label,
      items: items.slice(0, max).map((item) => ({
        id: item.id,
        state: item.state,
        text: item.title,
        left: item.left,
        resetNote: item.resetNote ?? null,
        tip: [item.reason, key === "cap" ? item.detail : null, item.tip].filter(Boolean).join("\n"),
        loginIndex: indexOf(item.loginKey),
      })),
      more: hidden.length,
      moreLoginIndex: hidden.length > 0 ? indexOf(hidden[0].loginKey) : -1,
    });
  }
  return groups;
}

/** The line shown when no verdict card applies, or `null` when a card is shown. */
export function verdictStatusText(verdicts) {
  if (!verdicts || verdicts.useNow.length + verdicts.easeOff.length + verdicts.modelCap.length > 0) return null;
  switch (verdicts.status) {
    case "stale":
      return "Readings are out of date, so there is no advice until ccstat reads fresh numbers.";
    case "on_pace":
      return "Nothing to act on: every window is on pace.";
    case "empty":
      return null;
    default:
      return "Nothing to act on right now.";
  }
}

/** Parse and normalize a `ccstat quota --json` snapshot with live countdowns and staleness. */
export function parseQuotaSnapshot(rawJson, nowMs = Date.now()) {
  const parsed = typeof rawJson === "string" ? JSON.parse(rawJson) : rawJson;
  if (!parsed || !Array.isArray(parsed.buckets)) {
    throw new Error("Invalid ccstat quota snapshot: missing `buckets` array.");
  }

  const staleAfterSecs = Math.max(5, Number(parsed.stale_after_secs) || 60);
  const generatedMs = Date.parse(parsed.generated_at || "");
  const ageSecs = Number.isFinite(generatedMs)
    ? Math.max(0, (nowMs - generatedMs) / 1000)
    : Number.POSITIVE_INFINITY;
  const isFresh = ageSecs <= staleAfterSecs;
  const isStale = ageSecs > staleAfterSecs * 3;

  const buckets = parsed.buckets
    .map((b) => {
      const targetMs = b?.resets_at ? Date.parse(b.resets_at) : Number.NaN;
      const liveSecs = Number.isFinite(targetMs)
        ? Math.trunc((targetMs - nowMs) / 1000)
        : (typeof b?.resets_in_secs === "number" ? b.resets_in_secs : null);
      return {
        ...b,
        resets_in_secs: liveSecs,
        remaining_pct: clampPctOrNull(b?.remaining_pct),
        used_pct: clampPctOrNull(b?.used_pct),
        is_estimate: isEstimateBucket(b),
      };
    })
    .sort((a, b) => {
      const rankDiff = stateUrgencyRank(b?.pacing?.state) - stateUrgencyRank(a?.pacing?.state);
      if (rankDiff !== 0) return rankDiff;
      // Unknown (n/a) percentages sort after every known value.
      const pctDiff = (b?.remaining_pct ?? -1) - (a?.remaining_pct ?? -1);
      if (pctDiff !== 0) return pctDiff;
      return String(a?.id || "").localeCompare(String(b?.id || ""));
    });

  return {
    schema_version: parsed.schema_version ?? 1,
    generated_at: parsed.generated_at ?? new Date(nowMs).toISOString(),
    stale_after_secs: staleAfterSecs,
    from_cache: Boolean(parsed.from_cache),
    age_secs: ageSecs,
    is_fresh: isFresh,
    is_stale: isStale,
    buckets,
    alerts: Array.isArray(parsed.alerts) ? parsed.alerts : [],
    provider_errors: Array.isArray(parsed.provider_errors) ? parsed.provider_errors : [],
  };
}

/** Classify overall snapshot into headline, Herdr toast level, badge text, and top push targets. */
export function classifySummary(snapshot, nowMs = Date.now()) {
  const buckets = Array.isArray(snapshot?.buckets) ? snapshot.buckets : [];
  const alerts = Array.isArray(snapshot?.alerts) ? snapshot.alerts : [];
  const pushBuckets = buckets.filter((b) => b?.pacing?.state === "push_hard");
  const upgradeBuckets = buckets.filter((b) => b?.pacing?.state === "upgrade_tier");
  const warningBuckets = buckets.filter((b) =>
    ["throttle", "exhausted"].includes(b?.pacing?.state),
  );

  const top = buckets[0] ?? null;
  const topState = top?.pacing?.state || "unknown";
  const topPct = top ? formatPctText(top.remaining_pct) : "n/a";
  const topReset = top ? formatCountdown(top.resets_in_secs, top.resets_at ?? null, nowMs) : "-";

  let headline = "No quota windows";
  let badge = "EMPTY";
  let level = "info";

  if (pushBuckets.length > 0) {
    const p0 = pushBuckets[0];
    const pReset = formatCountdown(p0.resets_in_secs, p0.resets_at ?? null, nowMs);
    headline = `PUSH! ${shortProviderLabel(p0, buckets)} ${p0.window_label} (${formatPctText(p0.remaining_pct)} · ${pReset})`;
    badge = `PUSH! (${pushBuckets.length})`;
    level = "warning";
  } else if (warningBuckets.length > 0) {
    const w0 = warningBuckets[0];
    headline = `${stateShortTag(w0.pacing.state)} ${shortProviderLabel(w0, buckets)} ${w0.window_label} (${formatPctText(w0.remaining_pct)})`;
    badge = stateShortTag(w0.pacing.state);
    level = "error";
  } else if (upgradeBuckets.length > 0) {
    const u0 = upgradeBuckets[0];
    headline = `UPGRADE ${shortProviderLabel(u0, buckets)} ${u0.window_label} (${formatPctText(u0.remaining_pct)} · ${formatCountdown(u0.resets_in_secs, u0.resets_at ?? null, nowMs)})`;
    badge = "UPGRADE";
    level = "info";
  } else if (top) {
    headline = `Tokenmaxx OK · ${shortProviderLabel(top, buckets)} ${top.window_label} ${topPct} (${topReset})`;
    badge = "OK";
    level = "success";
  }

  return {
    headline,
    badge,
    level,
    urgency: stateUrgencyRank(topState),
    pushBuckets,
    upgradeBuckets,
    warningBuckets,
    topBuckets: buckets.slice(0, 4),
    alertCount: alerts.length,
    isStale: Boolean(snapshot?.is_stale),
  };
}

// Pill priority for one account's representative window: blocking states first.
function pillStateRank(state) {
  switch (state) {
    case "exhausted":
      return 5;
    case "throttle":
      return 4;
    case "push_hard":
      return 3;
    case "upgrade_tier":
      return 2;
    case "on_pace":
      return 1;
    default:
      return 0;
  }
}

/**
 * Whether `a` should represent its account's pill over `b`: the more blocking
 * state (exhausted > throttle > push_hard > upgrade_tier > on_pace), then the
 * lowest known remaining percent, then the shorter window.
 */
function isBetterPillBucket(a, b) {
  const rankDiff = pillStateRank(a?.pacing?.state) - pillStateRank(b?.pacing?.state);
  if (rankDiff !== 0) return rankDiff > 0;
  const ap = a?.remaining_pct ?? Number.POSITIVE_INFINITY;
  const bp = b?.remaining_pct ?? Number.POSITIVE_INFINITY;
  if (ap !== bp) return ap < bp;
  return (windowMinutes(a) ?? Number.POSITIVE_INFINITY) < (windowMinutes(b) ?? Number.POSITIVE_INFINITY);
}

/**
 * Whether a cached snapshot shows a window whose reset has already passed. ccstat may hold a
 * newer reading of that window (an OMP row that reset while its native twin is current), so
 * a fresh-but-outlived cache should be re-read through `ccstat quota` instead.
 */
export function snapshotOutlivedReset(snapshot, nowMs = Date.now()) {
  const buckets = Array.isArray(snapshot?.buckets) ? snapshot.buckets : [];
  return buckets.some((b) => {
    const resetMs = b?.resets_at ? Date.parse(b.resets_at) : Number.NaN;
    return Number.isFinite(resetMs) && resetMs <= nowMs;
  });
}

/**
 * Compact sidebar pills: one per account, so a second window of one account never hides
 * another account. Accounts are ordered by `account_order` (unset last); ties keep the
 * order of their first bucket in `parseQuotaSnapshot` order. Each pill shows that
 * account's most binding window (see `isBetterPillBucket`).
 */
export function formatSidebarPills(snapshot, maxItems = 3, nowMs = Date.now()) {
  const buckets = Array.isArray(snapshot?.buckets) ? snapshot.buckets : [];
  const byAccount = new Map();
  for (const b of buckets) {
    // One account seen through two providers (native Claude and an OMP login) shares
    // ccstat's `account_key`, so it gets one pill.
    const key = b?.account_key ? `key|${b.account_key}` : `${b?.provider}|${b?.account ?? ""}`;
    const current = byAccount.get(key);
    if (!current || isBetterPillBucket(b, current)) byAccount.set(key, b);
  }
  const perAccount = [...byAccount.values()];
  return sortByAccountOrder(perAccount).slice(0, Math.max(1, maxItems)).map((b) => {
    const state = b?.pacing?.state || "unknown";
    const known = clampPctOrNull(b?.remaining_pct);
    const pct = known === null ? null : Math.round(known);
    return {
      id: b?.id || `${b?.provider}-${b?.window_label}`,
      label: `${shortProviderLabel(b, buckets, { compact: true })} ${b?.window_label || ""}`.trim(),
      pct,
      pctText: formatPctText(known),
      resetText: formatCountdown(b?.resets_in_secs, b?.resets_at ?? null, nowMs),
      state,
      tag: stateShortTag(state),
      colorKey: stateColorKey(state),
    };
  });
}

/** Build a ready-to-paste token-maxxing kickoff prompt from surplus quota buckets. */
export function buildKickoffPrompt(snapshot, nowMs = Date.now()) {
  const buckets = Array.isArray(snapshot?.buckets) ? snapshot.buckets : [];
  const targets = buckets.filter((b) =>
    ["push_hard", "upgrade_tier"].includes(b?.pacing?.state),
  );
  const chosen = targets.length > 0 ? targets : buckets.slice(0, 2);

  if (chosen.length === 0) {
    return "Check `ccstat quota --json` and review remaining subscription capacity before starting a flagship session.";
  }

  const lines = chosen.slice(0, 3).map((b) => {
    const pct = formatPctText(b.remaining_pct);
    const reset = formatCountdown(b.resets_in_secs, b.resets_at ?? null, nowMs);
    const surplus =
      typeof b.pacing?.surplus_pct === "number"
        ? ` (+${Math.round(b.pacing.surplus_pct)}% surplus)`
        : "";
    return `- ${b.provider} (${b.account}/${b.window_label}${isEstimateBucket(b) ? ", estimate" : ""}): ${pct} left, resets in ${reset}${surplus} — ${actionLabel(b.pacing?.suggested_action)}`;
  });

  return [
    "Tokenmaxx window active — prioritize high-value work on our highest-headroom provider/tier before quota resets:",
    ...lines,
    "Switch to flagship / fast mode (highest reasoning effort or parallel delegates) for approved backlog items.",
  ].join("\n");
}

function normalizeStateMap(prevState) {
  if (!prevState || typeof prevState !== "object" || typeof prevState.buckets !== "object") {
    return { schema_version: 1, buckets: {} };
  }
  return { schema_version: 1, buckets: { ...prevState.buckets } };
}

/**
 * Decide which alert outputs one card delivers. Toasts (and the cooldown state
 * they consume) belong to the toast owner, or to any card when forced; the
 * dock badge follows `dockBadge` alone, whoever owns the toasts.
 */
export function alertDeliveryPlan({ toastOwner = false, dockBadge = false, force = false } = {}) {
  const toast = toastOwner === true || force === true;
  const badge = dockBadge === true;
  return { evaluate: toast || badge, toast, badge };
}

/**
 * Resolve where ccstat runs from a `{ machine, ccstatBin }` source (layout
 * props, or the target a sidebar shares for palette dialogs).
 *
 * `machine` must be a non-empty string (a Herdr machine name) or null/absent
 * (local). Anything else is a config error: Herdr would ignore an invalid `on`
 * and run locally, so the data would be mislabelled as the remote machine's.
 */
export function resolveQuotaTarget(source) {
  const src = source && typeof source === "object" ? source : {};
  const ccstatBin =
    typeof src.ccstatBin === "string" && src.ccstatBin.trim() !== "" ? src.ccstatBin : "ccstat";
  const raw = src.machine;
  if (raw === undefined || raw === null) {
    return { machine: null, ccstatBin, error: null };
  }
  if (typeof raw === "string" && raw.trim() !== "") {
    return { machine: raw, ccstatBin, error: null };
  }
  return {
    machine: null,
    ccstatBin,
    error: `Invalid "machine" prop (${JSON.stringify(raw) ?? String(raw)}): use a machine name from \`hc machine ls\`, or null / remove it to run locally.`,
  };
}

/** Where a view's numbers come from, shown in the dialog header and remote toasts. */
export function targetLabel(target) {
  return target?.machine ? `on ${target.machine}` : "local";
}

/** Window sizes of the budget, by state. Minimized keeps the width it came from and shows the title bar only. */
export const BUDGET_WINDOW_SIZES = {
  normal: { width: 900, height: 680 },
  expanded: { width: 1080, height: 800 },
  min: { height: 58 },
};

/**
 * The overlay spec of the budget window: one movable window (Herdr keeps its spot by
 * `key`), reopened in place to change state. A minimized window remembers which state
 * restore returns to.
 */
export function budgetWindow(target, state = "normal", restore = "normal") {
  const back = restore === "expanded" ? "expanded" : "normal";
  const shown = Object.hasOwn(BUDGET_WINDOW_SIZES, state) ? state : "normal";
  const props = {
    view: "overlay",
    ccstatBin: target?.ccstatBin ?? null,
    machine: target?.machine ?? null,
    windowState: shown,
  };
  if (shown === "min") props.restoreState = back;
  const size = shown === "min"
    ? { width: BUDGET_WINDOW_SIZES[back].width, height: BUDGET_WINDOW_SIZES.min.height }
    : BUDGET_WINDOW_SIZES[shown];
  return { mod: "tokenmaxx", kind: "window", key: "tokenmaxx", ...size, props };
}

/**
 * Drop a toast's click action when its sender cannot vouch for where the click goes.
 * Herdr's `mod.open` carries no props, so the dialog it opens reads the shared sidebar
 * target; only a sidebar card, which re-stamps that target as it sends, can promise it.
 */
export function toastForSender(toast, { opensSharedTarget = false } = {}) {
  if (!toast || opensSharedTarget || !("action" in toast)) return toast;
  const { action: _action, ...rest } = toast;
  return rest;
}

/**
 * Whether the shared sidebar target belongs to another live sidebar reading a different
 * machine or ccstat: that sidebar may re-stamp it before a toast is clicked.
 */
export function sharedTargetConflicts(sharedTarget, target, nowMs, maxAgeMs = SHARED_TARGET_MAX_AGE_MS) {
  const seenAt = sharedTarget?.seenAt;
  if (!Number.isFinite(seenAt) || nowMs - seenAt > maxAgeMs) return false;
  const theirs = resolveQuotaTarget(sharedTarget);
  return theirs.machine !== (target?.machine ?? null) || theirs.ccstatBin !== (target?.ccstatBin ?? "ccstat");
}

/** Prefix a toast with its machine when the reporting card reads a remote one. */
export function labelToastForTarget(toast, target) {
  if (!toast || !target?.machine) return toast;
  return { ...toast, title: `[${target.machine}] ${toast.title ?? ""}`.trimEnd() };
}

/** How long a sidebar's shared target stays valid without a re-stamp (3 refresh ticks). */
export const SHARED_TARGET_MAX_AGE_MS = 90_000;

/**
 * Pick the props a dialog resolves its target from. A dialog whose own props
 * name a `machine` or `ccstatBin` (an overlay, or a card's details view) uses
 * them. A palette dialog has neither, so it uses the target a mounted sidebar
 * shares, but only while that sidebar keeps re-stamping it; a stale entry, from
 * a sidebar that was removed or from a previous app session, falls back to local.
 */
export function dialogTargetSource(ownProps, sharedTarget, nowMs, maxAgeMs = SHARED_TARGET_MAX_AGE_MS) {
  const own = ownProps && typeof ownProps === "object" ? ownProps : {};
  if ("machine" in own || "ccstatBin" in own) {
    return own;
  }
  const seenAt = sharedTarget?.seenAt;
  if (typeof seenAt === "number" && Number.isFinite(seenAt) && nowMs - seenAt >= 0 && nowMs - seenAt <= maxAgeMs) {
    return sharedTarget;
  }
  return {};
}

/** Evaluate independent Herdr Desktop toast/sound/badge alert delivery with 30m cooldown. */
export function evaluateDesktopAlerts(
  snapshot,
  prevState,
  { cooldownSecs = DEFAULT_DESKTOP_COOLDOWN_SECS, nowMs = Date.now(), force = false } = {},
) {
  const nextState = normalizeStateMap(prevState);
  const candidateAlerts = Array.isArray(snapshot?.alerts) ? snapshot.alerts : [];
  const summary = classifySummary(snapshot, nowMs);

  const dockBadge =
    summary.pushBuckets.length > 0
      ? "MAX"
      : summary.warningBuckets.length > 0
        ? "!"
        : null;

  const newAlerts = [];
  for (const alert of candidateAlerts) {
    const key = alert?.bucket_id || alert?.alert_id;
    if (!key) continue;
    const prev = nextState.buckets[key];

    let shouldFire = false;
    if (force || !prev) {
      shouldFire = true;
    } else if (stateUrgencyRank(alert.state) > stateUrgencyRank(prev.state)) {
      shouldFire = true;
    } else {
      const prevResetMs = prev.resets_at ? Date.parse(prev.resets_at) : Number.NaN;
      const nextResetMs = alert.resets_at ? Date.parse(alert.resets_at) : Number.NaN;
      if (
        Number.isFinite(nextResetMs) &&
        (!Number.isFinite(prevResetMs) || Math.abs(nextResetMs - prevResetMs) > 60_000)
      ) {
        shouldFire = true;
      } else {
        const prevAtMs = prev.alerted_at ? Date.parse(prev.alerted_at) : Number.NaN;
        if (!Number.isFinite(prevAtMs) || (nowMs - prevAtMs) / 1000 >= cooldownSecs) {
          shouldFire = true;
        }
      }
    }

    if (shouldFire) {
      newAlerts.push(alert);
    }
  }

  newAlerts.sort((a, b) => stateUrgencyRank(b?.state) - stateUrgencyRank(a?.state));

  if (newAlerts.length === 0) {
    return {
      nextState,
      newAlerts: [],
      toast: null,
      sound: null,
      dockBadge,
    };
  }

  const emittedIso = new Date(nowMs).toISOString();
  for (const alert of newAlerts) {
    const key = alert?.bucket_id || alert?.alert_id;
    if (key) {
      nextState.buckets[key] = {
        state: alert.state,
        resets_at: alert.resets_at ?? null,
        alerted_at: emittedIso,
      };
    }
  }

  const top = newAlerts[0];
  const level =
    top.state === "push_hard"
      ? "warning"
      : top.state === "upgrade_tier"
        ? "info"
        : "error";
  const timeout = level === "warning" || level === "error" ? 8000 : 5000;
  const sound =
    top.state === "push_hard" || top.state === "upgrade_tier" ? "done" : "blocked";

  const title =
    newAlerts.length === 1
      ? `Tokenmaxx ${stateShortTag(top.state)}: ${shortProviderLabel(top, snapshot?.buckets)} ${top.window_label} (${formatPctText(top.remaining_pct)} left)`
      : `Tokenmaxx ${stateShortTag(top.state)}: ${newAlerts.length} quota alerts ready`;

  const body =
    newAlerts.length === 1
      ? `${actionLabel(top.suggested_action)} — ${top.detail}`
      : newAlerts
          .slice(0, 3)
          .map(
            (a) =>
              `${stateShortTag(a.state)} ${shortProviderLabel(a, snapshot?.buckets)} ${a.window_label} (${formatPctText(a.remaining_pct)})`,
          )
          .join(" · ");

  return {
    nextState,
    newAlerts,
    toast: {
      title,
      body,
      level,
      timeout,
      action: { name: "mod.open", args: { name: "tokenmaxx" } },
    },
    sound,
    dockBadge,
  };
}
