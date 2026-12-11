import { accountQuery } from "./net.js";

// Browser platform helpers: WebAuthn, backup crypto, push, service worker,
// email HTML sanitizing for the sandboxed reader iframe, misc DOM helpers.

// ---------------------------------------------------------------------------
// base64 helpers
// ---------------------------------------------------------------------------
function b64urlToBuf(s) {
  s = String(s).replace(/-/g, "+").replace(/_/g, "/");
  while (s.length % 4) s += "=";
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out.buffer;
}
function bufToB64(buf) {
  const bytes = new Uint8Array(buf);
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  return btoa(bin);
}
function bufToB64url(buf) {
  return bufToB64(buf).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}
function b64ToBuf(s) {
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

// ---------------------------------------------------------------------------
// WebAuthn
// ---------------------------------------------------------------------------
export function passkeySupported() {
  return !!(window.PublicKeyCredential && navigator.credentials);
}

function creationFromJSON(o) {
  if (PublicKeyCredential.parseCreationOptionsFromJSON) return PublicKeyCredential.parseCreationOptionsFromJSON(o);
  const pk = { ...o };
  pk.challenge = b64urlToBuf(o.challenge);
  pk.user = { ...o.user, id: b64urlToBuf(o.user.id) };
  if (o.excludeCredentials) pk.excludeCredentials = o.excludeCredentials.map((c) => ({ ...c, id: b64urlToBuf(c.id) }));
  return pk;
}
function requestFromJSON(o) {
  if (PublicKeyCredential.parseRequestOptionsFromJSON) return PublicKeyCredential.parseRequestOptionsFromJSON(o);
  const pk = { ...o };
  pk.challenge = b64urlToBuf(o.challenge);
  if (o.allowCredentials) pk.allowCredentials = o.allowCredentials.map((c) => ({ ...c, id: b64urlToBuf(c.id) }));
  return pk;
}
function credToJSON(cred) {
  try {
    if (typeof cred.toJSON === "function") return cred.toJSON();
  } catch (_) {}
  const r = cred.response;
  const out = {
    id: cred.id,
    rawId: bufToB64url(cred.rawId),
    type: cred.type,
    authenticatorAttachment: cred.authenticatorAttachment || null,
    clientExtensionResults: cred.getClientExtensionResults ? cred.getClientExtensionResults() : {},
    response: { clientDataJSON: bufToB64url(r.clientDataJSON) },
  };
  if (r.attestationObject) {
    out.response.attestationObject = bufToB64url(r.attestationObject);
    if (r.getTransports) out.response.transports = r.getTransports();
    if (r.getPublicKey) {
      const pk = r.getPublicKey();
      if (pk) out.response.publicKey = bufToB64url(pk);
    }
    if (r.getPublicKeyAlgorithm) out.response.publicKeyAlgorithm = r.getPublicKeyAlgorithm();
    if (r.getAuthenticatorData) out.response.authenticatorData = bufToB64url(r.getAuthenticatorData());
  } else {
    out.response.authenticatorData = bufToB64url(r.authenticatorData);
    out.response.signature = bufToB64url(r.signature);
    if (r.userHandle) out.response.userHandle = bufToB64url(r.userHandle);
  }
  return out;
}

export async function passkeyCreate(publicKeyJson) {
  const o = JSON.parse(publicKeyJson);
  const cred = await navigator.credentials.create({ publicKey: creationFromJSON(o) });
  return JSON.stringify(credToJSON(cred));
}

export async function passkeyGet(publicKeyJson) {
  const o = JSON.parse(publicKeyJson);
  const cred = await navigator.credentials.get({ publicKey: requestFromJSON(o), mediation: "optional" });
  return JSON.stringify(credToJSON(cred));
}

// ---------------------------------------------------------------------------
// Encrypted backup (PBKDF2-SHA256 600k + AES-256-GCM)
// ---------------------------------------------------------------------------
const ITER = 600000;
async function deriveKey(pass, salt, iterations) {
  const base = await crypto.subtle.importKey("raw", new TextEncoder().encode(pass), "PBKDF2", false, ["deriveKey"]);
  return crypto.subtle.deriveKey(
    { name: "PBKDF2", hash: "SHA-256", salt, iterations },
    base,
    { name: "AES-GCM", length: 256 },
    false,
    ["encrypt", "decrypt"]
  );
}

export async function encryptBackup(plainJson, pass) {
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const key = await deriveKey(pass, salt, ITER);
  const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, key, new TextEncoder().encode(plainJson));
  return JSON.stringify(
    {
      format: "wireshock-backup",
      version: 1,
      kdf: "PBKDF2-SHA256",
      iterations: ITER,
      salt: bufToB64(salt),
      iv: bufToB64(iv),
      ciphertext: bufToB64(ct),
    },
    null,
    2
  );
}

