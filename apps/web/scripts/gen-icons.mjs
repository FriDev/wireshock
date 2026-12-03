#!/usr/bin/env node
// Generates the PWA icon set in public/icons from public/logo-mark.svg (Aero Prism).
//
// Not part of the regular build — run it manually when the logo changes:
//   mkdir -p /tmp/wsicons && (cd /tmp/wsicons && npm init -y && npm i --no-save @resvg/resvg-js)
//   RESVG_DIR=/tmp/wsicons node scripts/gen-icons.mjs        (cwd: apps/web)
//
// @resvg/resvg-js is resolved from $RESVG_DIR (default /tmp/wsicons) so no
// node_modules ever lands inside the repo.
import { createRequire } from "node:module";
import { readFileSync, writeFileSync, mkdirSync, copyFileSync, existsSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const webDir = join(here, "..");
const repoDir = join(webDir, "..", "..");
const legacySrc = join(repoDir, "materials", "brand", "logo-mark.svg");
const pubSvg = join(webDir, "public", "logo-mark.svg");
const srcSvg = existsSync(legacySrc) ? legacySrc : pubSvg;
const outDir = join(webDir, "public", "icons");

const resvgDir = process.env.RESVG_DIR || "/tmp/wsicons";
const require = createRequire(join(resvgDir, "package.json"));
const { Resvg } = require("@resvg/resvg-js");

mkdirSync(outDir, { recursive: true });
if (srcSvg !== pubSvg) copyFileSync(srcSvg, pubSvg);

const logo = readFileSync(srcSvg, "utf8");

// Aero Prism Refracted W-Prism geometry (64x64 coordinate space).
const DEFS = `<linearGradient id="g" x1="4" y1="2" x2="60" y2="62" gradientUnits="userSpaceOnUse">
  <stop offset="0%" stop-color="#0F2557"/>
  <stop offset="52%" stop-color="#1D6BF3"/>
  <stop offset="100%" stop-color="#06B6D4"/>
</linearGradient>
<linearGradient id="l" x1="13" y1="18" x2="34" y2="46" gradientUnits="userSpaceOnUse">
  <stop offset="0%" stop-color="#FFFFFF"/>
  <stop offset="100%" stop-color="#BAE6FD" stop-opacity="0.84"/>
</linearGradient>
<linearGradient id="r" x1="30" y1="18" x2="51" y2="46" gradientUnits="userSpaceOnUse">
  <stop offset="0%" stop-color="#E0F2FE" stop-opacity="0.96"/>
  <stop offset="100%" stop-color="#38BDF8" stop-opacity="0.90"/>
</linearGradient>`;

const WING_L = "M13 20L24.5 46L32 30.5L23 20H13Z";
const WING_R = "M51 20L39.5 46L32 30.5L41 20H51Z";
const CORE_OUTER = "M32 16L37 29L32 42L27 29L32 16Z";
const CORE_INNER = "M32 19L35.2 29L32 39L28.8 29L32 19Z";

const CONTENT = `<path d="${WING_L}" fill="url(#l)"/>
<path d="${WING_R}" fill="url(#r)"/>
<path d="${CORE_OUTER}" fill="#FFFFFF" fill-opacity="0.96"/>
<path d="${CORE_INNER}" fill="#7DD3FC"/>`;

// Full-bleed square (no rounded corners), content scaled about the centre.
const fullBleed = (scale) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
<defs>${DEFS}</defs>
<rect width="64" height="64" fill="url(#g)"/>
<g transform="translate(32 32) scale(${scale}) translate(-32 -32)">${CONTENT}</g>
</svg>`;

// Monochrome notification badge: white silhouette on transparent.
const badge = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="10 12 44 38">
<path d="${WING_L}" fill="#FFFFFF"/>
<path d="${WING_R}" fill="#FFFFFF" opacity="0.65"/>
<path d="${CORE_OUTER}" fill="#FFFFFF"/>
</svg>`;

function render(svg, size, file, background) {
  const r = new Resvg(svg, {
    fitTo: { mode: "width", value: size },
    background,
    shapeRendering: 2,
  });
  const png = r.render().asPng();
  writeFileSync(join(outDir, file), png);
  console.log(`icons/${file} ${size}x${size} ${png.length} B`);
}

render(logo, 192, "aero-prism-icon-192.png");
render(logo, 512, "aero-prism-icon-512.png");
render(logo, 32, "favicon-32.png");
// Maskable: safe zone is a circle of radius 40% -> keep content well inside.
render(fullBleed(0.78), 512, "aero-prism-maskable-512.png", "#1D6BF3");
// iOS applies its own rounding; must be opaque.
render(fullBleed(0.90), 180, "aero-prism-apple-touch-icon.png", "#1D6BF3");
// Let the notification renderer apply its own corner mask.
render(fullBleed(1), 192, "notification-192.png");
render(badge, 96, "badge-96.png");
