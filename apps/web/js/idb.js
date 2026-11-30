// Tiny promise wrapper around IndexedDB. Values cross the wasm boundary as
// JSON strings; inside IDB they are stored as structured objects so the
// service worker can read the outbox directly.

// v3: drops the `vault` / `remote` stores a short-lived v2 build created.
const VERSION = 3;
let dbName = "wireshock";
let dbp = null;

export function idbUse(name) {
  if (name !== dbName) {
    dbName = name;
    dbp = null;
  }
}

function db() {
  if (!dbp) {
    dbp = new Promise((resolve, reject) => {
      const req = indexedDB.open(dbName, VERSION);
      req.onupgradeneeded = () => {
        const d = req.result;
        if (!d.objectStoreNames.contains("accounts")) d.createObjectStore("accounts", { keyPath: "id" });
        if (!d.objectStoreNames.contains("folders")) d.createObjectStore("folders", { keyPath: "id" });
        if (!d.objectStoreNames.contains("messages")) {
          const s = d.createObjectStore("messages", { keyPath: "id" });
          s.createIndex("folder_date", ["folder_id", "date"]);
          s.createIndex("thread_id", "thread_id");
          s.createIndex("account_id", "account_id");
        }
        if (!d.objectStoreNames.contains("bodies")) {
          const s = d.createObjectStore("bodies", { keyPath: "id" });
          s.createIndex("accessed", "accessed");
        }
        if (!d.objectStoreNames.contains("meta")) d.createObjectStore("meta");
        if (!d.objectStoreNames.contains("outbox")) {
          const s = d.createObjectStore("outbox", { keyPath: "id" });
          s.createIndex("created_at", "created_at");
        }
        if (!d.objectStoreNames.contains("drafts")) d.createObjectStore("drafts", { keyPath: "id" });
        for (const old of ["vault", "remote"]) if (d.objectStoreNames.contains(old)) d.deleteObjectStore(old);
      };
      req.onsuccess = () => {
        const d = req.result;
        d.onversionchange = () => {
          d.close();
          dbp = null;
        };
        resolve(d);
      };
      req.onerror = () => reject(req.error);
      // Another tab or an older service worker still has the previous schema
      // open. The request stays pending and succeeds as soon as that
      // connection closes (current builds close on `versionchange`), so wait
      // instead of failing startup.
      req.onblocked = () => console.warn("WireShock: waiting for other tabs to release the local database");
    });
  }
  return dbp;
}

function done(tx) {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error || new Error("aborted"));
  });
}

function reqP(r) {
  return new Promise((resolve, reject) => {
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
}

export async function idbGetAll(store) {
  const d = await db();
  const tx = d.transaction(store, "readonly");
  const all = await reqP(tx.objectStore(store).getAll());
  return JSON.stringify(all);
}

export async function idbGet(store, keyJson) {
  const d = await db();
  const tx = d.transaction(store, "readonly");
  const v = await reqP(tx.objectStore(store).get(JSON.parse(keyJson)));
  return v === undefined ? null : JSON.stringify(v);
}

export async function idbPutMany(store, arrJson) {
  const arr = JSON.parse(arrJson);
  if (!arr.length) return;
  const d = await db();
  const tx = d.transaction(store, "readwrite");
  const s = tx.objectStore(store);
  for (const v of arr) s.put(v);
  await done(tx);
}

export async function idbDeleteMany(store, keysJson) {
  const keys = JSON.parse(keysJson);
  if (!keys.length) return;
  const d = await db();
  const tx = d.transaction(store, "readwrite");
  const s = tx.objectStore(store);
  for (const k of keys) s.delete(k);
  await done(tx);
}

export async function idbClear(storesJson) {
  const stores = JSON.parse(storesJson);
  const d = await db();
  const tx = d.transaction(stores, "readwrite");
  for (const st of stores) tx.objectStore(st).clear();
  await done(tx);
}

export async function idbMetaGet(key) {
  const d = await db();
  const v = await reqP(d.transaction("meta", "readonly").objectStore("meta").get(key));
  return v === undefined ? null : JSON.stringify(v);
}

export async function idbMetaSet(key, json) {
  const d = await db();
  const tx = d.transaction("meta", "readwrite");
  tx.objectStore("meta").put(JSON.parse(json), key);
  await done(tx);
}

// Bodies: LRU by `accessed`.
export async function idbBodyGet(id) {
  const d = await db();
  const tx = d.transaction("bodies", "readwrite");
  const s = tx.objectStore("bodies");
  const v = await reqP(s.get(id));
  if (!v) return null;
  v.accessed = Date.now();
  s.put(v);
  return JSON.stringify(v.detail);
}

export async function idbBodyPut(id, detailJson, maxEntries) {
  const d = await db();
  const tx = d.transaction("bodies", "readwrite");
  const s = tx.objectStore("bodies");
  s.put({ id, accessed: Date.now(), detail: JSON.parse(detailJson) });
  const count = await reqP(s.count());
  if (count > maxEntries) {
    let excess = count - maxEntries;
    const cur = s.index("accessed").openCursor();
    await new Promise((resolve) => {
      cur.onsuccess = () => {
        const c = cur.result;
        if (!c || excess <= 0) return resolve();
        c.delete();
        excess--;
        c.continue();
      };
      cur.onerror = () => resolve();
    });
  }
  await done(tx);
}
