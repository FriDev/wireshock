// Network bridge: JSON API calls, live event socket and demo-mode routing.
// Kept in JS so the wasm binary stays small; Rust does the (de)serialization.

let demoMod = null;

let accountOwner = null;

export function setAccountOwner(owner) {
  const previous = accountOwner;
  accountOwner = owner;
  if (previous && previous !== owner) {
    clearTimeout(reconnectTimer);
    ws?.close();
  }
  if (isDemo()) return;
  if (previous !== owner) globalThis.WireShockNative?.postMessage?.(owner ? "signed-in" : "signed-out");
  try {
    if (owner) localStorage.setItem("ws.cacheOwner", owner);
    else if (!previous || cachedAccountOwner() === previous) localStorage.removeItem("ws.cacheOwner");
  } catch (_) {}
}

export function cachedAccountOwner() {
  try { return localStorage.getItem("ws.cacheOwner"); } catch (_) { return null; }
}

addEventListener("storage", (event) => {
  if (event.key === "ws.cacheOwner" && accountOwner && event.newValue !== accountOwner && !isDemo()) {
    location.reload();
  }
});

export function isDemo() {
  return !!globalThis.__wsDemo;
}

export function setDemo(on) {
  globalThis.__wsDemo = !!on;
  try {
    if (on) sessionStorage.setItem("wsDemo", "1");
    else sessionStorage.removeItem("wsDemo");
  } catch (_) {}
}

// An explicit real sign-up / sign-in URL (no `?demo`) ends a demo session left in this tab:
// `sessionStorage.wsDemo` otherwise keeps the tab in demo mode, including after Back/Forward.
const REAL_AUTH_HASH = /^#\/(signup|login)(?:[/?]|$)/;

export function demoRequested() {
  try {
    if (/[?&]demo\b/.test(location.search)) return true;
    if (REAL_AUTH_HASH.test(location.hash)) {
      sessionStorage.removeItem("wsDemo");
      return false;
    }
    return sessionStorage.getItem("wsDemo") === "1";
  } catch (_) {
    return false;
  }
}

export function isLocalHost() {
  const h = location.hostname;
  return (
    h === "localhost" ||
    h === "127.0.0.1" ||
    h === "[::1]" ||
    h.endsWith(".local") ||
    /^(10|192\.168|172\.(1[6-9]|2\d|3[01]))\./.test(h)
  );
}

async function demo() {
  if (!demoMod) demoMod = await import(new URL("/demo.js", location.origin).href);
  return demoMod;
}

/// Returns "<status>\n<body text>". Rejects on network failure.
export async function api(method, path, body) {
  if (globalThis.__wsDemo) {
    const m = await demo();
    const r = await m.handle(method, path, body ?? null);
    return r.status + "\n" + JSON.stringify(r.body ?? null);
  }
  const headers = { Accept: "application/json" };
  const init = { method, credentials: "same-origin", headers };
  if (method !== "GET") headers["X-WireShock"] = "1";
  if (accountOwner) headers["X-WireShock-Account"] = accountOwner;
  if (body != null) {
    headers["Content-Type"] = "application/json";
    init.body = body;
  }
  const ctrl = new AbortController();
  const t = setTimeout(() => ctrl.abort(), 30000);
  init.signal = ctrl.signal;
  try {
    const res = await fetch(path, init);
    const text = await res.text();
    return res.status + "\n" + text;
  } finally {
    clearTimeout(t);
  }
}

/// Best-effort fire-and-forget request with `keepalive` for flushing queued
/// optimistic batches when the page is being hidden or closed.
export function apiKeepalive(method, path, body) {
  if (globalThis.__wsDemo) {
    demo().then((m) => m.handle(method, path, body ?? null)).catch(() => {});
    return;
  }
  const headers = { Accept: "application/json" };
  const init = { method, credentials: "same-origin", headers };
  if (method !== "GET") headers["X-WireShock"] = "1";
  if (accountOwner) headers["X-WireShock-Account"] = accountOwner;
  if (body != null) {
    headers["Content-Type"] = "application/json";
    init.body = body;
    // Browsers reject keepalive payloads above 64 KiB.
    if (body.length <= 60000) init.keepalive = true;
  } else {
    init.keepalive = true;
  }
  fetch(path, init).catch(() => {});
}

