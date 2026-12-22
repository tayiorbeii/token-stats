// Native Herdr Desktop (dev.herdr.app) GPUI mod for `ccstat quota`.
// Supports both compact sidebar placement (`view: "sidebar"`) and full
// interactive overlay details (`view: "overlay"`), clickable toasts, and
// one-click kickoff prompt copy, and an in-app editor for the kickoff prompt
// template (shared with Pi and the Herdr TUI plugin through `ccstat quota prompt`).

import { View, div } from "gpui-kit";
import { v_flex, h_flex, Popup, TextareaState, Textarea } from "gpui-base";
import {
  exec,
  readTextFile,
  home,
  theme,
  props,
  shared,
  setShared,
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
  alertDeliveryPlan,
  buildKickoffPrompt,
  buildVerdicts,
  classifySummary,
  describeNoData,
  evaluateDesktopAlerts,
  formatDataAge,
  formatPctText,
  formatResetText,
  formatSidebarPills,
  groupQuotaByLogin,
  paceTickPct,
  parseQuotaSnapshot,
  snapshotOutlivedReset,
  snapshotIsStale,
  verdictStatusText,
  toastForSender,
  sharedTargetConflicts,
  resolveQuotaTarget,
  dialogTargetSource,
  targetLabel,
  labelToastForTarget,
  stateColorKey,
} from "./quota-logic.js";

const ALERT_STORAGE_KEY = "tokenmaxx:desktopAlertState:v1";
const TARGET_KEY = "tokenmaxx:target";

// Cooldown state is kept per machine, so one machine's alert never mutes another's.
function alertStorageKey(machine) {
  return machine ? `${ALERT_STORAGE_KEY}:${machine}` : ALERT_STORAGE_KEY;
}

function loadPersistedAlertState(machine) {
  try {
    const raw = localStorage.getItem(alertStorageKey(machine));
    return raw ? JSON.parse(raw) : null;
  } catch {
    return null;
  }
}

