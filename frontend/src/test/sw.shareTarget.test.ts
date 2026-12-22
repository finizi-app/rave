// @vitest-environment node
/**
 * The service worker's share target (public/sw.js), run as the worker would
 * be: its script evaluated against a fake `self`, with Node's own Request,
 * Response, FormData and File and an in-memory Cache Storage.
 */
import { readFileSync } from "node:fs";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

afterEach(() => vi.unstubAllGlobals());
import { FakeCacheStorage } from "./fakeCaches";

const SCOPE = "https://mail.example.com/rave/";
const source = readFileSync(path.resolve(__dirname, "../../public/sw.js"), "utf8");

type FetchEvent = { request: Request; respondWith: (r: Promise<Response>) => void };
let storage: FakeCacheStorage;
let onFetch: (e: FetchEvent) => void;

beforeEach(() => {
  storage = new FakeCacheStorage();
  const listeners: Record<string, (e: unknown) => void> = {};
  const self = {
    registration: { scope: SCOPE },
    location: new URL(SCOPE),
    crypto: globalThis.crypto,
    clients: {},
    addEventListener: (type: string, fn: (e: unknown) => void) => (listeners[type] = fn),
    skipWaiting: () => {},
  };
  new Function("self", "caches", source)(self, storage);
  // Events get a waitUntil as in a browser (page fetches keep the worker alive).
  onFetch = (e) => (listeners.fetch as typeof onFetch)({ waitUntil: () => {}, ...e } as FetchEvent);
});

async function dispatch(request: Request): Promise<Response | undefined> {
  let response: Promise<Response> | undefined;
  onFetch({ request, respondWith: (r) => (response = r) });
  return response;
}

const shareCache = async () => (await storage.open("rave-share-v1")).entries;

function shareForm(fields: Record<string, string>, files: File[] = []) {
  const form = new FormData();
  for (const [k, v] of Object.entries(fields)) form.append(k, v);
  for (const f of files) form.append("files", f);
  return new Request(SCOPE + "share-target", { method: "POST", body: form });
}

async function metaOf(res: Response) {
  const loc = res.headers.get("Location")!;
  const id = new URL(loc).searchParams.get("share")!;
  const meta = await (await storage.open("rave-share-v1")).match(`${SCOPE}__share/${id}/meta`);
  return { loc, id, meta: meta ? await (meta as Response).json() : null };
}