export async function decryptBackup(fileText, pass) {
  let b;
  try {
    b = JSON.parse(fileText);
  } catch (_) {
    throw new Error("This file isn't a WireShock backup.");
  }
  if (b.format !== "wireshock-backup") throw new Error("This file isn't a WireShock backup.");
  if (b.kdf !== "PBKDF2-SHA256") throw new Error("Unsupported backup format.");
  const key = await deriveKey(pass, b64ToBuf(b.salt), b.iterations || ITER);
  try {
    const pt = await crypto.subtle.decrypt({ name: "AES-GCM", iv: b64ToBuf(b.iv) }, key, b64ToBuf(b.ciphertext));
    return new TextDecoder().decode(pt);
  } catch (_) {
    throw new Error("Wrong passphrase, or the file is damaged.");
  }
}

// ---------------------------------------------------------------------------
// Files / clipboard
// ---------------------------------------------------------------------------
export function fileToBase64(file) {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => {
      const s = String(r.result);
      resolve(s.slice(s.indexOf(",") + 1));
    };
    r.onerror = () => reject(r.error);
    r.readAsDataURL(file);
  });
}

export function fileText(file) {
  return file.text();
}

export async function copyText(s) {
  try {
    await navigator.clipboard.writeText(s);
    return true;
  } catch (_) {
    const t = document.createElement("textarea");
    t.value = s;
    t.style.position = "fixed";
    t.style.opacity = "0";
    document.body.appendChild(t);
    t.select();
    const ok = document.execCommand("copy");
    t.remove();
    return ok;
  }
}

export function execFormat(cmd, value) {
  document.execCommand(cmd, false, value || null);
}

// ---------------------------------------------------------------------------
// Push & notifications
// ---------------------------------------------------------------------------
export function notifPermission() {
  return "Notification" in window ? Notification.permission : "unsupported";
}

export function isAndroidWrapper() {
  return /\bWireShockAndroid\/1\b/.test(navigator.userAgent);
}

export function openAndroidConnection() {
  window.WireShockNative?.postMessage("connection");
}

const PUSH_PREFERENCES = "wireshock-push-preferences";

export async function notificationActionPair(owner) {
  const cache = await caches.open(PUSH_PREFERENCES);
  const response = await cache.match("/api/push/preferences/" + encodeURIComponent(owner));
  return response ? await response.text() : "reply,archive";
}

export async function setNotificationActionPair(owner, value) {
  const cache = await caches.open(PUSH_PREFERENCES);
  await cache.put("/api/push/preferences/" + encodeURIComponent(owner), new Response(value));
}

export function pushSupported() {
  return !isAndroidWrapper() && "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
}

export async function requestNotifPermission() {
  if (!("Notification" in window)) return "unsupported";
  return await Notification.requestPermission();
}

export async function pushSubscribe(vapidB64url) {
  const reg = await navigator.serviceWorker.getRegistration();
  const registration = reg?.active ? reg : await Promise.race([
    navigator.serviceWorker.ready,
    new Promise((_, reject) => setTimeout(() => reject(new Error("WireShock’s notification service hasn’t started. Reload and try again.")), 8_000)),
  ]);
  const key = new Uint8Array(b64urlToBuf(vapidB64url));
  let sub = await registration.pushManager.getSubscription();
  if (sub) {
    const currentKey = new Uint8Array(sub.options.applicationServerKey || []);
    if (currentKey.length !== key.length || key.some((byte, i) => byte !== currentKey[i])) {
      await sub.unsubscribe();
      sub = null;
    }
  }
  if (!sub) {
    try {
      sub = await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });
    } catch (error) {
      if (error?.name === "AbortError" && await navigator.brave?.isBrave?.()) {
        throw new Error("In Brave’s Privacy and security settings, enable Use Google services for push messaging, then reopen WireShock and try again.");
      }
      throw error;
    }
  }
  const j = sub.toJSON();
  return JSON.stringify({ endpoint: j.endpoint, keys: { p256dh: j.keys.p256dh, auth: j.keys.auth }, device: deviceLabel() });
}

export async function pushUnsubscribe() {
  if (!pushSupported()) return null;
  const reg = await navigator.serviceWorker.getRegistration();
  const sub = await reg?.pushManager.getSubscription();
  if (!sub) return null;
  const j = sub.toJSON();
  await sub.unsubscribe();
  return JSON.stringify({ endpoint: j.endpoint, keys: { p256dh: j.keys.p256dh, auth: j.keys.auth }, device: deviceLabel() });
}

export async function pushEndpoint() {
  if (!pushSupported() || Notification.permission !== "granted") return null;
  const reg = await navigator.serviceWorker.getRegistration();
  return (await reg?.pushManager.getSubscription())?.endpoint ?? null;
}

export async function localNotify(title, body, url) {
  try {
    const reg = await navigator.serviceWorker.getRegistration();
    if (reg) {
      await reg.showNotification(title, { body, tag: "wireshock-test", icon: "/icons/notification-192.png", badge: "/icons/badge-96.png", data: { url } });
      return true;
    }
    new Notification(title, { body, icon: "/icons/notification-192.png" });
    return true;
  } catch (_) {
    return false;
  }
}

