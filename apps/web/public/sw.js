/* WireShock service worker.
 *
 * This file is a template: scripts/precache.mjs (Trunk post_build hook)
 * replaces the PRECACHE placeholder with the list of built files and
 * __VERSION__ with a content hash. Do not reformat the two lines below.
 */
const PRECACHE = self.__WS_PRECACHE || [/*__PRECACHE__*/];
const VERSION = "__VERSION__";

const SHELL_PREFIX = "wireshock-shell-";
const SHELL_CACHE = SHELL_PREFIX + VERSION;
// Runtime cache for same-origin static files that are not part of the build
// (e.g. /demo/*.svg). Not versioned: entries are revalidated on every use.
const RUNTIME_CACHE = "wireshock-runtime-v1";
const INDEX = "/index.html";
const NAV_TIMEOUT_MS = 3000;
const ICON = "/icons/notification-192.png";
const BADGE = "/icons/badge-96.png";

const PRECACHE_SET = new Set(PRECACHE);

// ---------------------------------------------------------------- lifecycle

self.addEventListener("install", (event) => {
  // Activate immediately. Navigations are network-first, so a freshly loaded
  // page always references the newest build; an older worker left in charge
  // would answer its asset requests from the previous build's cache. Pages
  // that are already open keep the code they loaded and are offered a reload.
  self.skipWaiting();
  event.waitUntil(
    (async () => {
      const cache = await caches.open(SHELL_CACHE);
      // Like cache.addAll(), but strips the "redirected" flag: hosts such as
      // Cloudflare static assets redirect /index.html → /, and a redirected
      // response can't be used to answer a navigation.
      await Promise.all(
        PRECACHE.map(async (url) => {
          const res = await fetch(new Request(url, { cache: "reload" }));
          if (!res.ok) throw new Error("precache failed: " + url + " " + res.status);
          await cache.put(url, await cleanResponse(res));
        })
      );
    })()
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      const keys = await caches.keys();
      await Promise.all(
        keys
          .filter((k) => k.startsWith(SHELL_PREFIX) && k !== SHELL_CACHE)
          .map((k) => caches.delete(k))
      );
      await self.clients.claim();
    })()
  );
});

self.addEventListener("message", (event) => {
  const data = event.data;
  if (data && data.type === "SKIP_WAITING") self.skipWaiting();
});

async function cleanResponse(res) {
  if (!res.redirected) return res;
  const body = await res.blob();
  return new Response(body, { status: res.status, statusText: res.statusText, headers: res.headers });
}

// ---------------------------------------------------------------- fetch

self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  // The API (including OAuth callbacks and the event WebSocket) always goes
  // straight to the network; the app does its own data caching in IndexedDB.
  if (url.pathname === "/api" || url.pathname.startsWith("/api/")) return;
  if (url.pathname === "/admin" || url.pathname.startsWith("/admin/")) return;
  if (req.headers.has("range")) return;

  if (req.mode === "navigate") {
    event.respondWith(handleNavigate(event));
    return;
  }
  if (PRECACHE_SET.has(url.pathname)) {
    // Only content-hashed files are immutable. Trunk's /snippets/<crate-hash>/
    // paths keep their URL when the file changes, so they must be checked
    // against the network (with the cache as an offline fallback).
    event.respondWith(isImmutable(url.pathname) ? cacheFirst(req) : networkFirst(req));
    return;
  }
  event.respondWith(staleWhileRevalidate(event));
});

async function handleNavigate(event) {
  const network = fetch(event.request).then(async (res) => {
    if (res.ok && (res.headers.get("content-type") || "").includes("text/html")) {
      const copy = res.clone();
      event.waitUntil(
        cleanResponse(copy)
          .then((clean) => caches.open(SHELL_CACHE).then((c) => c.put(INDEX, clean)))
          .catch(() => {})
      );
    }
    return res;
  });
  // Swallow rejection on the side branch so it is not reported as unhandled.
  network.catch(() => {});

  const timeout = new Promise((resolve) => setTimeout(() => resolve(null), NAV_TIMEOUT_MS));
  try {
    const res = await Promise.race([network, timeout]);
    if (res) return res;
    // Slow network: serve the cached shell if we have one, else keep waiting.
    const cached = await cachedIndex();
    return cached || (await network);
  } catch (_) {
    const cached = await cachedIndex();
    if (cached) return cached;
    return new Response(
      "<!doctype html><meta charset=utf-8><title>WireShock</title>" +
        "<p style=\"font-family:system-ui;padding:2rem\">You're offline and WireShock " +
        "hasn't been cached yet. Reconnect and reload.</p>",
      { status: 503, headers: { "content-type": "text/html; charset=utf-8" } }
    );
  }
}

