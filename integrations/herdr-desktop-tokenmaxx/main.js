// Native Herdr Desktop (dev.herdr.app) GPUI mod for `ccstat quota`.
// Supports both compact sidebar placement (`view: "sidebar"`) and full
// interactive overlay details (`view: "overlay"`), clickable toasts, and
// one-click kickoff prompt copy.

import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import {
  exec,
  readTextFile,
  home,
  theme,
  props,
  checking,
  window,
  notify,
  playSound,
  setBadge,
  openOverlay,
  closeOverlay,
  run,
  nextCommand,
} from "herdr";
import {
  actionLabel,
  buildKickoffPrompt,
  classifySummary,
  evaluateDesktopAlerts,
  formatCountdown,
  formatPctText,
  formatSidebarPills,
  isEstimateBucket,
  parseQuotaSnapshot,
  stateColorKey,
  stateShortTag,
} from "./quota-logic.js";

const ALERT_STORAGE_KEY = "tokenmaxx:desktopAlertState:v1";

function loadPersistedAlertState() {
  try {
    const raw = localStorage.getItem(ALERT_STORAGE_KEY);
    return raw ? JSON.parse(raw) : null;
  } catch {
    return null;
  }
}

function savePersistedAlertState(state) {
  try {
    localStorage.setItem(ALERT_STORAGE_KEY, JSON.stringify(state));
  } catch {}
}

export default class TokenmaxxMod extends View {
  init(_props, cx) {
    this.snapshot = null;
    this.error = null;
    this.loading = false;
    this.copied = false;
    this.fetchSeq = 0;
    this.lastAlertState = null;
    this.lastDockBadge = null;

    if (checking()) {
      return;
    }

    this.lastAlertState = loadPersistedAlertState();

    cx.timer.every(30_000, (tickCx) => {
      if (window()?.visible === false) {
        return;
      }
      this.refresh(tickCx, { live: false, checkAlerts: true });
    });

    cx.timer.every(60_000, (tickCx) => {
      if (window()?.visible === false || !this.snapshot) {
        return;
      }
      tickCx.notify();
    });

    cx.spawn(async (cmdCx) => {
      for (;;) {
        const command = await nextCommand();
        if (command === "refresh") {
          this.refresh(cmdCx, { live: true, checkAlerts: true });
        } else if (command === "alert") {
          this.refresh(cmdCx, { live: true, checkAlerts: true, forceAlert: true });
        }
      }
    });

    this.refresh(cx, { live: false, checkAlerts: true });
  }

  isSidebarMode() {
    const view = props()?.view;
    return view === "sidebar" || view === "bar";
  }

  isToastOwner() {
    const p = props() ?? {};
    return Boolean(p.toastOwner === true || p.view === "sidebar");
  }

  ccstatBin() {
    return props()?.ccstatBin || "ccstat";
  }

  // A Herdr machine name: run ccstat there instead of on the computer showing the window.
  machine() {
    return props()?.machine || null;
  }

  refresh(cx, { live = false, checkAlerts = true, forceAlert = false } = {}) {
    const seq = ++this.fetchSeq;
    this.loading = true;
    cx.notify();

    cx.spawn(async (asyncCx) => {
      const nowMs = Date.now();
      let parsed = null;
      let errMsg = null;

      try {
        // ccstat keeps its own short cache, so a remote machine skips this local file and asks ccstat directly.
        if (!live && !this.machine()) {
          const userHome = home().replace(/\\/g, "/").replace(/\/$/, "");
          const platform = window()?.platform;
          const candidates =
            platform === "macos"
              ? [
                  `${userHome}/Library/Caches/ccstat/quota-snapshot.json`,
                  `${userHome}/.cache/ccstat/quota-snapshot.json`,
                ]
              : platform === "windows"
                ? [
                    `${userHome}/AppData/Local/ccstat/quota-snapshot.json`,
                    `${userHome}/.cache/ccstat/quota-snapshot.json`,
                  ]
                : [`${userHome}/.cache/ccstat/quota-snapshot.json`];
          for (const cachePath of candidates) {
            const cachedRaw = await readTextFile(cachePath);
            if (cachedRaw) {
              const candidate = parseQuotaSnapshot(cachedRaw, nowMs);
              if (candidate.is_fresh) {
                parsed = candidate;
                break;
              }
            }
          }
        }

        if (!parsed) {
          const args = live ? ["quota", "--json", "--no-cache"] : ["quota", "--json"];
          const res = await exec(this.ccstatBin(), args, { timeout: 15_000, on: this.machine() });
          if (res.code === 0 && res.stdout) {
            parsed = parseQuotaSnapshot(res.stdout, Date.now());
          } else {
            errMsg = (res.stderr || res.stdout || `ccstat exited ${res.code}`).trim();
          }
        }
      } catch (err) {
        errMsg = err?.message ? String(err.message) : String(err);
      }

      if (seq !== this.fetchSeq) {
        return;
      }

      this.loading = false;
      if (parsed) {
        this.snapshot = parsed;
        this.error = null;
        if (checkAlerts || forceAlert) {
          this.applyAlerts(parsed, { force: forceAlert });
        }
      } else if (errMsg) {
        this.error = errMsg;
      }
      asyncCx.notify();
    });
  }

