// The app's base path (BASE_PATH), from where this worker was registered.
const BASE = new URL(self.registration.scope).pathname.replace(/\/$/, "");
// Rave service worker. It makes the app installable, lets notifications work on
// Android and in the installed app, and keeps the app shell so it starts without
// waiting for the network:
// - build files (/_next/static/, hashed and never changed) and icons: from the
//   cache, fetched once. Not worker scripts: a worker reads its chunk list
//   from its own address (Turbopack's "#params=…"), the cache ignores that
//   part, and a cached answer keeps the address it was stored under, so the
//   worker started with an older build's chunks, which the server no longer
//   has (#185);
// - pages: from the network. The cached copy only when the network fails, or
//   when it is slow (a phone waking up) and the copy belongs to the build the
//   server sent last: a page of an older build would load chunks the server no
//   longer has. When a page from the network shows a new build, the pages of
//   older builds are dropped and open tabs are told (they reload into it);
// - the API is never touched (mail data is kept by the app in IndexedDB).
// v2: drops v1, which could hold worker scripts with an older build's address
// and the HTML page an older server sent for a missing chunk.
const STATIC_CACHE = "rave-static-v2";
// v3: pages carry the build they belong to (BUILD_HEADER).
const PAGE_CACHE = "rave-pages-v3";
// The build the server sent last (one entry, BUILD_KEY).
const META_CACHE = "rave-meta-v1";
// Things shared to the installed app (Web Share Target, see the manifest's
// share_target) wait here until the app has put them in a new message.
const SHARE_CACHE = "rave-share-v1";
const MAX_STATIC = 300;
const MAX_PAGES = 40;
const PAGE_TIMEOUT_MS = 3000;
const BUILD_HEADER = "x-rave-build";
const BUILD_KEY = `${self.registration.scope}__build`;

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) =>
  event.waitUntil(
    (async () => {
      const keep = new Set([STATIC_CACHE, PAGE_CACHE, META_CACHE, SHARE_CACHE]);
      for (const name of await caches.keys()) {
        if (name.startsWith("rave-") && !keep.has(name)) await caches.delete(name);
      }
      await self.clients.claim();
    })(),
  ),
);

function isStatic(path) {
  return (
    path.startsWith(BASE + "/_next/static/") ||
    /^\/(icon|apple-touch-icon|favicon)[^/]*\.(png|svg|ico)$/.test(path.slice(BASE.length)) ||
    path.endsWith(".woff2")
  );
}

/** Worker scripts are left to the browser (see the top). */
function isWorkerScript(request, url) {
  return request.destination === "worker" || request.destination === "sharedworker" || url.hash !== "";
}

function isPage(request, path) {
  const rest = path.slice(BASE.length);
  // API responses (an attachment opened in a frame or tab is a navigation too)
  // are never cached here, and are left to the network and the app shell.
  if (rest.startsWith("/api/")) return false;
  // A public link's page (/s/<token>) and the SSO onboarding page (whose
  // address carries an invitation token): never kept, so no token stays in
  // this cache.
  if (rest.startsWith("/s/")) return false;
  // WebDAV files and well-known responses are not app shells.
  if (rest === "/dav" || rest.startsWith("/dav/")) return false;
  if (rest.startsWith("/.well-known/")) return false;
  if (rest === "/onboarding" || rest === "/onboarding.html" || rest === "/onboarding.txt" || rest.startsWith("/onboarding/")) return false;
  if (request.mode === "navigate") return true;
  // Next's static export: page HTML and the .txt payloads client navigation loads.
  return !rest.startsWith("/api/") && !rest.startsWith("/_next/") && (/\.(html|txt)$/.test(rest) || rest === "/manifest.webmanifest");
}

async function trim(cache, max) {
  const keys = await cache.keys();
  for (let i = 0; i < keys.length - max; i++) await cache.delete(keys[i]);
}

/** Pages are kept by origin and pathname only: query strings can carry tokens. */
function pageCacheKey(request) {
  const url = new URL(request.url);
  return url.origin + url.pathname;
}

/**
 * The build id in a page of the app (Next puts it in the page's data as
 * "b":"rave-…", see next.config.ts), or null (not an app page, or a .txt
 * payload, which has none).
 */
function buildOf(text) {
  const m = /\\?"b\\?"\s*:\s*\\?"(rave-[0-9a-z]+-[0-9a-z]+)\\?"/.exec(text);
  return m ? m[1] : null;
}

/**
 * Whether a cached page may answer while the network has not (yet). When the
 * network failed (offline, the server restarting): any copy, better than
 * nothing. When it is only slow: a copy of the build the server sent last,
 * never one of an older build (its chunks are gone from the server).
 */