async function cachedIndex() {
  return (
    (await caches.match(INDEX, { cacheName: SHELL_CACHE })) ||
    (await caches.match(INDEX)) ||
    (await caches.match("/"))
  );
}

// e.g. /wireshock-web-4ab2b0f6b13a2732.js, /styles-cde92e521995a974.css
function isImmutable(path) {
  return !path.startsWith("/snippets/") && /-[0-9a-f]{16}(_bg)?\.(js|wasm|css)$/.test(path);
}

async function networkFirst(req) {
  const cache = await caches.open(SHELL_CACHE);
  try {
    const res = await fetch(req, { cache: "no-cache" });
    if (res.ok && res.type === "basic") cache.put(req, res.clone()).catch(() => {});
    return res;
  } catch (e) {
    const hit = await cache.match(req, { ignoreSearch: true });
    if (hit) return hit;
    throw e;
  }
}

async function cacheFirst(req) {
  const cache = await caches.open(SHELL_CACHE);
  const hit = await cache.match(req, { ignoreSearch: true });
  if (hit) return hit;
  const res = await fetch(req);
  if (res.ok && res.type === "basic") cache.put(req, res.clone()).catch(() => {});
  return res;
}

async function staleWhileRevalidate(event) {
  const req = event.request;
  const cache = await caches.open(RUNTIME_CACHE);
  const hit = await cache.match(req);
  const network = fetch(req).then((res) => {
    if (res.ok && res.type === "basic") {
      return cache.put(req, res.clone()).then(() => res, () => res);
    }
    return res;
  });
  if (hit) {
    event.waitUntil(network.catch(() => {}));
    return hit;
  }
  return network;
}

// ---------------------------------------------------------------- push

self.addEventListener("pushsubscriptionchange", (event) => {
  event.waitUntil(restorePushSubscription());
});

async function restorePushSubscription() {
  try {
    const session = await fetch("/api/auth/session", { cache: "no-store" });
    const owner = session.ok && (await session.json()).user?.id;
    if (!owner) return;
    const response = await fetch("/api/push/vapid", { cache: "no-store" });
    if (!response.ok) return;
    const key = (await response.json()).public_key.replace(/-/g, "+").replace(/_/g, "/");
    const decoded = atob(key.padEnd(Math.ceil(key.length / 4) * 4, "="));
    const options = { userVisibleOnly: true, applicationServerKey: Uint8Array.from(decoded, (c) => c.charCodeAt(0)) };
    const push = self.registration.pushManager;
    if (await push.permissionState(options) !== "granted") return;
    const subscription = (await push.getSubscription()) || (await push.subscribe(options));
    const { endpoint, keys } = subscription.toJSON();
    await fetch("/api/push/subscribe", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-WireShock": "1", "X-WireShock-Account": owner },
      body: JSON.stringify({ endpoint, keys }),
    });
  } catch (_) {
    // The signed-in app retries registration on its next launch.
  }
}

self.addEventListener("push", (event) => {
  event.waitUntil(handlePush(event));
});