  applyAlerts(snapshot, { force = false } = {}) {
    if (!this.isToastOwner() && !force) {
      return;
    }

    const evaluation = evaluateDesktopAlerts(snapshot, this.lastAlertState, {
      cooldownSecs: 1800,
      nowMs: Date.now(),
      force,
    });
    this.lastAlertState = evaluation.nextState;
    savePersistedAlertState(evaluation.nextState);

    if (props()?.dockBadge === true && evaluation.dockBadge !== this.lastDockBadge) {
      this.lastDockBadge = evaluation.dockBadge;
      setBadge(evaluation.dockBadge);
    }

    if (evaluation.toast) {
      notify(evaluation.toast);
      if (evaluation.sound) {
        playSound(evaluation.sound);
      }
    }
  }

  openDetails() {
    openOverlay({
      mod: "tokenmaxx",
      props: { view: "overlay", ccstatBin: this.ccstatBin(), machine: this.machine() },
      kind: "dialog",
      width: 740,
      height: 540,
    });
  }

  renderSidebarCard(t) {
    const nowMs = Date.now();
    const summary = classifySummary(this.snapshot, nowMs);
    const pills = formatSidebarPills(this.snapshot, 3, nowMs);
    const top = summary.topBuckets[0] ?? null;
    const dotColor = this.error
      ? t.blocked
      : top
        ? (t[stateColorKey(top.pacing?.state)] ?? t.muted)
        : t.dim;
    // Unknown (n/a) percentages draw an empty bar but are never labelled 0%.
    const fillPct = top && typeof top.remaining_pct === "number" ? Math.round(top.remaining_pct) : 0;
    const fillPx = Math.max(0, Math.min(220, Math.round((fillPct / 100) * 220)));

    return v_flex()
      .id("tokenmaxx-sidebar-card")
      .size_full()
      .px(10)
      .py(6)
      .gap(4)
      .justify_between()
      .bg(t.chrome)
      .border_t(1)
      .border_color(t.border)
      .cursor_pointer()
      .hover((s) => s.bg(t.hover))
      .tooltip("Open Tokenmaxx Quota Dashboard")
      .on_click(() => this.openDetails())
      .child(
        h_flex()
          .gap(6)
          .items_center()
          .justify_between()
          .child(
            h_flex()
              .gap(6)
              .flex_1()
              .min_w(0)
              .items_center()
              .child(div().size(7).rounded_full().flex_none().bg(dotColor))
              .child(
                div()
                  .flex_1()
                  .min_w(0)
                  .truncate()
                  .text_size(11.5)
                  .font_semibold()
                  .text_color(t.foreground)
                  .child(
                    this.error
                      ? "Quota: check ccstat"
                      : this.snapshot
                        ? summary.headline
                        : "Loading quota…",
                  ),
              ),
          )
          .child(
            div()
              .flex_none()
              .text_size(10.5)
              .text_color(t.dim)
              .child(summary.isStale ? "STALE" : this.loading ? "…" : summary.badge),
          ),
      )
      .child(
        h_flex()
          .gap(8)
          .items_center()
          .overflow_hidden()
          .when(pills.length > 0, (el) =>
            el.children(
              pills.map((pill) =>
                div()
                  .flex_none()
                  .text_size(10.5)
                  .text_color(t[pill.colorKey] ?? t.muted)
                  .child(`${pill.label} ${pill.pctText}`),
              ),
            ),
          )
          .when(pills.length === 0, (el) =>
            el.child(div().text_size(10.5).text_color(t.dim).child("Click to view windows")),
          ),
      )
      .child(
        div()
          .w(220)
          .h(3)
          .rounded(2)
          .overflow_hidden()
          .bg(t.raised)
          .child(div().h_full().w(fillPx).bg(dotColor)),
      );
  }

