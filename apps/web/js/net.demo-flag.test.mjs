// Routing regression tests for demo mode. Run: node --test js/net.demo-flag.test.mjs (from apps/web).
import test from "node:test";
import assert from "node:assert/strict";

globalThis.addEventListener = () => {};          // net.js registers a storage listener at load
const { demoRequested, setDemo } = await import("./net.js");

function tab(search, hash, flag) {
  const store = new Map(flag ? [["wsDemo", "1"]] : []);
  globalThis.sessionStorage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) };
  globalThis.location = { search, hash };
  return store;
}

test("a deliberate ?demo always starts demo mode", () => {
  for (const search of ["?demo", "?demo=reauth", "?x=1&demo", "?demo&stress=10"]) {
    tab(search, "", false);
    assert.equal(demoRequested(), true, search);
  }
});

test("ordinary demo reloads and navigation keep the demo (flag set, no ?demo)", () => {
  for (const hash of ["", "#/", "#/all", "#/acc/acc_demo_work", "#/settings", "#/add-account", "#/signups", "#/loginx"]) {
    const s = tab("", hash, true);
    assert.equal(demoRequested(), true, hash);
    assert.equal(s.get("wsDemo"), "1", `flag kept for ${hash}`);
  }
});

test("an explicit real signup/login URL leaves a stale demo and clears the flag", () => {
  for (const hash of ["#/signup", "#/signup?invite=abc", "#/login", "#/login/code", "#/login?error=link_expired"]) {
    const s = tab("", hash, true);
    assert.equal(demoRequested(), false, hash);
    assert.equal(s.has("wsDemo"), false, `flag cleared for ${hash}`);
  }
});

test("explicit demo control: ?demo#/signup stays in demo", () => {
  const s = tab("?demo", "#/signup", true);
  assert.equal(demoRequested(), true);
  assert.equal(s.get("wsDemo"), "1");
});

test("no flag and no ?demo is never demo (normal auth unaffected)", () => {
  for (const hash of ["", "#/signup", "#/login", "#/all"]) {
    tab("", hash, false);
    assert.equal(demoRequested(), false, hash);
  }
});

test("Back/Forward sequence: /?demo -> real signup -> Back -> Forward", () => {
  const s = tab("?demo", "", false);
  assert.equal(demoRequested(), true);
  setDemo(true);                                   // the app records the demo session in this tab
  Object.assign(globalThis.sessionStorage, {});    // same tab storage
  globalThis.location = { search: "", hash: "#/signup" };   // real signup URL typed or followed
  assert.equal(demoRequested(), false, "real signup wins over the stale flag");
  globalThis.location = { search: "?demo", hash: "" };      // Back to the demo document
  assert.equal(demoRequested(), true, "Back returns to the deliberate demo");
  setDemo(true);
  globalThis.location = { search: "", hash: "#/signup" };   // Forward to the real signup document
  assert.equal(demoRequested(), false, "Forward must not re-enter the demo");
  assert.equal(s.has("wsDemo"), false);
});

test("session isolation: clearing in one tab does not touch another tab", () => {
  const a = tab("", "#/all", true);
  const aStorage = globalThis.sessionStorage;
  const b = tab("", "#/signup", true);              // tab B opens the real signup
  assert.equal(demoRequested(), false);
  assert.equal(b.has("wsDemo"), false);
  assert.equal(a.get("wsDemo"), "1", "tab A keeps its own demo flag");
  globalThis.sessionStorage = aStorage; globalThis.location = { search: "", hash: "#/all" };
  assert.equal(demoRequested(), true);
});

test("unavailable storage fails closed (not demo)", () => {
  globalThis.sessionStorage = { getItem() { throw new Error("denied"); }, removeItem() { throw new Error("denied"); } };
  globalThis.location = { search: "", hash: "#/signup" };
  assert.equal(demoRequested(), false);
});