export function deviceLabel() {
  const ua = navigator.userAgent;
  const b = /Edg\//.test(ua) ? "Edge" : /Firefox\//.test(ua) ? "Firefox" : /Chrome\//.test(ua) ? "Chrome" : /Safari\//.test(ua) ? "Safari" : "Browser";
  const os = /iPhone|iPad|iPod/.test(ua) ? "iOS" : /Android/.test(ua) ? "Android" : /Mac OS X/.test(ua) ? "macOS" : /Windows/.test(ua) ? "Windows" : /Linux/.test(ua) ? "Linux" : "";
  return os ? `${b} on ${os}` : b;
}

export function setBadge(n) {
  try {
    if (n > 0 && navigator.setAppBadge) navigator.setAppBadge(n);
    else if (navigator.clearAppBadge) navigator.clearAppBadge();
  } catch (_) {}
}

export function isIos() {
  return /iPhone|iPad|iPod/.test(navigator.userAgent) || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
}

export function isStandalone() {
  return matchMedia("(display-mode: standalone)").matches || navigator.standalone === true;
}

export function prefersDark() {
  return matchMedia("(prefers-color-scheme: dark)").matches;
}

export function onColorSchemeChange(cb) {
  matchMedia("(prefers-color-scheme: dark)").addEventListener("change", (e) => cb(e.matches));
}

// ---------------------------------------------------------------------------
// Service worker
// ---------------------------------------------------------------------------
let waitingWorker = null;
let applyOnControllerChange = false;

export function swRegister(onUpdate, onMessage) {
  if (!("serviceWorker" in navigator)) return;
  navigator.serviceWorker.addEventListener("message", (e) => {
    try {
      onMessage(JSON.stringify(e.data || {}));
    } catch (_) {}
  });
  let reloading = false;
  navigator.serviceWorker.addEventListener("controllerchange", () => {
    if (reloading || !waitingWorker || (isAndroidWrapper() && !applyOnControllerChange)) return;
    reloading = true;
    location.reload();
  });
  const track = (reg) => {
    if (reg.waiting && navigator.serviceWorker.controller) {
      waitingWorker = reg.waiting;
      onUpdate();
    }
    reg.addEventListener("updatefound", () => {
      const w = reg.installing;
      if (!w) return;
      w.addEventListener("statechange", () => {
        if (w.state === "installed" && navigator.serviceWorker.controller) {
          waitingWorker = w;
          onUpdate();
        }
      });
    });
  };
  const go = () =>
    navigator.serviceWorker
      .register("/sw.js", { scope: "/" })
      .then((reg) => {
        track(reg);
        setInterval(() => reg.update().catch(() => {}), 60 * 60 * 1000);
        if (isAndroidWrapper()) {
          window.addEventListener("wireshock-android-resume", () => {
            reg.update().catch(() => {});
            onMessage(JSON.stringify({ type: "ANDROID_RESUME" }));
          });
        }
        document.addEventListener("visibilitychange", () => {
          if (document.visibilityState === "visible") reg.update().catch(() => {});
        });
      })
      .catch(() => {});
  if (document.readyState === "complete") go();
  else addEventListener("load", go);
}

export function swApplyUpdate() {
  if (!waitingWorker || (isAndroidWrapper() && waitingWorker.state === "activated")) {
    location.reload();
    return;
  }
  applyOnControllerChange = true;
  waitingWorker.postMessage({ type: "SKIP_WAITING" });
}

export async function requestBgSync() {
  try {
    const reg = await navigator.serviceWorker?.getRegistration();
    if (reg?.active && reg.sync) await reg.sync.register("outbox");
  } catch (_) {}
}

// ---------------------------------------------------------------------------
// Email HTML → safe srcdoc
// ---------------------------------------------------------------------------
// Parse in an inert template, then rebuild using only formatting elements.
const COMPOSE_TAGS = new Set("a b blockquote br caption code dd del div dl dt em h1 h2 h3 h4 h5 h6 hr i li ol p pre s span strong sub sup table tbody td th thead tr u ul".split(" "));
const COMPOSE_DROP = new Set("script style iframe object embed template noscript svg math".split(" "));