  renderBucketRow(t, bucket, idx, nowMs) {
    const state = bucket?.pacing?.state || "unknown";
    const color = t[stateColorKey(state)] ?? t.muted;
    const pctKnown = typeof bucket.remaining_pct === "number";
    const pct = pctKnown ? Math.round(bucket.remaining_pct) : 0;
    const pctText = formatPctText(bucket.remaining_pct);
    const trackW = 132;
    const fillW = Math.max(0, Math.min(trackW, Math.round((pct / 100) * trackW)));
    const reset = formatCountdown(bucket.resets_in_secs, bucket.resets_at ?? null, nowMs);
    const estimate = isEstimateBucket(bucket);
    const providerLabel =
      (!bucket.account || bucket.account === "default" || bucket.account === bucket.provider
        ? bucket.provider
        : `${bucket.provider}:${bucket.account}`) + (estimate ? "/est" : "");
    const groupText = bucket.group && bucket.group !== "local-est" ? ` · ${bucket.group}` : "";

    return h_flex()
      .id(`tm-row-${idx}`)
      .w_full()
      .px(12)
      .py(8)
      .gap(12)
      .items_center()
      .rounded(7)
      .bg(t.surface)
      .border_1()
      .border_color(t.border)
      .child(
        v_flex()
          .flex_1()
          .min_w(0)
          .gap(2)
          .child(
            h_flex()
              .gap(6)
              .items_center()
              .child(div().size(7).rounded_full().flex_none().bg(color))
              .child(
                div()
                  .truncate()
                  .font_semibold()
                  .text_size(13)
                  .text_color(t.foreground)
                  .child(`${providerLabel}${groupText}`),
              )
              .child(
                div()
                  .flex_none()
                  .px(6)
                  .py(1)
                  .rounded(4)
                  .bg(t.raised)
                  .text_size(11)
                  .text_color(t.muted)
                  .child(
                    estimate
                      ? `${bucket.window_label} · local estimate`
                      : bucket.plan_type
                        ? `${bucket.window_label} · ${bucket.plan_type}`
                        : bucket.window_label,
                  ),
              ),
          )
          .child(
            div()
              .truncate()
              .text_size(11.5)
              .text_color(t.muted)
              .child(bucket?.pacing?.recommendation || ""),
          ),
      )
      .child(
        v_flex()
          .w(trackW)
          .flex_none()
          .gap(4)
          .child(
            h_flex()
              .justify_between()
              .text_size(11.5)
              .child(div().font_semibold().text_color(t.foreground).child(`${pctText} left`))
              .child(div().text_color(t.dim).child(reset === "-" ? "no reset" : `in ${reset}`)),
          )
          .child(
            div()
              .w(trackW)
              .h(6)
              .rounded(3)
              .overflow_hidden()
              .bg(t.raised)
              .child(div().h_full().w(fillW).bg(color)),
          ),
      )
      .child(
        div()
          .w(78)
          .flex_none()
          .px(8)
          .py(4)
          .rounded(6)
          .bg(t.raised)
          .text_size(11)
          .font_semibold()
          .text_color(color)
          .child(stateShortTag(state)),
      );
  }

