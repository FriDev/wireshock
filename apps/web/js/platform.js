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

export function pushSupported() {
  return "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
}

export async function requestNotifPermission() {
  if (!("Notification" in window)) return "unsupported";
  return await Notification.requestPermission();
}

export async function pushSubscribe(vapidB64url) {
  const reg = await navigator.serviceWorker.getRegistration();
  if (!reg?.active) throw new Error("Reload WireShock and try turning on notifications again.");
  const key = new Uint8Array(b64urlToBuf(vapidB64url));
  let sub = await reg.pushManager.getSubscription();
  if (sub) {
    const currentKey = new Uint8Array(sub.options.applicationServerKey || []);
    if (currentKey.length !== key.length || key.some((byte, i) => byte !== currentKey[i])) {
      await sub.unsubscribe();
      sub = null;
    }
  }
  if (!sub) sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });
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
      await reg.showNotification(title, { body, tag: "wireshock-test", icon: "/icons/icon-192.png", badge: "/icons/badge-96.png", data: { url } });
      return true;
    }
    new Notification(title, { body, icon: "/icons/icon-192.png" });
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

export function swRegister(onUpdate, onMessage) {
  if (!("serviceWorker" in navigator)) return;
  navigator.serviceWorker.addEventListener("message", (e) => {
    try {
      onMessage(JSON.stringify(e.data || {}));
    } catch (_) {}
  });
  let reloading = false;
  navigator.serviceWorker.addEventListener("controllerchange", () => {
    if (reloading || !waitingWorker) return;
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
        document.addEventListener("visibilitychange", () => {
          if (document.visibilityState === "visible") reg.update().catch(() => {});
        });
      })
      .catch(() => {});
  if (document.readyState === "complete") go();
  else addEventListener("load", go);
}

export function swApplyUpdate() {
  if (waitingWorker) waitingWorker.postMessage({ type: "SKIP_WAITING" });
  else location.reload();
}

export async function requestBgSync() {
  try {
    const reg = await navigator.serviceWorker.ready;
    if (reg.sync) await reg.sync.register("outbox");
  } catch (_) {}
}

// ---------------------------------------------------------------------------
// Email HTML → safe srcdoc
// ---------------------------------------------------------------------------
const DROP = "script,iframe,frame,frameset,object,embed,applet,form,input,button,select,textarea,link,meta,base,noscript,template,portal,audio,video,source,track";
const URL_ATTRS = ["href", "src", "action", "formaction", "background", "poster", "xlink:href", "srcset"];

function isRemote(u) {
  return /^\s*(https?:)?\/\//i.test(u);
}

