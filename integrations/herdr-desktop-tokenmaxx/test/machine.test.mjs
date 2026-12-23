// Checks where main.js reads quota from, with and without the `machine` prop.
// main.js imports Herdr's runtime modules, so the test copies the mod into a temp
// directory next to minimal stand-ins for `herdr`, `gpui-kit` and `gpui-base`.

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

import {
  dialogTargetSource,
  labelToastForTarget,
  resolveQuotaTarget,
  SHARED_TARGET_MAX_AGE_MS,
  targetLabel,
} from "../quota-logic.js";

const MOD_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const SNAPSHOT = JSON.stringify({
  schema_version: 1,
  generated_at: new Date().toISOString(),
  stale_after_secs: 60,
  from_cache: false,
  buckets: [],
  alerts: [],
  provider_errors: [],
});

const element = "const el = () => new Proxy(function () {}, { get: () => el, apply: () => el() });";
const stubs = {
  "gpui-kit": `${element}\nexport class View {}\nexport const div = el, svg = el;`,
  "gpui-base": `${element}\nexport const v_flex = el, h_flex = el, Popup = el, TextareaState = el, Textarea = el;\nexport const ScrollHandle = { new: () => ({}) };`,
  herdr: `
export const host = { props: {}, shared: {}, execs: [], reads: [], overlay: null, toasts: [] };
export const exec = async (command, args, options) => {
  host.execs.push({ command, args, options });
  return { code: 0, stdout: ${JSON.stringify(SNAPSHOT)} };
};
export const readTextFile = async (file) => { host.reads.push(file); return null; };
export const home = () => "/home/user";
export const props = () => host.props;
export const shared = (key) => host.shared[key];
export const setShared = (key, value) => { host.shared[key] = value; return null; };
export const window = () => ({ platform: "linux", visible: true });
export const theme = () => ({});
export const checking = () => false;
export const openOverlay = (spec) => { host.overlay = spec; };
export const notify = (toast) => { host.toasts.push(toast); };
export const playSound = () => {}, setBadge = () => {}, closeOverlay = () => {}, run = () => {};
export const nextCommand = () => new Promise(() => {});
`,
};

async function loadMod() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "tokenmaxx-machine-"));
  for (const file of ["main.js", "quota-logic.js"]) {
    fs.copyFileSync(path.join(MOD_ROOT, file), path.join(dir, file));
  }
  fs.writeFileSync(path.join(dir, "package.json"), '{"type":"module"}');
  for (const [name, source] of Object.entries(stubs)) {
    const pkg = path.join(dir, "node_modules", name);
    fs.mkdirSync(pkg, { recursive: true });
    fs.writeFileSync(path.join(pkg, "package.json"), '{"type":"module","main":"index.js"}');
    fs.writeFileSync(path.join(pkg, "index.js"), source);
  }
  const { default: Mod } = await import(pathToFileURL(path.join(dir, "main.js")).href);
  const { host } = await import(pathToFileURL(path.join(dir, "node_modules/herdr/index.js")).href);
  return { Mod, host, cleanup: () => fs.rmSync(dir, { recursive: true, force: true }) };
}

// Run one non-live refresh to completion, as the sidebar's timer does.
async function refreshOnce(mod) {
  let done;
  const cx = { notify() {}, spawn(fn) { done = fn(cx); } };
  mod.refresh(cx, { live: false, checkAlerts: false });
  await done;
  return mod;
}

async function refresh(Mod) {
  const mod = new Mod();
  mod.fetchSeq = 0;
  return refreshOnce(mod);
}

// Mount a view with the given layout props, as Herdr does (timers and spawns are inert).
function mount(Mod, host, layoutProps) {
  host.props = layoutProps;
  const mod = new Mod();
  mod.init(layoutProps, { notify() {}, spawn() {}, timer: { every() {} }, focus_handle: () => ({ focus() {} }) });
  return mod;
}

test("without machine, the cache file is read and ccstat runs locally", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    await refresh(Mod);
    assert.ok(host.reads.length > 0);
    assert.equal(host.execs[0].command, "ccstat");
    assert.equal(host.execs[0].options?.on ?? null, null);
  } finally {
    cleanup();
  }
});

test("with machine, ccstat runs there, the local cache is skipped and details keep the machine", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    host.props = { view: "sidebar", machine: "linux-box", ccstatBin: "/opt/bin/ccstat" };
    const mod = await refresh(Mod);
    assert.equal(host.reads.length, 0);
    assert.deepEqual(host.execs[0].args, ["quota", "--json"]);
    assert.equal(host.execs[0].command, "/opt/bin/ccstat");
    assert.equal(host.execs[0].options.on, "linux-box");
    assert.ok(mod.snapshot);

    mod.openDetails();
    assert.equal(host.overlay.props.machine, "linux-box");
    assert.equal(host.overlay.props.ccstatBin, "/opt/bin/ccstat");
  } finally {
    cleanup();
  }
});