async function handlePush(event) {
  let p = null;
  try {
    p = event.data ? event.data.json() : null;
  } catch (_) {
    p = null;
  }
  if (!p || typeof p !== "object") p = {};
  const payload = {
    title: typeof p.title === "string" && p.title ? p.title : "New mail",
    body: typeof p.body === "string" ? p.body : "",
    tag: typeof p.tag === "string" && p.tag ? p.tag : "wireshock",
    url: typeof p.url === "string" && p.url ? p.url : "/",
    account_id: p.account_id ?? null,
    message_id: p.message_id ?? null,
    owner: typeof p.owner === "string" ? p.owner : null,
    unread_total: Number.isFinite(p.unread_total) ? p.unread_total : null,
  };

  if (payload.unread_total !== null && self.navigator && "setAppBadge" in self.navigator) {
    try {
      if (payload.unread_total > 0) await self.navigator.setAppBadge(payload.unread_total);
      else await self.navigator.clearAppBadge();
    } catch (_) {}
  }

  const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  const focused = payload.account_id && windows.find((c) => c.focused);
  if (focused) focused.postMessage({ type: "PUSH", payload });

  // Browsers require every push (userVisibleOnly) to show a notification, or
  // they may throttle/revoke the subscription (Safari does). When the app is
  // focused the in-app toast is the primary UI, so show it silently and
  // dismiss it shortly after.
  const actions = !focused && payload.owner && Number.isSafeInteger(payload.message_id)
    ? await notificationActions(payload.owner) : [];
  await self.registration.showNotification(payload.title, {
    body: payload.body,
    tag: payload.tag,
    icon: ICON,
    badge: BADGE,
    data: { url: payload.url, owner: payload.owner, message_id: payload.message_id, operation: crypto.randomUUID() },
    actions,
    renotify: !focused,
    silent: !!focused,
    timestamp: Date.now(),
  });
  if (payload.tag === "test") {
    for (const client of windows) client.postMessage({ type: "PUSH_TEST_RECEIVED" });
  }
  if (focused) {
    // Stay inside event.waitUntil so the worker isn't killed before closing.
    await new Promise((r) => setTimeout(r, 4000));
    const shown = await self.registration.getNotifications({ tag: payload.tag });
    shown.forEach((n) => n.close());
  }
}

const MAIL_ACTIONS = {
  reply: { action: "reply", title: "Reply", type: "text" },
  archive: { action: "archive", title: "Archive" },
  mark_read: { action: "mark_read", title: "Mark as read" },
};

async function notificationActions(owner) {
  let pair = "reply,archive";
  try {
    const cache = await caches.open("wireshock-push-preferences");
    const response = await cache.match("/api/push/preferences/" + encodeURIComponent(owner));
    if (response) pair = await response.text();
  } catch (_) {}
  const choices = [...new Set(pair.split(","))].filter((action) => Object.hasOwn(MAIL_ACTIONS, action));
  return (choices.length === 2 ? choices : ["reply", "archive"]).map((action) => MAIL_ACTIONS[action]);
}

self.addEventListener("notificationclick", (event) => {
  event.waitUntil(handleNotificationClick(event));
});

async function handleNotificationClick(event) {
  const notification = event.notification;
  const data = notification.data || {};
  const raw = data.url || "/";
  const action = event.action;
  if (!Object.hasOwn(MAIL_ACTIONS, action) || !data.owner || !Number.isSafeInteger(data.message_id)
      || (action === "reply" && typeof event.reply !== "string")) {
    notification.close();
    await openOrFocus(raw);
    return;
  }

  try {
    const ownerHeaders = { "X-WireShock-Account": data.owner };
    const id = data.message_id;
    const operation = data.operation + "-" + action;
    let path = "/api/messages/actions";
    let body = { client_op_id: operation, ids: [id], action: { type: action } };
    if (action === "reply") {
      const text = event.reply.trim();
      if (!text) return;
      const response = await fetch("/api/messages/" + id, { headers: ownerHeaders, cache: "no-store" });
      if (!response.ok) throw new Error("Message unavailable");
      const detail = await response.json();
      const summary = detail.summary;
      path = "/api/send";
      body = {
        client_op_id: operation,
        account_id: summary.account_id,
        to: detail.reply_to?.length ? detail.reply_to : [summary.from],
        cc: [],
        bcc: [],
        subject: /^re:/i.test(summary.subject) ? summary.subject : "Re: " + summary.subject,
        text,
        reply_to_id: id,
        attachments: [],
      };
    }
    const result = await fetch(path, {
      method: "POST",
      headers: { ...ownerHeaders, "Content-Type": "application/json", "X-WireShock": "1" },
      credentials: "same-origin",
      body: JSON.stringify(body),
    });
    if (!result.ok) throw new Error("Mail action failed");
    notification.close();
  } catch (_) {
    await self.registration.showNotification(
      action === "reply" ? "Reply wasn’t sent" : "Mail action couldn’t be completed",
      { body: "Open WireShock to try again.", icon: ICON, badge: BADGE, data: { url: raw } },
    );
  }
}