export function sanitizeComposeHtml(html, allowSignatureImages = false) {
  const input = document.createElement("template");
  input.innerHTML = html;
  const output = document.createElement("div");
  const pending = [[input.content, output, allowSignatureImages]];
  while (pending.length) {
    const [source, parent, inSignature] = pending.pop();
    if (source.nodeType === Node.TEXT_NODE) {
      parent.append(document.createTextNode(source.data));
      continue;
    }
    const name = source.localName;
    if (COMPOSE_DROP.has(name)) continue;
    if (name === "img" && inSignature) {
      try {
        const url = new URL(source.getAttribute("src"));
        if (url.protocol === "https:" && !url.username && !url.password && !isWireShockTrackingImage(url)) {
          const img = document.createElement("img");
          img.referrerPolicy = "no-referrer";
          img.alt = source.getAttribute("alt") || "";
          for (const attr of ["width", "height"]) {
            const value = source.getAttribute(attr);
            if (/^[1-9][0-9]{0,3}$/.test(value || "")) img.setAttribute(attr, value);
          }
          img.src = url.href;
          parent.append(img);
        }
      } catch (_) {}
      continue;
    }
    const target = COMPOSE_TAGS.has(name) ? document.createElement(name) : parent;
    if (target !== parent) {
      if (name === "div") {
        for (const className of ["ws-quote", "ws-sig"]) {
          if (source.classList.contains(className)) target.classList.add(className);
        }
      }
      if (name === "a") {
        try {
          const url = new URL(source.getAttribute("href"));
          if (["https:", "http:", "mailto:"].includes(url.protocol)) {
            target.href = url.href;
            target.target = "_blank";
            target.rel = "noopener noreferrer";
          }
        } catch (_) {}
      }
      parent.append(target);
    }
    const allowChildImages = inSignature || (name === "div" && target.classList.contains("ws-sig"));
    for (let child = source.lastChild; child; child = child.previousSibling) {
      pending.push([child, target, allowChildImages]);
    }
  }
  return output.innerHTML;
}

const DROP = "script,iframe,frame,frameset,object,embed,applet,form,input,button,select,textarea,link,meta,base,noscript,template,portal,audio,video,source,track";
const URL_ATTRS = ["href", "src", "action", "formaction", "background", "poster", "xlink:href", "srcset"];

const IMAGE_PROXY = "/api/image-proxy";

function isWireShockTrackingImage(url) {
  return url.pathname.startsWith("/api/open-tracking/pixel/");
}

function rewriteImageSet(value, rewrite) {
  const candidates = [];
  // A URL token can contain commas (including in data: URLs). Trailing
  // commas end a candidate; otherwise the descriptors end at the next comma.
  const tokens = /[^,\s]\S*|,/g;
  let match;
  while ((match = tokens.exec(value))) {
    const token = match[0];
    if (token === ",") continue;
    const url = token.replace(/,+$/, "");
    let descriptor = "";
    if (url === token) {
      const comma = value.indexOf(",", tokens.lastIndex);
      const end = comma === -1 ? value.length : comma;
      descriptor = value.slice(tokens.lastIndex, end).trim();
      tokens.lastIndex = end + 1;
    }
    const src = rewrite(url);
    if (src) candidates.push(descriptor ? `${src} ${descriptor}` : src);
  }
  return candidates.join(", ");
}

function rewriteCssImages(css, rewrite) {
  return css.replace(/url\(\s*(?:"([^"]*)"|'([^']*)'|([^)]*?))\s*\)/gi,
    (match, doubleQuoted, singleQuoted, unquoted) => {
      const value = doubleQuoted ?? singleQuoted ?? unquoted;
      const src = rewrite(value);
      if (src === value) return match;
      return src ? `url("${src}")` : "none";
    });
}

export function closeMessageDetails(restoreFocus) {
  if (!HTMLElement.prototype.hidePopover) return false;
  const panel = document.querySelector(".tmsg-details:popover-open");
  if (!panel) return false;
  const focusInside = panel.contains(document.activeElement);
  panel.hidePopover();
  if (restoreFocus && focusInside) {
    panel.parentElement.querySelector(".tmsg-details-toggle")?.focus();
  }
  return true;
}

export function bindMessageDetails(panel) {
  const header = panel.parentElement.querySelector(".tmsg-head-wrap");
  const sender = header.querySelector(".tmsg-head");
  const trigger = header.querySelector(".tmsg-details-toggle");
  if (!trigger || !panel.showPopover) return;
  panel.popover = "auto";
  trigger.setAttribute("popovertarget", panel.id);
  let pinned = false;
  let hideTimer;
  const isOpen = () => panel.matches(":popover-open");
  const cancelHide = () => clearTimeout(hideTimer);
  const show = () => {
    cancelHide();
    if (!panel.isConnected || isOpen()) return;
    const bounds = header.getBoundingClientRect();
    const viewport = document.documentElement;
    const width = Math.min(560, bounds.width - 24, viewport.clientWidth - 16);
    const left = Math.max(8, Math.min(bounds.left + 12, viewport.clientWidth - width - 8));
    panel.style.width = `${width}px`;
    panel.style.left = `${left}px`;
    panel.style.maxHeight = "22rem";
    panel.showPopover();
    const below = viewport.clientHeight - bounds.bottom - 8;
    const above = bounds.top - 8;
    const placeAbove = panel.offsetHeight > below && above > below;
    panel.style.maxHeight = `min(22rem, ${Math.max(0, placeAbove ? above : below)}px)`;
    panel.style.top = `${placeAbove ? bounds.top - panel.offsetHeight : bounds.bottom}px`;
  };
  const scheduleHide = () => {
    cancelHide();
    if (!pinned) {
      hideTimer = setTimeout(() => {
        if (isOpen() && !panel.matches(":hover, :focus-within") && !header.matches(":hover")) {
          panel.hidePopover();
        }
      }, 140);
    }
  };
  const preview = (event) => {
    if (event.pointerType === "mouse" && matchMedia("(any-hover: hover)").matches) show();
  };
  sender.onpointerenter = preview;
  trigger.addEventListener("pointerenter", preview);
  header.onpointerleave = scheduleHide;
  panel.addEventListener("pointerenter", cancelHide);
  panel.addEventListener("pointerleave", scheduleHide);
  panel.addEventListener("focusout", scheduleHide);
  trigger.addEventListener("click", (event) => {
    event.preventDefault();
    if (pinned && isOpen()) {
      panel.hidePopover();
    } else {
      pinned = true;
      show();
    }
  });
  panel.addEventListener("beforetoggle", (event) => {
    const opening = event.newState === "open";
    trigger.setAttribute("aria-expanded", String(opening));
    if (!opening) {
      pinned = false;
      cancelHide();
    }
  });
}