export async function streamSearch(path, controller, onUpdate) {
  const timer = setTimeout(() => controller.abort(), 30000);
  try {
    if (isDemo()) {
      const m = await demo();
      const result = await m.handle("GET", path, null);
      if (result.status !== 200) throw new Error("Search failed");
      onUpdate(JSON.stringify({ done: true, results: result.body }));
      return;
    }
    const response = await fetch(path, {
      credentials: "same-origin",
      headers: { Accept: "text/event-stream, application/json", ...((accountOwner && { "X-WireShock-Account": accountOwner }) || {}) },
      signal: controller.signal,
    });
    if (!response.ok) throw new Error("Search failed");
    if (!response.headers.get("content-type")?.startsWith("text/event-stream")) {
      onUpdate(JSON.stringify({ done: true, results: await response.json() }));
      return;
    }
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let pending = "";
    try {
      while (true) {
        const { value, done } = await reader.read();
        pending += decoder.decode(value, { stream: !done });
        let newline;
        while ((newline = pending.indexOf("\n")) !== -1) {
          const line = pending.slice(0, newline);
          pending = pending.slice(newline + 1);
          if (line.startsWith("data: ")) onUpdate(line.slice(6));
        }
        if (done) break;
      }
    } finally {
      reader.releaseLock();
    }
  } finally {
    clearTimeout(timer);
  }
}

export function accountQuery() {
  return accountOwner ? `?account_owner=${encodeURIComponent(accountOwner)}` : "";
}

export async function downloadAttachment(messageId, partId, filename) {
  if (globalThis.__wsDemo) {
    const m = await demo();
    const blob = await m.attachment(messageId, partId);
    saveBlob(blob, filename);
    return;
  }
  const a = document.createElement("a");
  a.href = `/api/messages/${messageId}/attachments/${encodeURIComponent(partId)}${accountQuery()}`;
  a.download = filename || "";
  a.rel = "noopener";
  document.body.appendChild(a);
  a.click();
  a.remove();
}

export async function fetchAttachmentText(messageId, partId) {
  if (globalThis.__wsDemo) {
    const m = await demo();
    const blob = await m.attachment(messageId, partId);
    return await blob.text();
  }
  const res = await fetch(`/api/messages/${messageId}/attachments/${encodeURIComponent(partId)}${accountQuery()}`, {
    credentials: "same-origin",
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return await res.text();
}

export function saveText(filename, text, mime) {
  saveBlob(new Blob([text], { type: mime || "application/octet-stream" }), filename);
}

function saveBlob(blob, filename) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename || "download";
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 4000);
}

// ---------------------------------------------------------------------------
// Live events
// ---------------------------------------------------------------------------

let ws = null;
let backoff = 1000;
let reconnectTimer = 0;
let pingTimer = 0;
let onMsgCb = null;
let onStateCb = null;
let started = false;

export function eventsConnect(onMsg, onState) {
  onMsgCb = onMsg;
  onStateCb = onState;
  if (started) {
    if (!isDemo() && (!ws || ws.readyState > 1)) open();
    return;
  }
  started = true;
  if (globalThis.__wsDemo) {
    demo().then((m) => {
      m.onEvent((evt) => onMsgCb && onMsgCb(JSON.stringify(evt)));
      onStateCb && onStateCb("open");
    });
    return;
  }
  open();
  addEventListener("online", () => {
    if (!ws || ws.readyState > 1) {
      backoff = 1000;
      open();
    }
  });
}

function open() {
  clearTimeout(reconnectTimer);
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  let sock;
  try {
    if (!accountOwner) return;
    sock = new WebSocket(`${proto}//${location.host}/api/events${accountQuery()}`);
  } catch (_) {
    schedule();
    return;
  }
  ws = sock;
  sock.onopen = () => {
    backoff = 1000;
    onStateCb && onStateCb("open");
    clearInterval(pingTimer);
    pingTimer = setInterval(() => eventsSend('{"type":"ping"}'), 30000);
  };
  sock.onmessage = (e) => {
    if (typeof e.data === "string" && onMsgCb) onMsgCb(e.data);
  };
  sock.onclose = () => {
    clearInterval(pingTimer);
    if (ws === sock) ws = null;
    onStateCb && onStateCb("closed");
    schedule();
  };
  sock.onerror = () => {
    try {
      sock.close();
    } catch (_) {}
  };
}

function schedule() {
  clearTimeout(reconnectTimer);
  const jitter = Math.random() * 0.3 * backoff;
  reconnectTimer = setTimeout(() => {
    if (navigator.onLine !== false) open();
    else schedule();
  }, backoff + jitter);
  backoff = Math.min(backoff * 2, 30000);
}

export function eventsSend(json) {
  if (globalThis.__wsDemo) {
    if (demoMod && demoMod.clientEvent) {
      try {
        demoMod.clientEvent(JSON.parse(json));
      } catch (_) {}
    }
    return;
  }
  if (ws && ws.readyState === 1) {
    try {
      ws.send(json);
    } catch (_) {}
  }
}