function mayServeCached({ networkFailed, cachedBuild, currentBuild }) {
  if (networkFailed) return true;
  return !!cachedBuild && cachedBuild === currentBuild;
}

let currentBuildMemo;
async function currentBuild() {
  if (currentBuildMemo === undefined) {
    const res = await (await caches.open(META_CACHE)).match(BUILD_KEY);
    currentBuildMemo = res ? (await res.text()) || null : null;
  }
  return currentBuildMemo;
}

/** Tell open tabs which build the server has now (they reload into a new one). */
async function announceBuild(build, client) {
  const targets = client ? [client] : await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  for (const c of targets) c.postMessage({ type: "rave-build", build });
}

/**
 * Keep a page from the network, marked with its build. A page of a new build
 * drops the pages of older builds (a slow network must not bring them back)
 * and is announced to open tabs.
 */
async function storePage(cache, key, res) {
  const text = await res.text();
  const build = buildOf(text);
  const headers = new Headers(res.headers);
  // The text is already decoded: no encoding or length of the wire copy.
  headers.delete("content-encoding");
  headers.delete("content-length");
  if (build) headers.set(BUILD_HEADER, build);
  await cache.put(key, new Response(text, { status: res.status, statusText: res.statusText, headers }));
  if (build && build !== (await currentBuild())) {
    currentBuildMemo = build;
    await (await caches.open(META_CACHE)).put(BUILD_KEY, new Response(build));
    for (const req of await cache.keys()) {
      if (req.url === key) continue;
      const old = await cache.match(req);
      if (!old || old.headers.get(BUILD_HEADER) !== build) await cache.delete(req);
    }
    await announceBuild(build);
  }
  void trim(cache, MAX_PAGES);
}

async function cacheFirst(request) {
  const cache = await caches.open(STATIC_CACHE);
  const hit = await cache.match(request);
  if (hit) return hit;
  const res = await fetch(request);
  // Never an HTML page as a build file (an older server answered a missing
  // chunk with the app's page).
  const type = res.headers?.get("content-type") || "";
  if (res.ok && res.type === "basic" && !type.startsWith("text/html")) {
    await cache.put(request, res.clone());
    void trim(cache, MAX_STATIC);
  }
  return res;
}

function networkFirst(event) {
  const request = event.request;
  const key = pageCacheKey(request);
  const cacheP = caches.open(PAGE_CACHE);
  // Stored (and a new build announced) even after a cached copy has answered:
  // the worker is kept alive until then.
  const network = fetch(request).then(async (res) => {
    if (res.ok && res.type === "basic") await storePage(await cacheP, key, res.clone());
    return res;
  });
  event.waitUntil(network.catch(() => {}));
  return (async () => {
    const cache = await cacheP;
    const cachedIf = async (networkFailed) => {
      const cached = await cache.match(key);
      if (!cached) return undefined;
      const cachedBuild = cached.headers?.get(BUILD_HEADER) || null;
      return mayServeCached({ networkFailed, cachedBuild, currentBuild: await currentBuild() }) ? cached : undefined;
    };
    const timeout = new Promise((resolve) => setTimeout(resolve, PAGE_TIMEOUT_MS));
    try {
      const res = await Promise.race([network, timeout.then(() => undefined)]);
      if (res) return res;
      // Slow: a copy of the current build, else keep waiting.
      return (await cachedIf(false)) || (await network);
    } catch {
      const cached = await cachedIf(true);
      if (cached) return cached;
      throw new Error("offline and not cached");
    }
  })();
}

self.addEventListener("fetch", (event) => {
  const request = event.request;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  if (url.pathname === BASE + SHARE_PATH) {
    event.respondWith(receiveShare(request));
    return;
  }
  if (request.method !== "GET") return;
  if (isWorkerScript(request, url)) return;
  if (isStatic(url.pathname)) {
    event.respondWith(cacheFirst(request));
  } else if (isPage(request, url.pathname)) {
    event.respondWith(networkFirst(event));
  }
});

// A tab asks which build the server sent last (it may have started from a
// cached page before the announcement could reach it).
self.addEventListener("message", (event) => {
  if (event.data?.type !== "rave-build?") return;
  event.waitUntil(
    (async () => {
      const build = await currentBuild();
      if (build && event.source) await announceBuild(build, event.source);
    })(),
  );
});