/// Returns { srcdoc, remote } (remote = number of blocked remote resources).
export function buildSrcdoc(html, allowRemote, messageId, dark, cidMapJson) {
  const cidMap = cidMapJson ? JSON.parse(cidMapJson) : {};
  const doc = new DOMParser().parseFromString(String(html || ""), "text/html");
  doc.querySelectorAll(DROP).forEach((n) => n.remove());
  let remote = 0;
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
          const cid = /^\s*cid:(.+)$/i.exec(v);
          if (cid) {
            const part = cidMap[cid[1].replace(/^<|>$/g, "")];
            if (part) el.setAttribute(attr.name, `/api/messages/${messageId}/attachments/${encodeURIComponent(part)}`);
            continue;
          }
          if (isRemote(v) && !allowRemote) {
            remote++;
            el.setAttribute("data-blocked-" + n, v);
            el.removeAttribute(attr.name);
          }
        }
      }
      if (n === "style" && !allowRemote && /url\(\s*['"]?\s*(https?:)?\/\//i.test(v)) {
        remote++;
        el.setAttribute("style", v.replace(/url\([^)]*\)/gi, "none"));
      }
    }
  }
  doc.querySelectorAll("style").forEach((s) => {
    if (!allowRemote && /url\(\s*['"]?\s*(https?:)?\/\//i.test(s.textContent)) {
      remote++;
      s.textContent = s.textContent.replace(/url\(\s*['"]?\s*(https?:)?\/\/[^)]*\)/gi, "none");
    }
    s.textContent = s.textContent.replace(/@import[^;]+;/gi, "");
  });
  doc.querySelectorAll("a[href]").forEach((a) => {
    a.setAttribute("target", "_blank");
    a.setAttribute("rel", "noopener noreferrer");
  });

  // Heuristic: emails that paint their own backgrounds keep a light "paper";
  // simple ones adopt the app's colors so they read well in dark mode.
  const raw = String(html || "");
  const designed = /bgcolor\s*=|background(-color)?\s*:|<table/i.test(raw);
  const adapt = dark && !designed;
  const img = allowRemote ? "img-src data: blob: cid: https: http: 'self'" : "img-src data: blob: cid: 'self'";
  const csp = `default-src 'none'; ${img}; style-src 'unsafe-inline'; font-src data:; media-src 'none'; frame-src 'none'; form-action 'none'; base-uri 'none'`;
  const base = `
    :root{color-scheme:${adapt ? "dark" : "light"}}
    html,body{margin:0;padding:0;overflow-y:hidden}
    body{padding:4px 2px;font:15px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI Variable","Segoe UI",Inter,Roboto,sans-serif;
      color:${adapt ? "#ECEEF5" : "#0F1222"};background:${adapt ? "transparent" : "#FFFFFF"};word-wrap:break-word;overflow-wrap:anywhere}
    a{color:${adapt ? "#A79DFF" : "#5B4BF0"}}
    img{max-width:100%;height:auto}
    img:not([src]){visibility:hidden}
    table{max-width:100%}
    pre{white-space:pre-wrap}
    blockquote{margin:0 0 0 .4em;padding-left:.9em;border-left:2px solid ${adapt ? "#3A4050" : "#D9DCE6"};color:${adapt ? "#B5BBCC" : "#4A5065"}}
  `;
  const body = doc.body ? doc.body.innerHTML : "";
  const headStyles = Array.from(doc.head ? doc.head.querySelectorAll("style") : []).map((s) => s.outerHTML).join("");
  const bodyAttrs = doc.body ? Array.from(doc.body.attributes).filter((a) => ["bgcolor", "style", "class", "text", "link"].includes(a.name)).map((a) => `${a.name}="${a.value.replace(/"/g, "&quot;")}"`).join(" ") : "";
  const srcdoc = `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${csp}"><meta name="referrer" content="no-referrer"><base target="_blank"><style>${base}</style>${headStyles}</head><body ${bodyAttrs}>${body}</body></html>`;
  return { srcdoc, remote, paper: dark && designed };
}

/// Sizes an iframe to its content (requires allow-same-origin; scripts stay disabled).
export function autoHeight(iframe) {
  const fit = () => {
    try {
      const d = iframe.contentDocument;
      if (!d || !d.documentElement) return;
      const h = Math.max(d.documentElement.scrollHeight, d.body ? d.body.scrollHeight : 0);
      iframe.style.height = h + 2 + "px";
    } catch (_) {}
  };
  iframe.addEventListener("load", () => {
    fit();
    try {
      const d = iframe.contentDocument;
      if (window.ResizeObserver && d && d.body) new ResizeObserver(fit).observe(d.body);
      d.querySelectorAll("img").forEach((im) => im.addEventListener("load", fit));
    } catch (_) {}
    setTimeout(fit, 300);
  });
}

// ---------------------------------------------------------------------------
// misc
// ---------------------------------------------------------------------------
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
  return new Date(ms).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

export function fmtDate(ms, withYear) {
  const o = withYear ? { year: "numeric", month: "short", day: "numeric" } : { month: "short", day: "numeric" };
  return new Date(ms).toLocaleDateString([], o);
}

export function fmtFull(ms) {
  return new Date(ms).toLocaleString([], { weekday: "short", year: "numeric", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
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