test("a palette dialog takes the sidebar's machine and ccstatBin", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    mount(Mod, host, { view: "sidebar", machine: "linux-box", ccstatBin: "/opt/bin/ccstat" });
    const sharedTarget = host.shared["tokenmaxx:target"];
    assert.equal(sharedTarget.machine, "linux-box");
    assert.equal(sharedTarget.ccstatBin, "/opt/bin/ccstat");
    assert.equal(typeof sharedTarget.seenAt, "number");

    const dialog = mount(Mod, host, {});
    await refreshOnce(dialog);
    assert.equal(host.execs[0].options.on, "linux-box");
    assert.equal(host.execs[0].command, "/opt/bin/ccstat");
  } finally {
    cleanup();
  }
});

test("a palette dialog keeps the target it opened with when another sidebar later writes one", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    mount(Mod, host, { view: "sidebar", machine: "linux-box" });
    const dialog = mount(Mod, host, {});
    await refreshOnce(dialog);

    // A second sidebar (another window/layout) mounts and overwrites the shared target.
    mount(Mod, host, { view: "sidebar", machine: "other-box", ccstatBin: "/elsewhere/ccstat" });
    host.props = {};
    await refreshOnce(dialog);

    assert.deepEqual(host.execs.map(({ args }) => args), [
      ["quota", "--json"],
      ["quota", "prompt"],
      ["quota", "--json"],
      ["quota", "prompt"],
    ]);
    for (const run of host.execs) {
      assert.equal(run.options.on, "linux-box");
      assert.equal(run.command, "ccstat");
    }
  } finally {
    cleanup();
  }
});

test("a dialog opened from a local card stays local even if another sidebar set a machine", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    mount(Mod, host, { view: "sidebar", machine: "linux-box" });
    // The local card's own props carry no machine at all; openDetails supplies the overlay props.
    const card = mount(Mod, host, { view: "sidebar" });
    card.openDetails();
    assert.equal(host.shared["tokenmaxx:target"].machine, null);
    host.shared["tokenmaxx:target"] = { machine: "linux-box", ccstatBin: null, seenAt: Date.now() };

    const dialog = mount(Mod, host, host.overlay.props);
    await refreshOnce(dialog);
    assert.equal(host.execs.length, 2);
    assert.equal(host.execs[0].options?.on ?? null, null);
    assert.ok(host.reads.length > 0, "a local dialog still reads the local cache");
  } finally {
    cleanup();
  }
});

for (const bad of [42, true, { name: "linux-box" }, "", "   ", ["linux-box"]]) {
  test(`machine ${JSON.stringify(bad)} is a config error and never execs`, async () => {
    const { Mod, host, cleanup } = await loadMod();
    try {
      const card = mount(Mod, host, { view: "sidebar", machine: bad });
      await refreshOnce(card);
      assert.equal(host.execs.length, 0);
      assert.equal(host.reads.length, 0);
      assert.equal(card.snapshot, null);
      assert.match(card.error, /Invalid "machine" prop/);

      // The card's dialog and a palette dialog surface the same error.
      card.openDetails();
      const fromCard = mount(Mod, host, host.overlay.props);
      await refreshOnce(fromCard);
      const fromPalette = mount(Mod, host, {});
      await refreshOnce(fromPalette);
      host.props = { view: "sidebar", machine: bad };
      card.openPromptDialog();
      const fromPrompt = mount(Mod, host, host.overlay.props);
      const prompt = await fromPrompt.runCcstat(["--json", "quota", "prompt", "show"]);
      assert.equal(host.execs.length, 0);
      assert.match(fromCard.error, /Invalid "machine" prop/);
      assert.match(fromPalette.error, /Invalid "machine" prop/);
      assert.match(prompt.error, /Invalid "machine" prop/);
    } finally {
      cleanup();
    }
  });
}

test("resolveQuotaTarget accepts names and null, defaults ccstatBin", () => {
  assert.deepEqual(resolveQuotaTarget({ machine: "linux-box" }), {
    machine: "linux-box",
    ccstatBin: "ccstat",
    error: null,
  });
  assert.deepEqual(resolveQuotaTarget(undefined), { machine: null, ccstatBin: "ccstat", error: null });
  assert.deepEqual(resolveQuotaTarget({ machine: null, ccstatBin: "/x/ccstat" }), {
    machine: null,
    ccstatBin: "/x/ccstat",
    error: null,
  });
  assert.equal(resolveQuotaTarget({ machine: 7 }).machine, null);
  assert.match(resolveQuotaTarget({ machine: 7 }).error, /Invalid "machine" prop \(7\)/);
});

test("a palette dialog ignores a target left by a sidebar that stopped re-stamping it", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    // e.g. the sidebar's layout was closed, or the value survived an app restart.
    host.shared["tokenmaxx:target"] = {
      machine: "linux-box",
      ccstatBin: "/opt/bin/ccstat",
      seenAt: Date.now() - SHARED_TARGET_MAX_AGE_MS - 1,
    };
    const dialog = mount(Mod, host, {});
    await refreshOnce(dialog);
    assert.equal(host.execs.length, 2);
    assert.equal(host.execs[0].options.on, null);
    assert.equal(host.execs[0].command, "ccstat");
  } finally {
    cleanup();
  }
});