// --- Web Share Target ---
// Android's share sheet posts to BASE/share-target (multipart, see the
// manifest). A static export has no server code for that, so the worker takes
// it: the shared title, text, link and files go into SHARE_CACHE under a fresh
// id and the app is opened at mail?share=<id>, which puts them in a new message
// once signed in (the files as draft attachments) and then deletes them (see
// src/lib/shareTarget.ts). Nothing leaves the device before the person is
// signed in. A GET share (title/text/url in the query) is taken the same way.
const SHARE_PATH = "/share-target";
// Kept in step with src/lib/shareTarget.ts and the manifest's accept list.
const SHARE_MAX_FILES = 10;
const SHARE_MAX_FILE_BYTES = 25 * 1024 * 1024; // the server's attachment limit
const SHARE_MAX_TOTAL_BYTES = 50 * 1024 * 1024;
const SHARE_MAX_TEXT = 100_000;
const SHARE_MAX_AGE_MS = 30 * 60_000;
const SHARE_TYPES = [
  /^image\//,
  /^video\//,
  /^audio\//,
  /^text\//,
  /^application\/pdf$/,
  /^application\/(zip|x-zip-compressed|gzip|x-7z-compressed)$/,
  /^application\/(msword|rtf|vnd\.ms-excel|vnd\.ms-powerpoint)$/,
  /^application\/vnd\.openxmlformats-officedocument\./,
  /^application\/vnd\.oasis\.opendocument\./,
  /^message\/rfc822$/,
];

function shareText(value) {
  return typeof value === "string" ? value.slice(0, SHARE_MAX_TEXT) : "";
}

// Some apps share a file without a type (or as octet-stream): its name decides.
const SHARE_EXTENSIONS = /\.(pdf|zip|docx?|xlsx?|pptx?|od[tsp]|rtf|txt|csv|eml|ics|vcf|vcard)$/i;

function shareTypeAllowed(type, name) {
  return SHARE_TYPES.some((re) => re.test((type || "").toLowerCase())) || SHARE_EXTENSIONS.test(name || "");
}

function shareKey(id, part) {
  return `${self.registration.scope}__share/${id}/${part}`;
}

// Shares older than SHARE_MAX_AGE_MS (never picked up: the app was closed at
// the login page) are deleted on the next share.
async function dropOldShares(cache) {
  const now = Date.now();
  for (const req of await cache.keys()) {
    const m = /__share\/([^/]+)\/meta$/.exec(req.url);
    if (!m) continue;
    const res = await cache.match(req);
    let at = 0;
    try {
      at = (await res.json()).at || 0;
    } catch {
      at = 0;
    }
    if (now - at > SHARE_MAX_AGE_MS) {
      for (const k of await cache.keys()) if (k.url.includes(`__share/${m[1]}/`)) await cache.delete(k);
    }
  }
}

async function receiveShare(request) {
  const appUrl = (query) => `${self.registration.scope}mail?${query}`;
  let title = "";
  let text = "";
  let link = "";
  const files = [];
  const rejected = [];
  try {
    if (request.method === "POST") {
      const form = await request.formData();
      title = shareText(form.get("title"));
      text = shareText(form.get("text"));
      link = shareText(form.get("url"));
      let total = 0;
      for (const f of form.getAll("files")) {
        if (typeof f === "string") continue;
        const name = f.name || "file";
        if (!f.size) continue;
        if (files.length >= SHARE_MAX_FILES) rejected.push({ name, reason: "count" });
        else if (!shareTypeAllowed(f.type, name)) rejected.push({ name, reason: "type" });
        else if (f.size > SHARE_MAX_FILE_BYTES || total + f.size > SHARE_MAX_TOTAL_BYTES) {
          rejected.push({ name, reason: "size" });
        } else {
          total += f.size;
          files.push(f);
        }
      }
    } else {
      const q = new URL(request.url).searchParams;
      title = shareText(q.get("title"));
      text = shareText(q.get("text"));
      link = shareText(q.get("url"));
    }
    const cache = await caches.open(SHARE_CACHE);
    await dropOldShares(cache);
    const id = self.crypto.randomUUID();
    const meta = { at: Date.now(), title, text, url: link, files: [], rejected };
    for (let i = 0; i < files.length; i++) {
      const f = files[i];
      await cache.put(
        shareKey(id, `file/${i}`),
        new Response(f, { headers: { "Content-Type": f.type || "application/octet-stream" } }),
      );
      meta.files.push({ name: f.name || "file", type: f.type || "application/octet-stream", size: f.size });
    }
    await cache.put(shareKey(id, "meta"), new Response(JSON.stringify(meta), { headers: { "Content-Type": "application/json" } }));
    return Response.redirect(appUrl(`share=${id}`), 303);
  } catch {
    // Unreadable form, or no room in Cache Storage: the app says so.
    return Response.redirect(appUrl("share=failed"), 303);
  }
}