function savePersistedAlertState(machine, state) {
  try {
    localStorage.setItem(alertStorageKey(machine), JSON.stringify(state));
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
    // `undefined` (not null) so a new card's first evaluation always writes the
    // app-wide badge, clearing one a replaced card may have left behind.
    this.lastDockBadge = undefined;
    this.dialogTarget = null;
    // Kickoff prompt rendered by ccstat from the user's template (null until loaded,
    // or when this ccstat predates `quota prompt`; the built-in text is used then).
    this.promptText = null;
    this.editingPrompt = false;
    this.promptInfo = null;
    this.promptState = null;
    this.promptBusy = false;
    this.promptNote = null;
    this.menuOpen = false;
    this.menuClosedAt = 0;
    // The dialog takes the keyboard for R / C / Esc.
    this.handle = cx.focus_handle();

    if (checking()) {
      return;
    }

    if (!this.isSidebarMode()) {
      this.handle.focus();
    }

    // The palette opens the dialog without layout props; it reads the sidebar's
    // target ({ machine, ccstatBin }) from here, once, when it opens.
    // The entry is stamped and re-stamped every tick, so a palette dialog
    // ignores a target left behind by a sidebar that is no longer mounted.
    if (this.isSidebarMode()) {
      this.publishTarget();
    } else {
      this.target();
    }

    this.lastAlertState = loadPersistedAlertState(this.target().machine);

    cx.timer.every(30_000, (tickCx) => {
      if (this.isSidebarMode()) {
        this.publishTarget();
      }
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
        } else if (command === "prompt" && this.isToastOwner()) {
          // One instance (the sidebar card) answers the palette entry.
          this.openPromptDialog();
        }
      }
    });

    if (this.isPromptDialog()) {
      this.openPromptEditor(cx);
      return;
    }

    this.refresh(cx, { live: false, checkAlerts: true });
  }

  isPromptDialog() {
    return props()?.view === "prompt";
  }

  openPromptDialog() {
    const own = props() ?? {};
    openOverlay({
      mod: "tokenmaxx",
      props: { view: "prompt", ccstatBin: own.ccstatBin ?? null, machine: own.machine ?? null },
      kind: "dialog",
      width: 680,
      height: 460,
    });
  }

  isSidebarMode() {
    const view = props()?.view;
    return view === "sidebar" || view === "bar";
  }

  // A sidebar card owns toasts unless its layout says `toastOwner: false`.
  isToastOwner() {
    const p = props() ?? {};
    return p.toastOwner === true || (p.view === "sidebar" && p.toastOwner !== false);
  }

  publishTarget() {
    const p = props() ?? {};
    setShared(TARGET_KEY, {
      machine: p.machine ?? null,
      ccstatBin: p.ccstatBin ?? null,
      seenAt: Date.now(),
    });
  }

  // Where ccstat runs: `{ machine, ccstatBin, error }` (see resolveQuotaTarget).
  // A sidebar card follows its own props. A dialog resolves its target once, when
  // it opens, and keeps it: one opened by a card carries that card's machine (even
  // null, i.e. local); one opened from the palette takes the shared sidebar target.
  target() {
    const p = props() ?? {};
    if (this.isSidebarMode()) {
      return resolveQuotaTarget(p);
    }
    if (!this.dialogTarget) {
      this.dialogTarget = resolveQuotaTarget(
        dialogTargetSource(p, shared(TARGET_KEY), Date.now()),
      );
    }
    return this.dialogTarget;
  }

  refresh(cx, { live = false, checkAlerts = true, forceAlert = false } = {}) {
    const seq = ++this.fetchSeq;
    const target = this.target();
    if (target.error) {
      // Never exec with an invalid machine: Herdr would run it locally instead.
      this.loading = false;
      this.error = target.error;
      cx.notify();
      return;
    }
    this.loading = true;
    cx.notify();

    cx.spawn(async (asyncCx) => {
      const nowMs = Date.now();
      let parsed = null;
      let errMsg = null;

      try {
        // ccstat keeps its own short cache, so a remote machine skips this local file and asks ccstat directly.
        if (!live && !target.machine) {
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
              if (candidate.is_fresh && !snapshotOutlivedReset(candidate, nowMs)) {
                parsed = candidate;
                break;
              }
            }
          }
        }

        if (!parsed) {
          const args = live ? ["quota", "--json", "--no-cache"] : ["quota", "--json"];
          const res = await exec(target.ccstatBin, args, { timeout: 15_000, on: target.machine });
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
        if (!this.isSidebarMode()) {
          this.loadPromptText(asyncCx);
        }
        if (checkAlerts || forceAlert) {
          this.applyAlerts(parsed, { force: forceAlert });
        }
      } else if (errMsg) {
        this.error = errMsg;
      }
      asyncCx.notify();
    });
  }

  /** Run `ccstat <args>`; resolves { ok, stdout, error }. Never throws. */
  async runCcstat(args) {
    const target = this.target();
    if (target.error) return { ok: false, stdout: "", error: target.error };
    try {
      const res = await exec(target.ccstatBin, args, { timeout: 15_000, on: target.machine });
      if (res.code === 0) return { ok: true, stdout: res.stdout || "", error: null };
      return {
        ok: false,
        stdout: "",
        error: (res.stderr || res.stdout || `ccstat exited ${res.code}`).trim(),
      };
    } catch (err) {
      return { ok: false, stdout: "", error: err?.message ? String(err.message) : String(err) };
    }
  }

  /** Fill the kickoff prompt from the cached snapshot and the user's template. */
  loadPromptText(cx) {
    const gen = (this.promptTextGen = (this.promptTextGen ?? 0) + 1);
    this.promptTextLoading = true;
    cx.spawn(async (asyncCx) => {
      const res = await this.runCcstat(["quota", "prompt"]);
      // A newer render (a later refresh or save) owns the text.
      if (gen !== this.promptTextGen) return;
      this.promptTextLoading = false;
      // The built-in text stands in only when ccstat could not render the user's template.
      this.promptText = res.ok && res.stdout.trim() ? res.stdout.trim() : null;
      asyncCx.notify();
    });
  }

  openPromptEditor(cx) {
    const gen = (this.promptEditorGen = (this.promptEditorGen ?? 0) + 1);
    this.editingPrompt = true;
    this.promptBusy = true;
    this.promptEditorLoading = true;
    this.promptNote = null;
    cx.notify();
    cx.spawn(async (asyncCx) => {
      const res = await this.runCcstat(["--json", "quota", "prompt", "show"]);
      // The editor was closed (or reopened) meanwhile: this load no longer owns it.
      if (gen !== this.promptEditorGen) return;
      this.promptEditorLoading = false;
      this.promptBusy = false;
      let info = null;
      if (res.ok) {
        try {
          info = JSON.parse(res.stdout);
        } catch {}
      }
      if (!info || typeof info.template !== "string") {
        this.promptNote = {
          error: true,
          text: res.error || "This ccstat has no `quota prompt` command. Update ccstat, then try again.",
        };
        asyncCx.notify();
        return;
      }
      this.promptInfo = info;
      if (!this.promptState) {
        this.promptState = TextareaState.new({ value: info.template, rows: 12 });
      } else {
        this.promptState.set_value(info.template);
      }
      this.promptState.focus();
      asyncCx.notify();
    });
  }

  closePromptEditor(cx) {
    // A reopened editor would reload the old template and allow a second, overwriting save.
    if (this.promptSaving) return;
    const overlay = props()?.overlay;
    if (this.isPromptDialog() && overlay) {
      closeOverlay(overlay);
      return;
    }
    this.promptEditorGen = (this.promptEditorGen ?? 0) + 1;
    if (this.promptEditorLoading) {
      this.promptEditorLoading = false;
      this.promptBusy = false;
    }
    this.editingPrompt = false;
    this.promptNote = null;
    this.promptState?.blur();
    // Hand R / C / Esc back to the dialog.
    if (!this.isSidebarMode()) this.handle?.focus();
    cx.notify();
  }

  savePrompt(cx, { reset = false } = {}) {
    if (this.promptBusy) return;
    const text = reset ? "" : (this.promptState?.value() ?? "");
    const resetting = reset || text.trim() === "";
    this.promptBusy = true;
    this.promptSaving = true;
    this.promptNote = null;
    cx.notify();
    cx.spawn(async (asyncCx) => {
      // `--text=` keeps text that starts with "-" from being read as a flag.
      const res = await this.runCcstat(
        resetting ? ["quota", "prompt", "reset"] : ["quota", "prompt", "set", `--text=${text}`],
      );
      this.promptBusy = false;
      this.promptSaving = false;
      if (!res.ok) {
        this.promptNote = { error: true, text: res.error };
        asyncCx.notify();
        return;
      }
      if (resetting && this.promptInfo) {
        this.promptState?.set_value(this.promptInfo.default_template);
      }
      this.promptInfo = this.promptInfo
        ? {
            ...this.promptInfo,
            custom: !resetting,
            template: resetting ? this.promptInfo.default_template : text,
          }
        : this.promptInfo;
      this.promptNote = {
        error: false,
        text: resetting
          ? "Reset to the default prompt."
          : text.includes("{{targets}}")
            ? "Saved. Pi and the Herdr plugin use this prompt too."
            : "Saved, but without {{targets}} the prompt won't list quota windows.",
      };
      this.loadPromptText(asyncCx);
      asyncCx.notify();
    });
  }

  renderPromptEditor(t, actionButton) {
    const info = this.promptInfo;
    return v_flex()
      .id("tm-prompt-editor")
      .flex_1()
      .min_h(0)
      .gap(8)
      .p(12)
      .rounded(8)
      .bg(t.surface)
      .border_1()
      .border_color(t.border)
      .child(
        h_flex()
          .items_center()
          .justify_between()
          .gap(8)
          .child(
            div()
              .font_semibold()
              .text_size(12.5)
              .text_color(t.foreground)
              .child(info ? (info.custom ? "Kickoff prompt (custom)" : "Kickoff prompt (default)") : "Kickoff prompt"),
          )
          .child(
            div()
              .truncate()
              .min_w(0)
              .text_size(11)
              .text_color(t.dim)
              .child(info?.template_path ?? ""),
          ),
      )
      .child(
        div()
          .text_size(11.5)
          .text_color(t.muted)
          .child("{{targets}} becomes the list of quota windows to spend. Clear it all to go back to the default."),
      )
      .child(
        this.promptState
          ? div()
              .id("tm-prompt-textarea")
              .flex_1()
              .min_h(0)
              .p(8)
              .rounded(6)
              .border_1()
              .border_color(t.input)
              .bg(t.background)
              .cursor_text()
              .child(Textarea.new(this.promptState).size_full().text_size(12).text_color(t.foreground))
          : div()
              .flex_1()
              .p(8)
              .text_size(12)
              .text_color(t.dim)
              .child(this.promptBusy ? "Loading template…" : ""),
      )
      .when(Boolean(this.promptNote), (el) =>
        el.child(
          div()
            .text_size(11.5)
            .text_color(this.promptNote.error ? t.blocked : t.done)
            .child(this.promptNote.text),
        ),
      )
      .child(
        h_flex()
          .gap(6)
          .justify_end()
          .child(
            actionButton("tm-prompt-reset", "Reset to Default", false, (_e, cx) =>
              this.savePrompt(cx, { reset: true }),
            ),
          )
          .child(actionButton("tm-prompt-cancel", "Close", false, (_e, cx) => this.closePromptEditor(cx)))
          .child(
            actionButton(
              "tm-prompt-save",
              this.promptBusy ? "Saving…" : "Save Prompt",
              true,
              (_e, cx) => this.savePrompt(cx),
            ),
          ),
      );
  }

  applyAlerts(snapshot, { force = false } = {}) {
    const plan = alertDeliveryPlan({
      toastOwner: this.isToastOwner(),
      dockBadge: props()?.dockBadge,
      force,
    });
    if (!plan.evaluate) {
      return;
    }

    const evaluation = evaluateDesktopAlerts(snapshot, this.lastAlertState, {
      cooldownSecs: 1800,
      nowMs: Date.now(),
      force,
    });

    if (plan.badge && evaluation.dockBadge !== this.lastDockBadge) {
      this.lastDockBadge = evaluation.dockBadge;
      setBadge(evaluation.dockBadge);
    }

    // A badge-only card must not consume the toast owner's cooldown state.
    if (!plan.toast) {
      return;
    }
    this.lastAlertState = evaluation.nextState;
    savePersistedAlertState(this.target().machine, evaluation.nextState);

    if (evaluation.toast) {
      // Herdr's toast action (mod.open) can't carry props, so the dialog it opens
      // takes the shared target: re-stamp ours first, and name a remote machine. When
      // another live sidebar shares a different target it can re-stamp before the
      // click, so the toast then has no click action rather than a wrong one.
      let opensSharedTarget = false;
      if (this.isSidebarMode()) {
        opensSharedTarget = !sharedTargetConflicts(shared(TARGET_KEY), this.target(), Date.now());
        this.publishTarget();
      }
      notify(toastForSender(labelToastForTarget(evaluation.toast, this.target()), { opensSharedTarget }));
      if (evaluation.sound) {
        playSound(evaluation.sound);
      }
    }
  }

  openDetails() {
    const own = props() ?? {};
    openOverlay({
      mod: "tokenmaxx",
      // Raw props: the dialog re-validates them, so a bad `machine` errors there too.
      props: { view: "overlay", ccstatBin: own.ccstatBin ?? null, machine: own.machine ?? null },
      kind: "dialog",
      width: 760,
      height: 700,
    });
  }

  renderSidebarCard(t) {
    const nowMs = Date.now();
    const summary = classifySummary(this.snapshot, nowMs);
    const pills = formatSidebarPills(this.snapshot, 8, nowMs);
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
                    `${this.target().machine ? `[${this.target().machine}] ` : ""}${
                      this.error
                        ? this.target().error
                          ? "Quota: fix machine prop"
                          : "Quota: check ccstat"
                        : this.snapshot
                          ? summary.headline
                          : "Loading quota…"
                    }`,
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
          .flex_wrap()
          .gap_x(8)
          .gap_y(1)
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

  // Every colour below is ccstat's own pacing state for that bucket; nothing re-derives it.
  tone(t, state) {
    return t[stateColorKey(state)] ?? t.muted;
  }

  copyPrompt(cx) {
    // Until ccstat renders this snapshot's prompt, Copy would hand over an older or built-in text.
    if (!this.snapshot || this.promptTextLoading) return;
    // Same gate as the USE NOW card: no copy of advice that went out of date or reset.
    if (buildVerdicts(this.snapshot, Date.now()).useNow.length === 0) return;
    // ccstat's render of the user's template; the built-in text when this ccstat has none.
    cx.write_to_clipboard(this.promptText ?? buildKickoffPrompt(this.snapshot, Date.now()));
    this.copied = true;
    cx.notify();
  }

  closeMenu(cx) {
    this.menuOpen = false;
    this.menuClosedAt = Date.now();
    cx.notify();
  }

  onOverlayKey(e, cx) {
    const key = e.keystroke;
    if (this.editingPrompt) {
      // Letters belong to the prompt text box; Esc leaves the editor.
      if (key !== "escape") return;
      this.closePromptEditor(cx);
    } else if (key === "escape") {
      if (this.menuOpen) this.closeMenu(cx);
      else if (props()?.overlay) closeOverlay(props().overlay);
    } else if (key === "r") {
      this.refresh(cx, { live: true, checkAlerts: true });
    } else if (key === "c") {
      this.copyPrompt(cx);
    } else {
      return;
    }
    cx.stop_propagation();
  }

  button(t, id, label, { primary = false, hint = null, tooltip = null, onClick }) {
    return h_flex()
      .id(id)
      .flex_none()
      .h(26)
      .px(10)
      .gap(8)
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
      .when(Boolean(tooltip), (el) => el.tooltip(tooltip))
      .on_click(onClick)
      .child(label)
      .when(Boolean(hint), (el) => el.child(div().text_size(10.5).opacity(0.6).child(hint)));
  }

  renderMoreMenu(t) {
    const p = props() ?? {};
    const trigger = h_flex()
      .id("tm-more")
      .flex_none()
      .w(28)
      .h(26)
      .items_center()
      .justify_center()
      .rounded(6)
      .border_1()
      .border_color(t.input)
      .bg(this.menuOpen ? t.hover : t.raised)
      .text_size(14)
      .text_color(t.muted)
      .cursor_pointer()
      .hover((s) => s.bg(t.hover))
      .tooltip("More actions")
      .on_click((_e, cx) => {
        // The press that closed the menu from outside lands here too; don't reopen it.
        if (Date.now() - (this.menuClosedAt ?? 0) < 250) return;
        this.menuOpen = !this.menuOpen;
        cx.notify();
      })
      .child("⋯");
    const item = (id, label, detail, onClick) =>
      v_flex()
        .id(id)
        .px(10)
        .py(6)
        .gap(1)
        .rounded(6)
        .cursor_pointer()
        .hover((s) => s.bg(t.hover))
        .on_click(onClick)
        .child(div().text_size(12.5).text_color(t.foreground).child(label))
        .child(div().text_size(11).text_color(t.dim).child(detail));
    const menu = v_flex()
      .id("tm-more-menu")
      .w(240)
      .mt(4)
      .p(4)
      .gap(2)
      .rounded(8)
      .bg(t.raised)
      .border_1()
      .border_color(t.input)
      .on_mouse_down_out((_e, cx) => this.closeMenu(cx))
      .child(
        item("tm-edit-prompt", "Edit kickoff prompt", "Change the template Copy fills in", (_e, cx) => {
          this.closeMenu(cx);
          this.openPromptEditor(cx);
        }),
      )
      .child(
        item("tm-alert", "Send test alert", "Toast the current alerts now", (_e, cx) => {
          this.closeMenu(cx);
          this.refresh(cx, { live: false, checkAlerts: true, forceAlert: true });
        }),
      )
      .child(
        item("tm-new-tab", "New tab for token-maxxing", "Closes this dialog", () => {
          if (p.overlay) closeOverlay(p.overlay);
          run("tab.new", { name: "tokenmaxx" });
        }),
      );
    return Popup.new("tm-more-popup", trigger)
      .anchor("top_right")
      .when(Boolean(this.menuOpen), (el) => el.content(menu));
  }

  // Remaining-quota bar with an even-pace tick: the share of the window's time still left.
  renderBar(t, id, bucket, color, nowMs, thickness) {
    const pct = typeof bucket.remaining_pct === "number" ? bucket.remaining_pct : 0;
    const tick = paceTickPct(bucket, nowMs);
    const height = thickness + 6;
    return div()
      .id(id)
      .flex_1()
      .min_w(0)
      .h(height)
      .relative()
      .when(tick !== null, (el) =>
        el.tooltip(`Tick = even pace: ${Math.round(tick)}% of this window's time is left`),
      )
      .child(
        div()
          .absolute()
          .left(0)
          .right(0)
          .top(3)
          .h(thickness)
          .rounded(thickness / 2)
          .overflow_hidden()
          .bg(t.raised)
          .child(div().h_full().w(`${pct}%`).bg(color)),
      )
      .when(tick !== null, (el) =>
        el.child(
          div()
            .absolute()
            .top(0)
            .left(`${tick}%`)
            .w(2)
            .h(height)
            .rounded(1)
            .bg(t.foreground)
            .opacity(0.7),
        ),
      );
  }

  renderWindowRow(t, row, nowMs) {
    const b = row.bucket;
    const color = this.tone(t, b.pacing?.state);
    const label = row.model ? `${row.label} · ${row.model} cap` : row.label;
    return h_flex()
      .h(22)
      .gap(12)
      .items_center()
      .child(
        h_flex()
          .w(150)
          .flex_none()
          .min_w(0)
          .gap(6)
          .items_center()
          .child(div().flex_none().text_size(12.5).text_color(t.foreground).child(label))
          .when(Boolean(row.pool), (el) =>
            el.child(div().min_w(0).truncate().text_size(11.5).text_color(t.dim).child(row.pool)),
          ),
      )
      .child(this.renderBar(t, `tm-bar-${b.id}`, b, color, nowMs, 6))
      .child(
        h_flex()
          .w(196)
          .flex_none()
          .justify_end()
          .gap(5)
          .text_size(12)
          .child(div().font_semibold().text_color(t.foreground).child(formatPctText(b.remaining_pct)))
          .child(div().text_color(t.muted).child(b.pacing?.state === "blocked"
            ? "· weekly limit exhausted"
            : `· ${formatResetText(b, nowMs)}`)),
      );
  }

  renderCapRow(t, cap, nowMs) {
    const b = cap.bucket;
    const color = this.tone(t, b.pacing?.state);
    const empty = b.pacing?.state === "exhausted";
    return h_flex()
      .h(18)
      .gap(12)
      .items_center()
      .child(
        div()
          .w(150)
          .flex_none()
          .pl(14)
          .truncate()
          .text_size(11.5)
          .text_color(empty ? color : t.muted)
          .child(`↳ ${cap.model} cap`),
      )
      .child(this.renderBar(t, `tm-bar-${b.id}`, b, color, nowMs, 3))
      .child(
        h_flex()
          .w(196)
          .flex_none()
          .justify_end()
          .gap(5)
          .text_size(11.5)
          .child(div().text_color(empty ? color : t.muted).child(formatPctText(b.remaining_pct)))
          .child(div().text_color(t.dim).child(`· ${formatResetText(b, nowMs)}`)),
      );
  }

  renderLogin(t, login, nowMs) {
    return v_flex()
      .gap(3)
      .child(
        h_flex()
          .gap(6)
          .pb(2)
          .items_center()
          .text_size(11)
          .font_semibold()
          .child(div().text_color(t.muted).child(login.familyTitle.toUpperCase()))
          .when(Boolean(login.name), (el) =>
            el
              .child(div().text_color(t.dim).child("·"))
              .child(div().text_color(t.foreground).child(login.name)),
          )
          .child(div().flex_1())
          .when(Boolean(login.plan), (el) =>
            el.child(div().font_normal().text_color(t.dim).child(login.plan)),
          ),
      )
      .children(
        login.rows.flatMap((row) => [
          this.renderWindowRow(t, row, nowMs),
          ...row.caps.map((cap) => this.renderCapRow(t, cap, nowMs)),
        ]),
      );
  }

  renderVerdictCard(t, key, label, color, items, action = null) {
    const shown = items.slice(0, 3);
    return v_flex()
      .id(`tm-card-${key}`)
      .flex_1()
      .min_w(0)
      .p(12)
      .gap(8)
      .rounded(8)
      .bg(t.surface)
      .border_1()
      .border_color(t.border)
      .child(div().text_size(10.5).font_semibold().text_color(color).child(label))
      .children(
        shown.map((item) =>
          h_flex()
            .gap(8)
            .items_start()
            .child(div().mt(5).size(6).flex_none().rounded_full().bg(this.tone(t, item.state)))
            .child(
              v_flex()
                .flex_1()
                .min_w(0)
                .gap(1)
                .child(
                  div()
                    .truncate()
                    .text_size(12.5)
                    .font_semibold()
                    .text_color(t.foreground)
                    .child(item.title),
                )
                .child(div().text_size(11.5).text_color(t.muted).child(item.detail)),
            ),
        ),
      )
      .when(items.length > shown.length, (el) =>
        el.child(div().text_size(11).text_color(t.dim).child(`+${items.length - shown.length} more below`)),
      )
      .when(Boolean(action), (el) => el.child(h_flex().pt(2).child(action)));
  }

  renderOverlayView(t) {
    const p = props() ?? {};
    const nowMs = Date.now();
    const snapshot = this.snapshot;
    const { logins, noData } = groupQuotaByLogin(snapshot);
    const verdicts = buildVerdicts(snapshot, nowMs);
    const verdictNote = snapshot ? verdictStatusText(verdicts) : null;
    const noDataLine = describeNoData(noData);
    const errors = snapshot?.provider_errors ?? [];
    const stale = snapshotIsStale(snapshot, nowMs);
    const ageText = snapshot
      ? `${formatDataAge(snapshot, nowMs)}${stale ? " · stale" : ""}`
      : this.error
        ? "could not read ccstat"
        : "loading…";

    const cards = [];
    if (verdicts.useNow.length > 0) {
      cards.push(
        this.renderVerdictCard(
          t,
          "use",
          "USE NOW",
          t.ansi2,
          verdicts.useNow,
          this.button(
            t,
            "tm-copy-prompt",
            this.promptTextLoading ? "Preparing prompt…" : this.copied ? "Copied" : "Copy kickoff prompt",
            {
              primary: true,
              hint: "C",
              onClick: (_e, cx) => this.copyPrompt(cx),
            },
          ),
        ),
      );
    }
    if (verdicts.easeOff.length > 0) {
      cards.push(this.renderVerdictCard(t, "ease", "EASE OFF", t.working, verdicts.easeOff));
    }
    if (verdicts.modelCap.length > 0) {
      cards.push(this.renderVerdictCard(t, "cap", "MODEL CAP", t.blocked, verdicts.modelCap));
    }
    // The prompt editor reuses the dialog's button style.
    const actionButton = (id, label, primary, onClick) => this.button(t, id, label, { primary, onClick });

    return v_flex()
      .id("tokenmaxx-overlay")
      .track_focus(this.handle)
      .on_key_down((e, cx) => this.onOverlayKey(e, cx))
      .size_full()
      .min_h(0)
      .bg(t.popover)
      .text_size(13)
      .child(
        h_flex()
          .px(18)
          .pt(14)
          .pb(12)
          .gap(8)
          .items_center()
          .child(
            h_flex()
              .flex_1()
              .min_w(0)
              .gap(10)
              .items_center()
              .child(div().flex_none().text_size(15).font_semibold().text_color(t.foreground).child("Token budget"))
              .child(
                div()
                  .truncate()
                  .text_size(12)
                  .text_color(stale ? t.working : t.dim)
                  .child(`${targetLabel(this.target())} · ${ageText}`),
              ),
          )
          .child(
            this.button(t, "tm-refresh", this.loading ? "Refreshing…" : "Refresh", {
              hint: "R",
              tooltip: "Ask ccstat for a live read",
              onClick: (_e, cx) => this.refresh(cx, { live: true, checkAlerts: true }),
            }),
          )
          .child(this.renderMoreMenu(t))
          .when(Boolean(p.overlay), (el) =>
            el.child(
              h_flex()
                .id("tm-close")
                .flex_none()
                .w(26)
                .h(26)
                .items_center()
                .justify_center()
                .rounded(6)
                .text_size(13)
                .text_color(t.dim)
                .cursor_pointer()
                .hover((s) => s.bg(t.hover).text_color(t.foreground))
                .tooltip("Close (Esc)")
                .on_click(() => closeOverlay(p.overlay))
                .child("✕"),
            ),
          ),
      )
      .when(Boolean(this.error), (el) =>
        el.child(
          div()
            .mx(18)
            .mb(10)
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
      .when(this.editingPrompt, (el) => el.child(this.renderPromptEditor(t, actionButton)))
      .when(!this.editingPrompt && cards.length > 0, (el) =>
        el.child(h_flex().px(18).pb(14).gap(10).items_stretch().children(cards)),
      )
      .when(!this.editingPrompt && cards.length === 0 && Boolean(verdictNote), (el) =>
        el.child(div().px(18).pb(12).text_size(12.5).text_color(t.muted).child(verdictNote)),
      )
      .when(!this.editingPrompt, (el) => el.child(
        v_flex()
          .id("tm-list")
          .flex_1()
          .min_h(0)
          .px(18)
          .pt(12)
          .pb(14)
          .gap(12)
          .border_t(1)
          .border_color(t.border)
          .overflow_y_scrollbar()
          .children(logins.map((login) => this.renderLogin(t, login, nowMs)))
          .when(Boolean(snapshot) && logins.length === 0 && !this.loading, (el) =>
            el.child(
              div()
                .text_color(t.muted)
                .child("No quota windows found. Run `ccstat quota` in a terminal to check providers."),
            ),
          )
          .when(Boolean(noDataLine), (el) =>
            el.child(div().text_size(11.5).text_color(t.dim).child(noDataLine)),
          )
          .when(errors.length > 0, (el) =>
            el.children(
              errors.map((err) =>
                div().text_size(11.5).text_color(t.blocked).child(`${err.provider}: ${err.message}`),
              ),
            ),
          ),
      ))
      .child(
        h_flex()
          .px(18)
          .py(7)
          .gap(10)
          .items_center()
          .border_t(1)
          .border_color(t.border)
          .text_size(11)
          .text_color(t.dim)
          .child(
            div()
              .flex_1()
              .child(this.editingPrompt ? "Esc close the editor" : "R refresh · C copy kickoff prompt · Esc close"),
          )
          .when(this.copied, (el) => el.child(div().text_color(t.ansi2).child("Kickoff prompt copied"))),
      );
  }

  renderPromptDialog(t) {
    const button = (id, label, primary, onClick) =>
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
      .id("tokenmaxx-prompt-dialog")
      .size_full()
      .min_h(0)
      .p(16)
      .gap(12)
      .bg(t.popover)
      .text_size(13)
      .child(div().text_size(16).font_semibold().text_color(t.foreground).child("Tokenmaxx Kickoff Prompt"))
      .child(this.renderPromptEditor(t, button));
  }

  render() {
    const t = theme();
    if (this.isSidebarMode()) {
      return this.renderSidebarCard(t);
    }
    if (this.isPromptDialog()) {
      return this.renderPromptDialog(t);
    }
    return this.renderOverlayView(t);
  }
}