  renderOverlayView(t) {
    const p = props() ?? {};
    const nowMs = Date.now();
    const summary = classifySummary(this.snapshot, nowMs);
    const buckets = this.snapshot?.buckets ?? [];
    const errors = this.snapshot?.provider_errors ?? [];
    const hasPush = summary.pushBuckets.length > 0 || summary.upgradeBuckets.length > 0;
    const promptText = this.snapshot ? buildKickoffPrompt(this.snapshot, nowMs) : "";

    const actionButton = (id, label, primary, onClick) =>
      h_flex()
        .id(id)
        .h(28)
        .px(10)
        .items_center()
        .rounded(6)
        .border_1()
        .border_color(primary ? t.solid : t.input)
        .bg(primary ? t.solid : t.raised)
        .text_size(12)
        .font_medium()
        .text_color(primary ? t.solid_foreground : t.foreground)
        .cursor_pointer()
        .hover((s) => s.opacity(0.88))
        .on_click(onClick)
        .child(label);

    return v_flex()
      .id("tokenmaxx-overlay")
      .size_full()
      .min_h(0)
      .p(16)
      .gap(12)
      .bg(t.popover)
      .text_size(13)
      .child(
        h_flex()
          .gap(10)
          .items_center()
          .justify_between()
          .child(
            v_flex()
              .flex_1()
              .min_w(0)
              .gap(2)
              .child(
                h_flex()
                  .gap(8)
                  .items_center()
                  .child(
                    div()
                      .text_size(16)
                      .font_semibold()
                      .text_color(t.foreground)
                      .child("Tokenmaxx Quota"),
                  )
                  .child(
                    div()
                      .px(7)
                      .py(2)
                      .rounded(5)
                      .bg(t.raised)
                      .text_size(11)
                      .font_semibold()
                      .text_color(
                        summary.pushBuckets.length > 0
                          ? t.working
                          : summary.warningBuckets.length > 0
                            ? t.blocked
                            : t.done,
                      )
                      .child(summary.badge),
                  ),
              )
              .child(
                div()
                  .truncate()
                  .text_size(12)
                  .text_color(t.muted)
                  .child(
                    this.snapshot
                      ? `${buckets.length} bucket(s) · ${this.snapshot.from_cache ? "cached" : "live"} · ${summary.alertCount} alert(s)${summary.isStale ? " · stale" : ""}`
                      : this.error
                        ? "Failed to load ccstat snapshot"
                        : "Fetching quota windows…",
                  ),
              ),
          )
          .child(
            h_flex()
              .gap(6)
              .flex_none()
              .child(
                actionButton("tm-refresh", this.loading ? "Refreshing…" : "Refresh Live", false, (_e, cx) =>
                  this.refresh(cx, { live: true, checkAlerts: true }),
                ),
              )
              .child(
                actionButton("tm-alert", "Test Alert", false, (_e, cx) =>
                  this.refresh(cx, { live: false, checkAlerts: true, forceAlert: true }),
                ),
              )
              .when(Boolean(p.overlay), (el) =>
                el.child(
                  actionButton("tm-close", "Close", false, () => closeOverlay(p.overlay)),
                ),
              ),
          ),
      )
      .when(Boolean(this.error), (el) =>
        el.child(
          div()
            .p(10)
            .rounded(7)
            .bg(t.surface)
            .border_1()
            .border_color(t.blocked)
            .text_size(12)
            .text_color(t.blocked)
            .child(this.error),
        ),
      )
      .when(Boolean(this.snapshot && hasPush), (el) =>
        el.child(
          h_flex()
            .p(12)
            .gap(10)
            .items_center()
            .justify_between()
            .rounded(8)
            .bg(t.surface)
            .border_1()
            .border_color(t.working)
            .child(
              v_flex()
                .flex_1()
                .min_w(0)
                .gap(2)
                .child(
                  div()
                    .font_semibold()
                    .text_size(12.5)
                    .text_color(t.working)
                    .child("Surplus Headroom Ready — Start Token-Maxxing"),
                )
                .child(
                  div()
                    .text_size(12)
                    .text_color(t.muted)
                    .child(
                      this.snapshot?.alerts?.[0]?.detail ||
                        `Recommended: ${actionLabel(summary.topBuckets[0]?.pacing?.suggested_action)}`,
                    ),
                ),
            )
            .child(
              h_flex()
                .gap(6)
                .flex_none()
                .child(
                  actionButton("tm-copy-prompt", this.copied ? "Copied!" : "Copy Kickoff Prompt", true, (_e, cx) => {
                    cx.write_to_clipboard(promptText);
                    this.copied = true;
                    cx.notify();
                  }),
                )
                .child(
                  actionButton("tm-new-tab", "New Tab", false, () => {
                    if (p.overlay) closeOverlay(p.overlay);
                    run("tab.new", { name: "tokenmaxx" });
                  }),
                ),
            ),
        ),
      )
      .child(
        v_flex()
          .id("tm-list")
          .flex_1()
          .min_h(0)
          .gap(8)
          .overflow_y_scrollbar()
          .when(buckets.length > 0, (el) =>
            el.children(buckets.map((b, i) => this.renderBucketRow(t, b, i, nowMs))),
          )
          .when(buckets.length === 0 && !this.loading && !this.error, (el) =>
            el.child(
              div()
                .p(14)
                .text_color(t.muted)
                .child("No active quota buckets discovered. Run `ccstat quota` in a terminal to verify providers."),
            ),
          )
          .when(errors.length > 0, (el) =>
            el.children(
              errors.map((err, idx) =>
                div()
                  .id(`tm-err-${idx}`)
                  .px(10)
                  .py(6)
                  .rounded(6)
                  .bg(t.surface)
                  .text_size(11.5)
                  .text_color(t.blocked)
                  .child(`Warning · ${err.provider}: ${err.message}`),
              ),
            ),
          ),
      );
  }

  render() {
    const t = theme();
    if (this.isSidebarMode()) {
      return this.renderSidebarCard(t);
    }
    return this.renderOverlayView(t);
  }
}
