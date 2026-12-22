// @vitest-environment node
/**
 * The service worker's page and build-file caches (public/sw.js): private
 * token pages are never kept; pages carry their build, and a cached page of an
 * older build never answers while the network is only slow; a new build drops
 * older pages and is announced to the tabs; worker scripts are left to the
 * browser (#185).
 */
import { readFileSync } from "node:fs";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { FakeCacheStorage } from "./fakeCaches";

const SCOPE = "https://mail.example.com/rave/";
const source = readFileSync(path.resolve(__dirname, "../../public/sw.js"), "utf8");

/** A page of build `build` as Next exports it (the id in the inline data). */
const page = (build: string, body = "app") =>
  `<html><script src="/rave/_next/static/chunks/a.js"></script><script>self.__next_f.push([1,"{\\"b\\":\\"${build}\\"}"])</script>${body}</html>`;

function basic(body: string, type = "text/html") {
  const res = new Response(body, { headers: { "content-type": type } });
  Object.defineProperty(res, "type", { value: "basic" });
  return res;
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function worker(storage = new FakeCacheStorage()) {
  const listeners: Record<string, (e: unknown) => void> = {};
  const posted: unknown[] = [];
  const client = { postMessage: (m: unknown) => posted.push(m) };
  const self = {
    registration: { scope: SCOPE },
    location: new URL(SCOPE),
    addEventListener: (type: string, fn: (e: unknown) => void) => (listeners[type] = fn),
    skipWaiting: () => {},
    clients: { claim: async () => {}, matchAll: async () => [client] },
  };
  new Function("self", "caches", source)(self, storage);
  const kept: Promise<unknown>[] = [];
  /** Dispatch a fetch; the answer (undefined: left to the browser) and the kept-alive work. */
  const fetchEvent = (request: object) => {
    let responded: Promise<Response> | undefined;
    listeners.fetch({
      request,
      respondWith: (p: Promise<Response>) => (responded = p),
      waitUntil: (p: Promise<unknown>) => kept.push(p),
    });
    return responded;
  };
  const settled = () => Promise.all(kept);
  return { listeners, storage, posted, client, fetchEvent, settled };
}

const nav = (url: string) => ({ url, method: "GET", mode: "navigate", destination: "document" });

describe("the service worker's page cache", () => {
  it("never caches the onboarding page with its invitation token", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const { fetchEvent, storage } = worker();
    expect(fetchEvent(nav(`${SCOPE}onboarding?token=secret`))).toBeUndefined();
    expect(fetchMock).not.toHaveBeenCalled();
    expect(await storage.keys()).toEqual([]);
  });

  it("keeps ordinary pages, marked with their build", async () => {
    vi.stubGlobal("fetch", async () => basic(page("rave-a-1")));
    const { fetchEvent, storage, settled, posted } = worker();
    const res = await fetchEvent(nav(`${SCOPE}mail`));
    expect(await res!.text()).toContain("rave-a-1");
    await settled();
    const cached = await (await storage.open("rave-pages-v3")).match(`https://mail.example.com/rave/mail`);
    expect((cached as Response).headers.get("x-rave-build")).toBe("rave-a-1");
    expect(posted).toEqual([{ type: "rave-build", build: "rave-a-1" }]);
  });

  it("drops the old caches on activate", async () => {
    const storage = new FakeCacheStorage();
    for (const name of ["rave-static-v1", "rave-pages-v2", "rave-pages-v3", "rave-static-v2", "rave-meta-v1", "rave-share-v1"]) {
      await storage.open(name);
    }
    const { listeners } = worker(storage);
    let done: Promise<unknown> | undefined;
    listeners.activate({ waitUntil: (p: Promise<unknown>) => (done = p) });
    await done;
    expect((await storage.keys()).sort()).toEqual(["rave-meta-v1", "rave-pages-v3", "rave-share-v1", "rave-static-v2"]);
  });

  it("answers a slow network with the cached page of the current build", async () => {
    const w = worker();
    vi.stubGlobal("fetch", async () => basic(page("rave-a-1", "first")));
    await w.fetchEvent(nav(`${SCOPE}mail`));
    await w.settled();

    vi.useFakeTimers();
    vi.stubGlobal("fetch", () => new Promise(() => {}));
    const res = w.fetchEvent(nav(`${SCOPE}mail`))!;
    await vi.advanceTimersByTimeAsync(3000);
    expect(await (await res).text()).toContain("first");
  });

  it("never answers with a page of an older build while the network is only slow", async () => {
    const w = worker();
    vi.stubGlobal("fetch", async () => basic(page("rave-old-1", "old settings")));
    await w.fetchEvent(nav(`${SCOPE}settings`));
    await w.settled();
    // The server has a new build since (seen on another page).
    vi.stubGlobal("fetch", async () => basic(page("rave-new-2", "new mail")));
    await w.fetchEvent(nav(`${SCOPE}mail`));
    await w.settled();
    // The older build's page is gone, the new build announced.
    const pages = await w.storage.open("rave-pages-v3");
    expect([...pages.entries.keys()]).toEqual([`https://mail.example.com/rave/mail`]);
    expect(w.posted).toContainEqual({ type: "rave-build", build: "rave-new-2" });

    // Even if an older page is still there, a slow answer waits for the network.
    const stale = basic(page("rave-old-1", "old settings"));
    stale.headers.set("x-rave-build", "rave-old-1");
    await pages.put(`https://mail.example.com/rave/settings`, stale);
    vi.useFakeTimers();
    let answer!: (r: Response) => void;
    vi.stubGlobal("fetch", () => new Promise<Response>((r) => (answer = r)));
    const res = w.fetchEvent(nav(`${SCOPE}settings`))!;
    let done = false;
    void res.then(() => (done = true));
    await vi.advanceTimersByTimeAsync(5000);
    expect(done).toBe(false);
    answer(basic(page("rave-new-2", "new settings")));
    expect(await (await res).text()).toContain("new settings");
  });

  it("answers with any cached page when the network fails (offline)", async () => {
    const w = worker();
    vi.stubGlobal("fetch", async () => basic(page("rave-a-1", "kept")));
    await w.fetchEvent(nav(`${SCOPE}mail`));
    await w.settled();
    vi.stubGlobal("fetch", async () => {
      throw new TypeError("Failed to fetch");
    });
    expect(await (await w.fetchEvent(nav(`${SCOPE}mail`)))!.text()).toContain("kept");
  });

  it("tells a tab that asks which build the server sent last", async () => {
    const w = worker();
    vi.stubGlobal("fetch", async () => basic(page("rave-a-1")));
    await w.fetchEvent(nav(`${SCOPE}mail`));
    await w.settled();
    const replies: unknown[] = [];
    let done: Promise<unknown> | undefined;
    w.listeners.message({
      data: { type: "rave-build?" },
      source: { postMessage: (m: unknown) => replies.push(m) },
      waitUntil: (p: Promise<unknown>) => (done = p),
    });
    await done;
    expect(replies).toEqual([{ type: "rave-build", build: "rave-a-1" }]);
  });
});

describe("the service worker's build-file cache", () => {
  it("leaves worker scripts to the browser (their chunk list is in the address)", () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const { fetchEvent } = worker();
    const url = `${SCOPE}_next/static/chunks/turbopack-worker-x.js`;
    expect(fetchEvent({ url, method: "GET", mode: "same-origin", destination: "worker" })).toBeUndefined();
    expect(fetchEvent({ url: `${url}#params=%5B%5D`, method: "GET", mode: "same-origin", destination: "" })).toBeUndefined();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("keeps chunks, but never an HTML page answered for one", async () => {
    const { fetchEvent, storage } = worker();
    vi.stubGlobal("fetch", async () => basic("console.log(1)", "text/javascript"));
    await fetchEvent(new Request(`${SCOPE}_next/static/chunks/a.js`));
    vi.stubGlobal("fetch", async () => basic(page("rave-a-1")));
    await fetchEvent(new Request(`${SCOPE}_next/static/chunks/gone.js`));
    const keys = [...(await storage.open("rave-static-v2")).entries.keys()];
    expect(keys).toEqual([`${SCOPE}_next/static/chunks/a.js`]);
  });
});
