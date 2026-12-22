import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { apiPost, pushEndpointHeader, unsubscribeThisBrowser, routerPush, queryClear, setAccounts, toastError } = vi.hoisted(() => ({
  apiPost: vi.fn(),
  pushEndpointHeader: vi.fn(async () => ({})),
  unsubscribeThisBrowser: vi.fn(async () => {}),
  routerPush: vi.fn(),
  queryClear: vi.fn(),
  setAccounts: vi.fn(),
  toastError: vi.fn(),
}));

vi.mock("sonner", () => ({ toast: { error: toastError } }));
vi.mock("@/lib/i18n", () => ({ translate: () => (key: string) => key }));

vi.mock("@/lib/api", () => ({ apiPost }));
vi.mock("@/lib/pushSignOut", () => ({ pushEndpointHeader, unsubscribeThisBrowser }));
vi.mock("next/navigation", () => ({ useRouter: () => ({ push: routerPush }) }));
vi.mock("@tanstack/react-query", () => ({ useQueryClient: () => ({ clear: queryClear }) }));
vi.mock("@/stores/useAuthStore", () => ({
  useAuthStore: (selector: (s: { setAccounts: typeof setAccounts }) => unknown) => selector({ setAccounts }),
}));

import { useSignOut } from "../useSignOut";

beforeEach(() => {
  apiPost.mockReset();
  pushEndpointHeader.mockClear();
  unsubscribeThisBrowser.mockClear();
  routerPush.mockClear();
  queryClear.mockClear();
  setAccounts.mockClear();
  toastError.mockClear();
});

describe("useSignOut", () => {
  it("clears local state and caches even when the logout request fails", async () => {
    apiPost.mockRejectedValueOnce(new Error("network down"));
    const { result } = renderHook(() => useSignOut());
    await act(async () => {
      await result.current.signOut();
    });
    expect(unsubscribeThisBrowser).toHaveBeenCalled();
    expect(setAccounts).toHaveBeenCalledWith([]);
    expect(queryClear).toHaveBeenCalled();
    expect(routerPush).toHaveBeenCalledWith("/?signed_out=1");
    expect(toastError).toHaveBeenCalledWith("signOutServerUnreachable");
  });
});