async function openOrFocus(raw) {
  let url;
  try {
    url = new URL(raw, self.location.origin);
  } catch (_) {
    url = new URL("/", self.location.origin);
  }
  if (url.origin !== self.location.origin) url = new URL("/", self.location.origin);
  const href = url.pathname + url.search + url.hash;

  const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  const same = windows.filter((c) => {
    try {
      return new URL(c.url).origin === self.location.origin;
    } catch (_) {
      return false;
    }
  });
  const client = same.find((c) => c.focused) || same.find((c) => c.visibilityState === "visible") || same[0];
  if (client) {
    try {
      await client.focus();
    } catch (_) {}
    client.postMessage({ type: "NAVIGATE", url: href });
    return;
  }
  await self.clients.openWindow(href);
}

// ---------------------------------------------------------------- background sync

self.addEventListener("sync", (event) => {
  if (event.tag === "outbox") event.waitUntil(syncOutbox());
});

async function syncOutbox() {
  const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  if (windows.length) {
    for (const c of windows) c.postMessage({ type: "DRAIN_OUTBOX" });
    return;
  }
  await drainOutbox();
}

function idbOpenExisting(name) {
  return new Promise((resolve, reject) => {
    // No version: never upgrade the app's schema. If the DB doesn't exist the
    // open would create an empty v1 DB, which would confuse the app's own
    // upgrade path — abort that so nothing is created.
    const req = indexedDB.open(name);
    let created = false;
    req.onupgradeneeded = () => {
      created = true;
      req.transaction.abort();
    };
    req.onsuccess = () => {
      const db = req.result;
      // Let the app upgrade the schema while we're open.
      db.onversionchange = () => db.close();
      resolve(db);
    };
    req.onerror = () => (created ? resolve(null) : reject(req.error));
    req.onblocked = () => reject(new Error("idb open blocked"));
  });
}

function idbRequest(req) {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

function idbDone(tx) {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error || new Error("idb tx aborted"));
  });
}

async function drainOutbox() {
  const session = await fetch("/api/auth/session", { cache: "no-store", credentials: "same-origin" });
  if (!session.ok) return;
  const owner = (await session.json())?.user?.id;
  if (typeof owner !== "string" || !owner) return;
  const db = await idbOpenExisting(`wireshock-user-${owner}`);
  if (!db) return;
  try {
    if (!db.objectStoreNames.contains("outbox")) return;
    const tx = db.transaction("outbox", "readonly");
    const items = await idbRequest(tx.objectStore("outbox").getAll());
    items.sort((a, b) => (a.created_at || 0) - (b.created_at || 0));

    for (const item of items) {
      if (item?.send_receipt) continue;
      if (!item || typeof item.path !== "string" || !item.path.startsWith("/api/")) {
        await deleteItem(db, item && item.id);
        continue;
      }
      // Network error rejects here → sync event fails → browser retries later.
      const res = await fetch(item.path, {
        method: "POST",
        headers: { "content-type": "application/json", "X-WireShock": "1", "X-WireShock-Account": owner },
        credentials: "same-origin",
        body: typeof item.body === "string" ? item.body : JSON.stringify(item.body ?? null),
      });
      // Auth / throttling problems are transient from the user's point of view:
      // keep the item so it goes out once they sign in again or the limit lifts.
      if (res.status === 401 || res.status === 403 || res.status === 408 || res.status === 429) {
        throw new Error("outbox: retry later (" + res.status + ")");
      }
      if (res.status >= 500) throw new Error("outbox: server error " + res.status);
      // Keep the receipt so the next window can reconcile the outgoing
      // message with the server copy. A failed send leaves its draft intact.
      if (res.ok && item.kind === "send") {
        const receipt = await res.json();
        const stores = item.local_draft_id ? ["outbox", "drafts"] : ["outbox"];
        const tx = db.transaction(stores, "readwrite");
        tx.objectStore("outbox").put({ ...item, send_receipt: receipt });
        if (item.local_draft_id) tx.objectStore("drafts").delete(item.local_draft_id);
        await idbDone(tx);
      } else {
        await deleteItem(db, item.id);
      }
    }
  } finally {
    db.close();
  }
}

async function deleteItem(db, id) {
  if (id === undefined || id === null) return;
  const tx = db.transaction("outbox", "readwrite");
  tx.objectStore("outbox").delete(id);
  await idbDone(tx);
}
