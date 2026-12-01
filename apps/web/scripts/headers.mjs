#!/usr/bin/env node
// Trunk post_build hook: write dist/_headers with a strict CSP for the app
// shell. Inline <script> blocks in index.html (theme bootstrap + Trunk's wasm
// loader) are allowed by their sha256 hash, so no 'unsafe-inline' for scripts.
// Static assets bypass the API worker, so these headers are applied by
// Cloudflare's static asset handling.
import { readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createHash } from "node:crypto";

const dir = resolve(process.env.TRUNK_STAGING_DIR || "dist");
const html = readFileSync(join(dir, "index.html"), "utf8");

const hashes = [];
for (const m of html.matchAll(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g)) {
  if (!m[1].trim()) continue;
  hashes.push(`'sha256-${createHash("sha256").update(m[1], "utf8").digest("base64")}'`);
}

const csp = [
  "default-src 'self'",
  `script-src 'self' 'wasm-unsafe-eval' ${hashes.join(" ")}`.trim(),
  // Email HTML (rendered in a sandboxed srcdoc iframe) relies on inline styles.
  "style-src 'self' 'unsafe-inline'",
  // Remote images in emails load only after the user allows them (enforced in-app).
  "img-src 'self' data: blob: https:",
  "media-src 'self' data: blob:",
  "font-src 'self' data:",
  // 'self' also matches same-origin ws:/wss: (CSP Level 3) for /api/events.
  "connect-src 'self'",
  "frame-src 'self' blob: about:",
  "worker-src 'self'",
  "manifest-src 'self'",
  "object-src 'none'",
  "base-uri 'none'",
  "form-action 'self'",
  "frame-ancestors 'none'",
].join("; ");

const headers = `/*
  Content-Security-Policy: ${csp}
  Strict-Transport-Security: max-age=63072000; includeSubDomains
  X-Content-Type-Options: nosniff
  Referrer-Policy: strict-origin-when-cross-origin
  Permissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=(), interest-cohort=()
  Cross-Origin-Opener-Policy: same-origin

/sw.js
  Cache-Control: no-cache

/wireshock-web-*
  Cache-Control: public, max-age=31536000, immutable

/styles-*
  Cache-Control: public, max-age=31536000, immutable

/flows-polish-*
  Cache-Control: public, max-age=31536000, immutable

/workspace-polish-*
  Cache-Control: public, max-age=31536000, immutable

/snippets/*
  Cache-Control: no-cache
`;
writeFileSync(join(dir, "_headers"), headers);
console.log(`headers: wrote _headers with ${hashes.length} script hash(es)`);
