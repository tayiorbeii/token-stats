// Checks where main.js reads quota from, with and without the `machine` prop.
// main.js imports Herdr's runtime modules, so the test copies the mod into a temp
// directory next to minimal stand-ins for `herdr`, `gpui-kit` and `gpui-base`.

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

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
  "gpui-kit": `${element}\nexport class View {}\nexport const div = el;`,
  "gpui-base": `${element}\nexport const v_flex = el, h_flex = el;`,
  herdr: `
export const host = { props: {}, execs: [], reads: [], overlay: null };
export const exec = async (command, args, options) => {
  host.execs.push({ command, args, options });
  return { code: 0, stdout: ${JSON.stringify(SNAPSHOT)} };
};
export const readTextFile = async (file) => { host.reads.push(file); return null; };
export const home = () => "/home/user";
export const props = () => host.props;
export const window = () => ({ platform: "linux", visible: true });
export const theme = () => ({});
export const checking = () => false;
export const openOverlay = (spec) => { host.overlay = spec; };
export const notify = () => {}, playSound = () => {}, setBadge = () => {}, closeOverlay = () => {}, run = () => {};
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
async function refresh(Mod) {
  const mod = new Mod();
  mod.fetchSeq = 0;
  let done;
  const cx = { notify() {}, spawn(fn) { done = fn(cx); } };
  mod.refresh(cx, { live: false, checkAlerts: false });
  await done;
  return mod;
}

test("without machine, the cache file is read and ccstat runs locally", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    await refresh(Mod);
    assert.ok(host.reads.length > 0);
    assert.equal(host.execs[0].options?.on ?? null, null);
  } finally {
    cleanup();
  }
});

test("with machine, ccstat runs there, the local cache is skipped and details keep the machine", async () => {
  const { Mod, host, cleanup } = await loadMod();
  try {
    host.props = { view: "sidebar", machine: "linux-box" };
    const mod = await refresh(Mod);
    assert.equal(host.reads.length, 0);
    assert.deepEqual(host.execs[0].args, ["quota", "--json"]);
    assert.equal(host.execs[0].options.on, "linux-box");
    assert.ok(mod.snapshot);

    mod.openDetails();
    assert.equal(host.overlay.props.machine, "linux-box");
  } finally {
    cleanup();
  }
});