// Web Push from the server: new mail while Rav is closed or in the background.
// Not shown when a Rav window is in front: that window shows its own toast.
self.addEventListener("push", (event) => {
  let data = {};
  try {
    data = event.data ? event.data.json() : {};
  } catch {
    data = {};
  }
  event.waitUntil(
    (async () => {
      // The unread count, on mail pushes: the installed app's icon follows it
      // (where the platform has a count badge).
      if (typeof data.unread === "number" && data.unread >= 0) {
        try {
          if (data.unread > 0) await self.navigator.setAppBadge?.(data.unread);
          else await self.navigator.clearAppBadge?.();
        } catch {
          // No badge here.
        }
      }
      // Count-only updates are for the Android app; nothing to show.
      if (data.kind === "badge") return;
      // Started now, while the rest is worked out.
      const avatar = pushAvatar(data.avatar);
      const reminder = data.kind === "reminder";
      const test = data.kind === "test";
      // Mail: the open Rav window shows its own toast. Calendar reminders are
      // always shown, also while Rav is open.
      if (!reminder && !test) {
        const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
        if (windows.some((c) => c.focused && c.visibilityState === "visible")) return;
      }
      const tag = data.tag || "rav";
      let title = data.title || "New email";
      let body = reminder ? reminderBody(data) : data.body || "";
      // New mail onto the folder's notification still showing: it says how
      // many came since (not the unread count, which is for the icon badge).
      const count = typeof data.count === "number" && data.count > 0 ? data.count : 0;
      let newCount = count;
      if (count && !data.kind) {
        const earlier = await shownNewCount(tag);
        if (earlier > 0) {
          newCount = Math.min(earlier + count, 9999);
          // The latest mail: its sender and subject (the body of a push of several).
          const latest = count > 1 ? data.body : data.title;
          title = `${newCount} new emails`;
          body = latest || body;
        }
      }
      await self.registration.showNotification(title, {
        body,
        tag,
        renotify: true,
        requireInteraction: reminder,
        // The user's notification sound is off (Settings → Notifications).
        silent: data.silent === true,
        // The sender's picture as the icon, and a chat picture's thumbnail
        // (Chrome and Edge show `image`; others leave it out): short-lived
        // signed paths on this server, fetched by the browser without cookies.
        icon: (await avatar) || BASE + (data.icon || "/icon-192.png"),
        image: pushPicture(data.image),
        badge: BASE + (data.badge || "/icon-badge.png"),
        data: { hash: data.hash || "", newCount },
      });
    })(),
  );
});

// A picture's signed path from the payload (`/api/push/img/…`, see the
// server's push_images) as a URL under BASE; anything else is ignored.
const PUSH_PICTURE = /^\/api\/push\/img\/[A-Za-z0-9_\-/]+$/;
function pushPicture(path) {
  return typeof path === "string" && PUSH_PICTURE.test(path) && !path.includes("..") ? BASE + path : undefined;
}

// The sender's picture as the icon only once it loads (within AVATAR_WAIT_MS):
// a path whose picture cannot be made (a slow homeserver, an SVG avatar) would
// otherwise leave the notification with no icon instead of the app's. The
// server sends it with a 15-minute cache life, so the notification's own fetch
// takes it from the HTTP cache.
const AVATAR_WAIT_MS = 3000;
async function pushAvatar(path) {
  const url = pushPicture(path);
  if (!url) return undefined;
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), AVATAR_WAIT_MS);
  try {
    const res = await fetch(url, { credentials: "omit", signal: ctrl.signal });
    return res.ok ? url : undefined;
  } catch {
    return undefined;
  } finally {
    clearTimeout(timer);
  }
}

// The new mails a notification still showing with this tag stands for (0: none showing).
async function shownNewCount(tag) {
  try {
    const shown = (await self.registration.getNotifications?.({ tag })) || [];
    return shown.reduce((n, s) => Math.max(n, (s.data && s.data.newCount) || 0), 0);
  } catch {
    return 0;
  }
}

// "In 10 min · 09:30 · Room 3", in the device's own time zone and language.
function reminderBody(data) {
  const start = data.start ? new Date(data.start) : null;
  if (!start || isNaN(start.getTime())) return data.body || "";
  const mins = Math.round((start.getTime() - Date.now()) / 60000);
  const when = mins <= 0 ? "Now" : mins < 60 ? `In ${mins} min` : `In ${Math.round(mins / 6) / 10} h`;
  const time = start.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  return [when, time, data.location].filter(Boolean).join(" · ");
}

// A notification click opens the message: in an open Rav window if there is one,
// otherwise in a new one.
self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const hash = (event.notification.data && event.notification.data.hash) || "";
  event.waitUntil(
    (async () => {
      const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      const rav = windows.find((c) => new URL(c.url).pathname.startsWith(BASE + "/mail"));
      if (rav) {
        await rav.focus();
        rav.postMessage({ type: "rav-open", hash });
        return;
      }
      await self.clients.openWindow(BASE + "/mail" + hash);
    })(),
  );
});
