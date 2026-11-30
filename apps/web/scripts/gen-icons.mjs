#!/usr/bin/env node
// Generates the PWA icon set in public/icons from materials/brand/logo-mark.svg.
//
// Not part of the regular build — run it manually when the logo changes:
//   mkdir -p /tmp/wsicons && (cd /tmp/wsicons && npm init -y && npm i --no-save @resvg/resvg-js)
//   RESVG_DIR=/tmp/wsicons node scripts/gen-icons.mjs        (cwd: apps/web)
//
// @resvg/resvg-js is resolved from $RESVG_DIR (default /tmp/wsicons) so no
// node_modules ever lands inside the repo.
import { createRequire } from "node:module";
import { readFileSync, writeFileSync, mkdirSync, copyFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const webDir = join(here, "..");
const repoDir = join(webDir, "..", "..");
const srcSvg = join(repoDir, "materials", "brand", "logo-mark.svg");
const outDir = join(webDir, "public", "icons");

const resvgDir = process.env.RESVG_DIR || "/tmp/wsicons";
const require = createRequire(join(resvgDir, "package.json"));
const { Resvg } = require("@resvg/resvg-js");

mkdirSync(outDir, { recursive: true });
copyFileSync(srcSvg, join(webDir, "public", "logo-mark.svg"));

const logo = readFileSync(srcSvg, "utf8");

// Shared pieces of the mark (64x64 coordinate space, same as logo-mark.svg).
const GRADIENT = `<linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
  <stop offset="0" stop-color="#6D5CFF"/><stop offset="1" stop-color="#3B82F6"/>
</linearGradient>`;
const ENVELOPE = `<path d="M14 21.5c0-2 1.6-3.5 3.5-3.5h29c1.9 0 3.5 1.6 3.5 3.5v21c0 1.9-1.6 3.5-3.5 3.5h-29A3.5 3.5 0 0 1 14 42.5z" fill="none" stroke="#fff" stroke-width="3.2" stroke-linejoin="round"/>`;
const FLAP = (opacity) =>
  `<path d="M15.5 20.5 32 33l16.5-12.5" fill="none" stroke="#fff" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round" opacity="${opacity}"/>`;
const BOLT_D = "M35.5 12 25 34h8l-3.5 18L42 28h-8.5z";
const BOLT = `<path d="${BOLT_D}" fill="#FFD23F" stroke="#1E1B4B" stroke-width="1.6" stroke-linejoin="round"/>`;
const CONTENT = ENVELOPE + FLAP(".55") + BOLT;

// Full-bleed square (no rounded corners), content scaled about the centre.
const fullBleed = (scale) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
<defs>${GRADIENT}</defs>
<rect width="64" height="64" fill="url(#g)"/>
<g transform="translate(32 32) scale(${scale}) translate(-32 -32)">${CONTENT}</g>
</svg>`;

// Monochrome badge: white silhouette on transparent. The bolt is knocked out
// of the envelope strokes with a small gap so it stays readable when the OS
// tints the whole glyph a single colour.
const badge = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="9 9 46 46">
<defs><mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="64" height="64">
  <rect width="64" height="64" fill="#fff"/>
  <path d="${BOLT_D}" fill="#000" stroke="#000" stroke-width="6" stroke-linejoin="round"/>
</mask></defs>
<g mask="url(#m)">${ENVELOPE}${FLAP("1")}</g>
<path d="${BOLT_D}" fill="#fff" stroke="#fff" stroke-width="1.2" stroke-linejoin="round"/>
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

render(logo, 192, "icon-192.png");
render(logo, 512, "icon-512.png");
render(logo, 32, "favicon-32.png");
// Maskable: safe zone is a circle of radius 40% → keep content well inside.
render(fullBleed(0.8), 512, "maskable-512.png", "#6D5CFF");
// iOS applies its own rounding; must be opaque.
render(fullBleed(0.92), 180, "apple-touch-icon.png", "#6D5CFF");
render(badge, 96, "badge-96.png");