// Fold recognized mail-client quote containers while preserving inline responses
// and ordinary blockquotes. Outlook puts its reply header before the quoted tail.
function collapseQuotedReplies(doc) {
  const quoteSelector = ".ws-quote,.gmail_quote,.yahoo_quoted,.protonmail_quote,blockquote,[id='divRplyFwdMsg' i]";
  for (const quote of doc.body.querySelectorAll(quoteSelector)) {
    if (quote.closest("[data-ws-quoted-replies]")) continue;

    const previous = quote.previousElementSibling;
    const attribution = quote.localName === "blockquote" && previous
      && (previous.matches(".moz-cite-prefix,.gmail_attr") || /^On [\s\S]+ wrote:$/i.test(previous.textContent.trim()));
    if (quote.localName === "blockquote" && !attribution && !quote.matches('blockquote[type="cite" i], .gmail_quote')) continue;

    const details = doc.createElement("details");
    details.setAttribute("data-ws-quoted-replies", "");
    const summary = doc.createElement("summary");
    const dots = doc.createElement("span");
    dots.className = "ws-quote-dots";
    dots.setAttribute("aria-hidden", "true");
    dots.textContent = "⋯";
    summary.append(dots);
    for (const label of ["Show quoted replies", "Hide quoted replies"]) {
      const span = doc.createElement("span");
      span.className = "ws-quote-label";
      span.textContent = label;
      summary.append(span);
    }
    details.append(summary);

    if (quote.id.toLowerCase() === "divrplyfwdmsg") {
      // Keep the quoted siblings within the sender's wrapper.
      quote.before(details);
      while (details.nextSibling) details.append(details.nextSibling);
    } else {
      const start = attribution ? previous : quote;
      start.before(details);
      if (attribution) details.append(previous);
      details.append(quote);
    }
  }
}

const SRCDOC_CACHE = new Map();
const SRCDOC_CACHE_MAX = 40;

