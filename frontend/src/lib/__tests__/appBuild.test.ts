import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const toastMock = vi.hoisted(() => vi.fn());
vi.mock("sonner", () => ({ toast: toastMock }));

import { useComposeStore } from "@/stores/useComposeStore";
import { buildIdOf, handleAssetLoadFailure, isAssetLoadError, switchToBuild } from "../appBuild";

const page = (id: string) => `<script src="/_next/static/chunks/a.js"></script><script>self.__next_f.push([1,"{\\"b\\":\\"${id}\\"}"])</script>`;

let reload: ReturnType<typeof vi.fn>;
beforeEach(() => {
  sessionStorage.clear();
  toastMock.mockClear();
  reload = vi.fn();
  vi.spyOn(window, "location", "get").mockReturnValue({ ...window.location, reload, pathname: "/mail" } as Location);
  useComposeStore.setState({ isOpen: false });
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  useComposeStore.setState({ isOpen: false });
});

describe("buildIdOf", () => {
  it("reads the build id from an exported page", () => {
    expect(buildIdOf(page("rave-mxx6z3eb-x4sfh7"))).toBe("rave-mxx6z3eb-x4sfh7");
  });
  it("is null for a page that is not the app", () => {
    expect(buildIdOf("<html>502 Bad Gateway</html>")).toBeNull();
  });
});

describe("isAssetLoadError", () => {
  it("knows the ways a build file fails to load", () => {
    const chunk = Object.assign(new Error("Failed to load chunk /_next/static/chunks/x.js from module 1"), { name: "ChunkLoadError" });
    expect(isAssetLoadError(chunk)).toBe(true);
    expect(isAssetLoadError(new TypeError("Failed to fetch dynamically imported module: https://x/_next/static/chunks/a.js"))).toBe(true);
    expect(
      isAssetLoadError(
        "Uncaught NetworkError: Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at 'https://mail.example.com/_next/static/chunks/turbopack-x.js' failed to load.",
      ),
    ).toBe(true);
    expect(isAssetLoadError(new Error("Request failed: 500"))).toBe(false);
    expect(isAssetLoadError(undefined)).toBe(false);
  });
});

describe("switchToBuild", () => {
  it("does nothing for the running build", () => {
    expect(switchToBuild("rave-a-1", "rave-a-1")).toBe("none");
    expect(switchToBuild(null, "rave-a-1")).toBe("none");
    expect(reload).not.toHaveBeenCalled();
  });

  it("reloads once into a new build, then only offers", () => {
    expect(switchToBuild("rave-b-2", "rave-a-1")).toBe("reload");
    expect(reload).toHaveBeenCalledTimes(1);
    // Still the old page after the reload (a cache somewhere): no loop.
    expect(switchToBuild("rave-b-2", "rave-a-1")).toBe("offer");
    expect(reload).toHaveBeenCalledTimes(1);
    expect(toastMock).toHaveBeenCalledTimes(1);
    // A later build reloads again.
    expect(switchToBuild("rave-c-3", "rave-a-1")).toBe("reload");
  });

  it("offers a reload instead while a message is being written", () => {
    useComposeStore.setState({ isOpen: true });
    expect(switchToBuild("rave-b-2", "rave-a-1")).toBe("offer");
    expect(reload).not.toHaveBeenCalled();
    const [, opts] = toastMock.mock.calls[0];
    opts.action.onClick();
    expect(reload).toHaveBeenCalledTimes(1);
  });
});

describe("handleAssetLoadFailure", () => {
  it("reloads when the server has another build", async () => {
    vi.resetModules();
    vi.stubEnv("NEXT_PUBLIC_BUILD_ID", "rave-a-1");
    const fetchMock = vi.fn(async () => new Response(page("rave-b-2")));
    vi.stubGlobal("fetch", fetchMock);
    const mod = await import("../appBuild");
    const { useComposeStore: store } = await import("@/stores/useComposeStore");
    store.setState({ isOpen: false });
    // Two failures at once share one check.
    const [a, b] = await Promise.all([mod.handleAssetLoadFailure(), mod.handleAssetLoadFailure()]);
    expect(a && b).toBe(true);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith("/mail", { cache: "no-store" });
    expect(reload).toHaveBeenCalledTimes(1);
    vi.unstubAllEnvs();
  });

  it("leaves a failure alone when the server has the running build", async () => {
    vi.resetModules();
    vi.stubEnv("NEXT_PUBLIC_BUILD_ID", "rave-a-1");
    vi.stubGlobal("fetch", vi.fn(async () => new Response(page("rave-a-1"))));
    const mod = await import("../appBuild");
    expect(await mod.handleAssetLoadFailure()).toBe(false);
    expect(reload).not.toHaveBeenCalled();
    vi.unstubAllEnvs();
  });

  it("does nothing without a build id (development)", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    expect(await handleAssetLoadFailure()).toBe(false);
    expect(fetchMock).not.toHaveBeenCalled();
  });
});
