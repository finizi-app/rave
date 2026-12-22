import { renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { isOtherBuild } from "../useAppUpdate";

const page = (id: string) => `<script src="/_next/static/chunks/a.js"></script><script>self.__next_f.push([1,"{\\"b\\":\\"${id}\\"}"])</script>`;

describe("isOtherBuild", () => {
  it("is false for the page of the running build, whatever chunks the tab loaded since", () => {
    expect(isOtherBuild(page("rave-abc"), "rave-abc")).toBe(false);
  });
  it("is true for a page from a newer build", () => {
    expect(isOtherBuild(page("rave-def"), "rave-abc")).toBe(true);
  });
  it("ignores pages that are not the app (an error page from a proxy)", () => {
    expect(isOtherBuild("<html>502 Bad Gateway</html>", "rave-abc")).toBe(false);
  });
});

describe("useAppUpdate", () => {
  it("checks again when the window gets focus, at most every 30 seconds", async () => {
    vi.resetModules();
    vi.stubEnv("NEXT_PUBLIC_BUILD_ID", "rave-abc");
    vi.useFakeTimers();
    const fetchMock = vi.fn(async () => new Response(page("rave-abc")));
    vi.stubGlobal("fetch", fetchMock);
    const { useAppUpdate } = await import("../useAppUpdate");
    const { unmount } = renderHook(() => useAppUpdate());
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(30_000);
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    unmount();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.unstubAllEnvs();
  });
});