test("an overlay with its own ccstatBin and no machine runs that binary locally", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    mount(Mod, host, { view: "sidebar", machine: "linux-box", ccstatBin: "/remote/ccstat" });
    const overlay = mount(Mod, host, { view: "overlay", ccstatBin: "/local/ccstat" });
    await refreshOnce(overlay);
    assert.equal(host.execs.length, 2);
    assert.equal(host.execs[0].options.on, null);
    assert.equal(host.execs[0].command, "/local/ccstat");
  } finally {
    cleanup();
  }
});

test("the prompt editor keeps the machine and binary of the sidebar that opened it", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    const sidebar = mount(Mod, host, { view: "sidebar", machine: "linux-box", ccstatBin: "/remote/ccstat" });
    sidebar.openPromptDialog();
    assert.equal(host.overlay.props.view, "prompt");
    assert.equal(host.overlay.props.machine, "linux-box");
    const dialog = mount(Mod, host, host.overlay.props);
    await dialog.runCcstat(["--json", "quota", "prompt", "show"]);
    assert.equal(host.execs[0].command, "/remote/ccstat");
    assert.equal(host.execs[0].options.on, "linux-box");
  } finally {
    cleanup();
  }
});

test("dialogTargetSource prefers own props, then a fresh shared target, else local", () => {
  const now = 1_000_000;
  const fresh = { machine: "m", ccstatBin: null, seenAt: now - 1_000 };
  assert.deepEqual(dialogTargetSource({ ccstatBin: "/b" }, fresh, now), { ccstatBin: "/b" });
  assert.deepEqual(dialogTargetSource({ machine: null }, fresh, now), { machine: null });
  assert.equal(dialogTargetSource({}, fresh, now), fresh);
  assert.deepEqual(dialogTargetSource({}, { machine: "m", seenAt: now - SHARED_TARGET_MAX_AGE_MS - 1 }, now), {});
  assert.deepEqual(dialogTargetSource({}, { machine: "m" }, now), {});
  assert.deepEqual(dialogTargetSource({}, { machine: "m", seenAt: now + 60_000 }, now), {});
  assert.deepEqual(dialogTargetSource(undefined, undefined, now), {});
});

test("a remote toast owner names its machine and re-stamps the shared target before toasting", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    const remote = mount(Mod, host, { view: "sidebar", machine: "linux-box", toastOwner: true });
    // Another card stamped later, so a toast click would otherwise open that card's machine.
    host.shared["tokenmaxx:target"] = { machine: "other-box", ccstatBin: null, seenAt: Date.now() };
    host.props = { view: "sidebar", machine: "linux-box", toastOwner: true };
    const snapshot = {
      schema_version: 1,
      buckets: [],
      alerts: [{ alert_id: "a1", bucket_id: "claude:default:5h", provider: "claude", account: "default", window_label: "5h", state: "exhausted", remaining_pct: 0 }],
    };
    remote.applyAlerts(snapshot, { force: true });
    assert.equal(host.toasts.length, 1);
    assert.match(host.toasts[0].title, /^\[linux-box\] /);
    assert.equal(host.shared["tokenmaxx:target"].machine, "linux-box");
  } finally {
    cleanup();
  }
});

test("targetLabel and labelToastForTarget name only remote targets", () => {
  assert.equal(targetLabel({ machine: null }), "local");
  assert.equal(targetLabel(undefined), "local");
  assert.equal(targetLabel({ machine: "linux-box" }), "on linux-box");
  const toast = { title: "Quota exhausted", body: "b" };
  assert.equal(labelToastForTarget(toast, { machine: null }), toast);
  assert.deepEqual(labelToastForTarget(toast, { machine: "vps" }), { title: "[vps] Quota exhausted", body: "b" });
  assert.equal(labelToastForTarget(null, { machine: "vps" }), null);
});

test("alert cooldown is per machine: one machine's alert does not mute another's", async () => {
  const store = new Map();
  const saved = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: { getItem: (k) => (store.has(k) ? store.get(k) : null), setItem: (k, v) => store.set(k, String(v)) },
  });
  const { Mod, host, cleanup } = await loadMod();
  try {
    const snapshot = {
      schema_version: 1,
      buckets: [],
      alerts: [{ alert_id: "a1", bucket_id: "claude:default:5h", provider: "claude", account: "default", window_label: "5h", state: "exhausted", remaining_pct: 0 }],
    };
    const a = mount(Mod, host, { view: "sidebar", machine: "box-a" });
    a.applyAlerts(snapshot);
    assert.equal(host.toasts.length, 1);
    a.applyAlerts(snapshot);
    assert.equal(host.toasts.length, 1, "same machine, same alert: cooled down");

    const b = mount(Mod, host, { view: "sidebar", machine: "box-b" });
    b.applyAlerts(snapshot);
    assert.equal(host.toasts.length, 2, "another machine's first alert still toasts");
    assert.match(host.toasts[1].title, /^\[box-b\] /);
  } finally {
    cleanup();
    if (saved) Object.defineProperty(globalThis, "localStorage", saved);
    else delete globalThis.localStorage;
  }
});
