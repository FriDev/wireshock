#!/usr/bin/env node
// Trunk post_build hook: inject the precache list + version into sw.js.
//
//   [[hooks]]
//   stage = "post_build"
//   command = "node"
//   command_arguments = ["scripts/precache.mjs"]
//
// Runs with cwd apps/web. Trunk sets TRUNK_STAGING_DIR (the dir that becomes
// dist); falls back to ./dist so it can also be run by hand after a build.
// Idempotent: the PRECACHE / VERSION lines are matched by pattern, so running
// it again on an already-processed sw.js just rewrites them.
import { readdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { join, relative, sep, resolve } from "node:path";
import { createHash } from "node:crypto";

const dir = resolve(process.env.TRUNK_STAGING_DIR || "dist");
const SW = "sw.js";
const MANIFEST = "precache-manifest.json";
// Host config files that are never served as assets.
const SKIP_ROOT = new Set([SW, MANIFEST, "_headers", "_redirects", "_routes.json", ".assetsignore"]);

function walk(d, out = []) {
  for (const ent of readdirSync(d, { withFileTypes: true })) {
    const p = join(d, ent.name);
    if (ent.isDirectory()) walk(p, out);
    else if (ent.isFile()) out.push(p);
  }
  return out;
}

const swPath = join(dir, SW);
if (!existsSync(swPath)) {
  console.error(`precache: ${swPath} not found (is public/sw.js copied by index.html?)`);
  process.exit(1);
}

const entries = [];
for (const abs of walk(dir)) {
  const rel = relative(dir, abs).split(sep).join("/");
  if (SKIP_ROOT.has(rel) || rel.endsWith(".map")) continue;
  if (rel.split("/").some((seg) => seg.startsWith("."))) continue;
  entries.push({ url: "/" + rel, abs });
}
entries.sort((a, b) => (a.url < b.url ? -1 : a.url > b.url ? 1 : 0));

const hash = createHash("sha256");
for (const e of entries) {
  hash.update(e.url + "\0");
  hash.update(readFileSync(e.abs));
  hash.update("\0");
}
const version = hash.digest("hex").slice(0, 10);

const files = entries.map((e) => e.url);
if (files.includes("/index.html")) files.unshift("/");

let sw = readFileSync(swPath, "utf8");
const preRe = /(const PRECACHE = self\.__WS_PRECACHE \|\| )\[[^\n]*?\];/;
const verRe = /const VERSION = "[^"\n]*";/;
if (!preRe.test(sw) || !verRe.test(sw)) {
  console.error("precache: PRECACHE/VERSION placeholder lines not found in sw.js");
  process.exit(1);
}
sw = sw
  .replace(preRe, (_, head) => `${head}${JSON.stringify(files)};`)
  .replace(verRe, `const VERSION = ${JSON.stringify(version)};`);
writeFileSync(swPath, sw);
writeFileSync(join(dir, MANIFEST), JSON.stringify({ version, files }, null, 2) + "\n");

const bytes = entries.reduce((n, e) => n + readFileSync(e.abs).length, 0);
console.log(`precache: ${files.length} urls, ${(bytes / 1024).toFixed(1)} KiB, version ${version} -> ${relative(process.cwd(), swPath) || swPath}`);