/// Returns { srcdoc, remote, paper } (remote = number of blocked remote resources).
export function buildSrcdoc(html, allowRemote, messageId, dark, cidMapJson) {
  const raw = String(html || "");
  const account = accountQuery();
  const cacheKey = `${account}|${messageId}|${allowRemote ? 1 : 0}|${dark ? 1 : 0}|${raw.length}|${cidMapJson || ""}`;
  const cached = SRCDOC_CACHE.get(cacheKey);
  if (cached) {
    SRCDOC_CACHE.delete(cacheKey);
    SRCDOC_CACHE.set(cacheKey, cached);
    return cached;
  }
  const cidMap = cidMapJson ? JSON.parse(cidMapJson) : {};
  const doc = new DOMParser().parseFromString(raw, "text/html");
  doc.querySelectorAll(DROP).forEach((n) => n.remove());
  let remote = 0;
  const proxyQuery = account ? `${account}&` : "?";
  const attachmentPrefix = `/api/messages/${messageId}/attachments/`;
  const rewriteImage = (value) => {
    const src = value.trim();
    if (/^(data:|blob:)/i.test(src)) return value;
    const cid = /^cid:(.+)$/i.exec(src);
    if (cid) {
      const key = cid[1].replace(/^<|>$/g, "");
      const part = Object.hasOwn(cidMap, key) ? cidMap[key] : null;
      return part ? `${attachmentPrefix}${encodeURIComponent(part)}${account}` : null;
    }
    if (!/^(?:https?:)?[\\/]{2}/i.test(src)) return null;
    let url;
    try {
      url = new URL(/^https?:/i.test(src) ? src : `https:${src}`);
    } catch {
      return null;
    }
    if (isWireShockTrackingImage(url)) return null;
    if (!allowRemote) {
      remote++;
      return null;
    }
    return `${IMAGE_PROXY}${proxyQuery}url=${encodeURIComponent(url.href)}`;
  };
  const all = doc.querySelectorAll("*");
  for (const el of all) {
    for (const attr of Array.from(el.attributes)) {
      const n = attr.name.toLowerCase();
      const v = attr.value;
      if (n.startsWith("on")) {
        el.removeAttribute(attr.name);
        continue;
      }
      if (URL_ATTRS.includes(n)) {
        if (/^\s*(javascript|vbscript|data:text\/html)/i.test(v)) {
          el.removeAttribute(attr.name);
          continue;
        }
        if (n === "src" || n === "background" || n === "srcset" || n === "poster") {
          const src = n === "srcset" ? rewriteImageSet(v, rewriteImage) : rewriteImage(v);
          if (src) el.setAttribute(attr.name, src);
          else el.removeAttribute(attr.name);
        }
      }
      if (n === "style") el.setAttribute("style", rewriteCssImages(v, rewriteImage));
    }
  }
  // Heuristic: emails that paint their own backgrounds keep a light "paper";
  // simple ones adopt the app's colors so they read well in dark mode.
  const designed = /bgcolor\s*=|background(-color)?\s*:|<table/i.test(raw);
  const adapt = dark && !designed;

  if (adapt) {
    // Simple messages use the reader's background, so sender ink cannot assume a white canvas.
    // Clear inline declarations because they outrank even important stylesheet rules.
    doc.querySelectorAll("[style]").forEach(({ style }) => {
      style?.removeProperty("color");
      style?.removeProperty("-webkit-text-fill-color");
    });
  }
  doc.querySelectorAll("style").forEach((s) => {
    const css = s.textContent.replace(/@import[^;]+;/gi, "");
    s.textContent = rewriteCssImages(css, rewriteImage);
    // When rendering on a light background (Light theme or Dark-mode paper card),
    // disable `@media (prefers-color-scheme: dark)` rules inside the email so an
    // OS dark theme cannot trigger light-gray/white text on a white background.
    if (!adapt) {
      s.textContent = s.textContent.replace(/\(\s*prefers-color-scheme\s*:\s*dark\s*\)/gi, "(max-width: 0px)");
    }
  });
  doc.querySelectorAll("a[href]").forEach((a) => {
    a.setAttribute("target", "_blank");
    a.setAttribute("rel", "noopener noreferrer");
  });

  const origin = location.origin;
  const proxy = allowRemote ? ` ${origin}${IMAGE_PROXY}` : "";
  const img = `img-src data: blob: ${origin}${attachmentPrefix}${proxy}`;
  const csp = `default-src 'none'; ${img}; style-src 'unsafe-inline'; font-src data:; media-src 'none'; frame-src 'none'; form-action 'none'; base-uri 'none'`;
  const scheme = adapt ? "dark" : "light only";
  // Allow emergency wrapping without letting auto-layout tables size columns
  // as if every letter were an ordinary line break opportunity.
  const base = `
    :root{color-scheme:${scheme}}
    html,body{margin:0;padding:0;overflow-y:hidden}
    body{padding:4px 2px;font:15px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI Variable","Segoe UI",Inter,Roboto,sans-serif;
      color:${adapt ? "#ECEEF5" : "#0F1222"};background:${adapt ? "transparent" : "#FFFFFF"};overflow-wrap:break-word}
    a{color:${adapt ? "#A79DFF" : "#5B4BF0"}}
    img{max-width:100%;height:auto}
    img:not([src]):not([srcset]){visibility:hidden}
    table{max-width:100%}
    pre{white-space:pre-wrap}
    details[data-ws-quoted-replies]{margin:4px 0;color:inherit}
    details[data-ws-quoted-replies]>summary{display:flex;align-items:center;width:fit-content;min-height:22px;
      border-radius:999px;cursor:pointer;touch-action:manipulation}
    details[data-ws-quoted-replies]>summary::-webkit-details-marker{display:none}
    details[data-ws-quoted-replies]>summary>.ws-quote-dots{display:grid;place-items:center;box-sizing:border-box;
      width:30px;height:22px;border:1px solid color-mix(in srgb,currentColor 24%,transparent);border-radius:999px;
      font:600 16px/1 system-ui,sans-serif;color:${adapt ? "#B5BBCC" : "#4A5065"}}
    details[data-ws-quoted-replies]>summary:hover>.ws-quote-dots{background:color-mix(in srgb,currentColor 8%,transparent)}
    details[data-ws-quoted-replies]>summary>.ws-quote-label{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}
    details[data-ws-quoted-replies]:not([open])>summary>.ws-quote-label:last-child,
    details[data-ws-quoted-replies][open]>summary>.ws-quote-label:nth-child(2){display:none}
    details[data-ws-quoted-replies][open]>summary{margin-bottom:8px}
    @media(max-width:767px),(pointer:coarse){
      details[data-ws-quoted-replies]>summary{min-width:44px;min-height:44px}
    }
    blockquote{margin:0 0 0 .4em;padding-left:.9em;border-left:2px solid ${adapt ? "#3A4050" : "#D9DCE6"};color:${adapt ? "#B5BBCC" : "#4A5065"}}
    ${adapt ? `@layer ws-dark-ink {
      body { color:#ECEEF5 !important; }
      body :where(:not(svg, svg *)) { color:inherit !important; }
      blockquote { color:#B5BBCC !important; }
      a:any-link { color:#A79DFF !important; }
      body, body :where(:not(svg, svg *)) { -webkit-text-fill-color:currentColor !important; }
    }` : ""}
  `;
  collapseQuotedReplies(doc);
  const body = doc.body.innerHTML;
  const headStyles = Array.from(doc.head ? doc.head.querySelectorAll("style") : []).map((s) => s.outerHTML).join("");
  const copyAttrs = (element, names) => Array.from(element.attributes)
    .filter((attr) => names.includes(attr.name))
    .map((attr) => ` ${attr.name}="${attr.value.replace(/&/g, "&amp;").replace(/"/g, "&quot;")}"`)
    .join("");
  // Sender styles can target IDs and classes on the document's root or body.
  const htmlAttrs = copyAttrs(doc.documentElement, ["class", "id"]);
  const bodyAttrs = copyAttrs(doc.body, ["bgcolor", "style", "class", "id", "text", "link"]);
  const srcdoc = `<!doctype html><html${htmlAttrs}><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="color-scheme" content="${scheme}"><meta http-equiv="Content-Security-Policy" content="${csp}"><meta name="referrer" content="no-referrer"><base target="_blank"><style>${base}</style>${headStyles}</head><body${bodyAttrs}>${body}</body></html>`;
  const result = { srcdoc, remote, paper: dark && designed };
  if (SRCDOC_CACHE.size >= SRCDOC_CACHE_MAX) {
    SRCDOC_CACHE.delete(SRCDOC_CACHE.keys().next().value);
  }
  SRCDOC_CACHE.set(cacheKey, result);
  return result;
}

/// Sizes an iframe to its content (requires allow-same-origin; scripts stay disabled).
export function autoHeight(iframe) {
  let rafId = 0;
  const fitNow = () => {
    rafId = 0;
    try {
      const d = iframe.contentDocument;
      if (!d || !d.documentElement) return;
      // Root scrollHeight is at least the viewport height. Measure with a
      // collapsed frame so the previous fit cannot inflate the next one.
      iframe.style.height = "0px";
      const h = Math.max(d.documentElement.scrollHeight, d.body ? d.body.scrollHeight : 0) + 2;
      iframe.style.height = h + "px";
    } catch (_) {}
  };
  const fit = () => {
    if (!rafId) rafId = requestAnimationFrame(fitNow);
  };
  iframe.addEventListener("load", () => {
    if (iframe.__wsRo) {
      try { iframe.__wsRo.disconnect(); } catch (_) {}
      iframe.__wsRo = null;
    }
    fitNow();
    try {
      const d = iframe.contentDocument;
      if (window.ResizeObserver && d && d.body) {
        const ro = new ResizeObserver(fit);
        ro.observe(d.body);
        iframe.__wsRo = ro;
      }
      d.querySelectorAll("img").forEach((im) => im.addEventListener("load", fit, { once: true }));
    } catch (_) {}
    setTimeout(fit, 300);
  });
}

// ---------------------------------------------------------------------------
// misc & cached date formatting (avoids per-row Intl.DateTimeFormat allocation)
// ---------------------------------------------------------------------------
const FMT_TIME = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const FMT_DATE = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
const FMT_DATE_YEAR = new Intl.DateTimeFormat(undefined, { year: "numeric", month: "short", day: "numeric" });
const FMT_FULL = new Intl.DateTimeFormat(undefined, { weekday: "short", year: "numeric", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
let dayCacheAt = 0;
let todayStart = 0;
let yesterdayStart = 0;
let weekAgoStart = 0;
let todayYear = 0;

function refreshDayBounds(t) {
  if (t - dayCacheAt < 60_000 && dayCacheAt !== 0) return;
  dayCacheAt = t;
  const d = new Date(t);
  todayYear = d.getFullYear();
  d.setHours(0, 0, 0, 0);
  todayStart = d.getTime();
  yesterdayStart = todayStart - 86_400_000;
  weekAgoStart = todayStart - 5 * 86_400_000;
}

export function fmtShortTime(ms) {
  const t = Date.now();
  refreshDayBounds(t);
  const d = new Date(ms);
  if (ms >= todayStart && ms < todayStart + 86_400_000) return FMT_TIME.format(d);
  if (ms >= yesterdayStart && ms < todayStart) return "Yesterday";
  if (ms >= weekAgoStart && ms < todayStart) return WEEKDAYS[d.getDay()];
  return d.getFullYear() === todayYear ? FMT_DATE.format(d) : FMT_DATE_YEAR.format(d);
}

export function now() {
  return Date.now();
}

export function tzOffsetMinutes() {
  return new Date().getTimezoneOffset();
}

/// Local calendar parts for a timestamp: [year, month(1-12), day, hour, minute, weekday(0=Sun)].
export function localParts(ms) {
  const d = new Date(ms);
  return [d.getFullYear(), d.getMonth() + 1, d.getDate(), d.getHours(), d.getMinutes(), d.getDay()];
}

export function fmtTime(ms) {
  return FMT_TIME.format(new Date(ms));
}

export function fmtDate(ms, withYear) {
  return (withYear ? FMT_DATE_YEAR : FMT_DATE).format(new Date(ms));
}

export function fmtFull(ms) {
  return FMT_FULL.format(new Date(ms));
}

/// Timestamp (ms) for a local date/time offset: days from today at hh:mm.
export function localAt(daysFromToday, hour, minute) {
  const d = new Date();
  d.setDate(d.getDate() + daysFromToday);
  d.setHours(hour, minute, 0, 0);
  return d.getTime();
}

export function parseLocalInput(v) {
  const t = new Date(v).getTime();
  return isNaN(t) ? 0 : t;
}

export function randomId() {
  if (crypto.randomUUID) return crypto.randomUUID();
  return bufToB64url(crypto.getRandomValues(new Uint8Array(16)));
}

export function onlineNow() {
  return navigator.onLine !== false;
}

export function focusEl(sel) {
  const el = document.querySelector(sel);
  if (el) el.focus();
}

export function scrollIntoViewIfNeeded(el) {
  if (el && el.scrollIntoView) el.scrollIntoView({ block: "nearest" });
}

export function pickFile(accept) {
  return new Promise((resolve) => {
    const i = document.createElement("input");
    i.type = "file";
    if (accept) i.accept = accept;
    i.onchange = () => resolve(i.files && i.files[0] ? i.files[0] : null);
    i.click();
  });
}

export function shareParams() {
  const p = new URLSearchParams(location.search);
  const title = p.get("title") || "";
  const text = p.get("text") || "";
  const url = p.get("url") || "";
  if (!title && !text && !url) return null;
  history.replaceState(null, "", location.pathname + location.hash);
  return JSON.stringify({ title, text: [text, url].filter(Boolean).join("\n") });
}

export function vibrate(ms) {
  try {
    if (navigator.vibrate) navigator.vibrate(ms);
  } catch (_) {}
}

// Position rail labels against the viewport so the scrolling sidebar can't clip them.
export function initSidebarTooltips() {
  const tooltip = document.createElement("div");
  tooltip.className = "sidebar-tooltip";
  tooltip.setAttribute("aria-hidden", "true");
  tooltip.hidden = true;
  document.body.append(tooltip);

  const desktop = matchMedia("(min-width: 1100px)");
  const targetFor = (node) => node instanceof Element
    ? node.closest(".sidebar [data-rail-label]")
    : null;
  let hovered = null;
  let focused = null;

  function hide() {
    tooltip.hidden = true;
  }

  function show(target = hovered || focused) {
    if (!desktop.matches || !target?.closest(".app.sidebar-collapsed")) {
      hide();
      return;
    }

    const rect = target.getBoundingClientRect();
    const sidebar = target.closest(".sidebar").getBoundingClientRect();
    const count = target.querySelector(".nav-count:not([hidden]) .nav-count-full");
    tooltip.textContent = count
      ? `${target.dataset.railLabel} (${count.textContent})`
      : target.dataset.railLabel;
    tooltip.style.left = `${sidebar.right + 4}px`;
    tooltip.hidden = false;
    tooltip.style.top = `${Math.max(4, Math.min(
      rect.top + (rect.height - tooltip.offsetHeight) / 2,
      window.innerHeight - tooltip.offsetHeight - 4,
    ))}px`;
  }

  document.addEventListener("pointerover", (event) => {
    if (event.pointerType === "touch") return;
    const target = targetFor(event.target);
    if (!target || target === targetFor(event.relatedTarget)) return;
    hovered = target;
    show();
  });
  document.addEventListener("pointerout", (event) => {
    if (!hovered || targetFor(event.target) !== hovered) return;
    if (targetFor(event.relatedTarget) === hovered || event.relatedTarget === tooltip) return;
    hovered = null;
    show();
  });
  tooltip.addEventListener("pointerleave", (event) => {
    if (hovered && targetFor(event.relatedTarget) === hovered) return;
    hovered = null;
    show();
  });
  document.addEventListener("focusin", (event) => {
    const target = targetFor(event.target);
    focused = target?.matches(":focus-visible") ? target : null;
    if (focused) show(focused);
  });
  document.addEventListener("focusout", (event) => {
    if (event.target !== focused) return;
    focused = null;
    show();
  });
  document.addEventListener("pointerdown", hide);
  document.addEventListener("click", hide);
  document.addEventListener("scroll", hide, true);
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" || event.key === "[") hide();
  });
  window.addEventListener("resize", hide);
  window.addEventListener("hashchange", hide);
}

// Keep the mobile composer in the visible viewport while the keyboard is open.
export function initComposeViewport() {
  const viewport = window.visualViewport;
  if (!viewport || initComposeViewport.bound) return;
  initComposeViewport.bound = true;
  let frame = 0;
  const update = () => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      const root = document.documentElement;
      root.style.setProperty("--compose-viewport-height", `${viewport.height}px`);
      root.style.setProperty("--compose-viewport-top", `${viewport.offsetTop}px`);
    });
  };
  viewport.addEventListener("resize", update);
  viewport.addEventListener("scroll", update);
  update();
}