describe("the service worker's share target", () => {
  it("keeps the title, text, link and files and opens the app at mail?share=<id>", async () => {
    const res = await dispatch(
      shareForm({ title: "Trip", text: "See attached", url: "https://example.com/t" }, [
        new File(["jpegdata"], "a.jpg", { type: "image/jpeg" }),
        new File(["%PDF"], "b.pdf", { type: "application/pdf" }),
      ]),
    );
    expect(res!.status).toBe(303);
    const { loc, id, meta } = await metaOf(res!);
    expect(loc).toBe(`${SCOPE}mail?share=${id}`);
    expect(meta).toMatchObject({
      title: "Trip",
      text: "See attached",
      url: "https://example.com/t",
      files: [
        { name: "a.jpg", type: "image/jpeg", size: 8 },
        { name: "b.pdf", type: "application/pdf", size: 4 },
      ],
      rejected: [],
    });
    const file0 = (await (await storage.open("rave-share-v1")).match(`${SCOPE}__share/${id}/file/0`)) as Response;
    expect(await file0.text()).toBe("jpegdata");
    expect(file0.headers.get("Content-Type")).toBe("image/jpeg");
  });

  it("leaves out files of other types, too large, or too many", async () => {
    const big = new File([new Uint8Array(25 * 1024 * 1024 + 1)], "big.png", { type: "image/png" });
    const many = Array.from({ length: 11 }, (_, i) => new File(["x"], `n${i}.txt`, { type: "text/plain" }));
    const res = await dispatch(
      shareForm({}, [new File(["MZ"], "tool.exe", { type: "application/x-msdownload" }), big, ...many]),
    );
    const { meta } = await metaOf(res!);
    expect(meta.files).toHaveLength(10);
    expect(meta.rejected).toEqual([
      { name: "tool.exe", reason: "type" },
      { name: "big.png", reason: "size" },
      { name: "n10.txt", reason: "count" },
    ]);
  });

  it("takes a file without a type by its name", async () => {
    const res = await dispatch(shareForm({}, [new File(["x"], "notes.pdf", { type: "" })]));
    const { meta } = await metaOf(res!);
    expect(meta.files).toEqual([{ name: "notes.pdf", type: "application/octet-stream", size: 1 }]);
  });

  it("takes a GET share from the query", async () => {
    const res = await dispatch(new Request(SCOPE + "share-target?title=Hi&text=t&url=https%3A%2F%2Fexample.com"));
    const { meta } = await metaOf(res!);
    expect(meta).toMatchObject({ title: "Hi", text: "t", url: "https://example.com", files: [] });
  });

  it("deletes shares that were never picked up", async () => {
    const cache = await storage.open("rave-share-v1");
    const old = `${SCOPE}__share/old/`;
    await cache.put(old + "meta", new Response(JSON.stringify({ at: Date.now() - 31 * 60_000 })));
    await cache.put(old + "file/0", new Response("x"));
    await dispatch(shareForm({ text: "new" }));
    const urls = [...(await shareCache()).keys()];
    expect(urls.some((u) => u.startsWith(old))).toBe(false);
    expect(urls).toHaveLength(1);
  });

  it("an unreadable form opens the app with share=failed", async () => {
    const res = await dispatch(
      new Request(SCOPE + "share-target", { method: "POST", headers: { "Content-Type": "multipart/form-data; boundary=x" }, body: "junk" }),
    );
    expect(res!.headers.get("Location")).toBe(`${SCOPE}mail?share=failed`);
  });

  it("leaves other POSTs to the network", async () => {
    expect(await dispatch(new Request(SCOPE + "api/drafts/x", { method: "POST", body: "{}" }))).toBeUndefined();
  });
});

describe("the service worker's page handling", () => {
  // Node's Request cannot be built with mode "navigate"; the worker only reads these fields.
  const navigation = (url: string) => ({ url, method: "GET", mode: "navigate" }) as unknown as Request;

  it("leaves API navigations (an attachment opened in a frame) to the network", async () => {
    expect(await dispatch(navigation(SCOPE + "api/messages/f/1/attachments/0?account_id=a"))).toBeUndefined();
  });

  it("leaves WebDAV and well-known navigations out of the page cache", async () => {
    for (const path of ["dav/files/notes.txt", ".well-known/autoconfig/mail/config-v1.1.xml"]) {
      expect(await dispatch(navigation(SCOPE + path))).toBeUndefined();
    }
  });

  it("still serves app page navigations", async () => {
    vi.stubGlobal("fetch", async () => new Response("<html></html>"));
    let taken = false;
    onFetch({ request: navigation(SCOPE + "mail"), respondWith: () => (taken = true) });
    expect(taken).toBe(true);
  });

  it("caches pages by pathname, never with query strings", async () => {
    const makeRes = () => {
      const res = new Response("<html>shell</html>");
      Object.defineProperty(res, "type", { value: "basic" });
      return res;
    };
    vi.stubGlobal("fetch", async () => makeRes());
    let response: Promise<Response> | undefined;
    onFetch({
      request: navigation(SCOPE + "mail?share=inline&token=secret"),
      respondWith: (r) => (response = r),
    });
    expect((await response!).ok).toBe(true);
    const cache = await storage.open("rave-pages-v3");
    expect([...cache.entries.keys()]).toEqual([SCOPE + "mail"]);

    // Offline, a different query still gets the cached page (no token kept).
    vi.stubGlobal("fetch", async () => {
      throw new Error("offline");
    });
    let offline: Promise<Response> | undefined;
    onFetch({ request: navigation(SCOPE + "mail?share=another"), respondWith: (r) => (offline = r) });
    expect(await (await offline!).text()).toContain("shell");
  });
});
