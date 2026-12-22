import { describe, it, expect, vi, beforeEach } from "vitest";
import type { ReactNode } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useAuthStore } from "@/stores/useAuthStore";
import { useUiStore } from "@/stores/useUiStore";
import { useSettingsTarget } from "@/lib/settingsTarget";
import { signInFailures, type FetchAccount } from "@/hooks/useFetchAccounts";
import { FetchSignInWarning } from "../FetchSignInWarning";

const state = vi.hoisted(() => ({ accounts: [] as unknown[] }));

vi.mock("@/hooks/usePgp", async (orig) => ({
  ...(await orig<typeof import("@/hooks/usePgp")>()),
  useServerCapability: () => true,
}));
vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  apiGet: async (path: string) => (path.startsWith("/fetch-accounts") ? { accounts: state.accounts } : {}),
}));

function account(over: Partial<FetchAccount>): FetchAccount {
  return {
    id: 1,
    name: "Work",
    host: "imap.example.com",
    port: 993,
    security: "tls",
    username: "alex@example.com",
    auth: "google",
    fetch_spam: false,
    enabled: true,
    apply_filters: true,
    cleanup_days: null,
    backfill_pending: false,
    last_ok_at: 100,
    last_error: null,
    last_error_code: null,
    last_error_at: null,
    last_cleanup_at: null,
    last_cleanup_moved: null,
    fetched_today: 0,
    not_delivered: 0,
    last_not_delivered: null,
    ...over,
  } as FetchAccount;
}

function wrapper() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return function Wrapper({ children }: { children: ReactNode }) {
    return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
  };
}

describe("signInFailures (#145)", () => {
  it("takes enabled accounts whose sign-in failed after the last fetch that worked", () => {
    const failed = account({ id: 1, last_error_code: "FETCH_AUTH_FAILED", last_error_at: 200 });
    const password = account({ id: 2, last_error_code: "FETCH_PASSWORD_REQUIRED", last_error_at: 200 });
    const recovered = account({ id: 3, last_error_code: "FETCH_AUTH_FAILED", last_error_at: 50 });
    const off = account({ id: 4, enabled: false, last_error_code: "FETCH_AUTH_FAILED", last_error_at: 200 });
    const other = account({ id: 5, last_error_code: "FETCH_PROTOCOL", last_error_at: 200 });
    const never = account({ id: 6, last_ok_at: null, last_error_code: "FETCH_AUTH_FAILED", last_error_at: 10 });
    expect(signInFailures([failed, password, recovered, off, other, never]).map((a) => a.id)).toEqual([1, 2, 6]);
  });
});

describe("FetchSignInWarning (#145)", () => {
  beforeEach(() => {
    useAuthStore.setState({ activeAccountId: "acc-1" } as never);
    useUiStore.getState().setViewMode("mail");
  });

  it("names each account whose sign-in failed and opens its card in Settings", async () => {
    state.accounts = [
      account({ id: 7, username: "alex@gmail.example", last_error_code: "FETCH_AUTH_FAILED", last_error_at: 200 }),
      account({ id: 8, username: "ok@example.com" }),
    ];
    render(<FetchSignInWarning />, { wrapper: wrapper() });
    const warning = await screen.findByTestId("fetch-signin-warning");
    expect(warning.textContent).toContain("alex@gmail.example");
    expect(warning.textContent).not.toContain("ok@example.com");
    fireEvent.click(screen.getByRole("button", { name: "Fix sign-in" }));
    expect(useUiStore.getState()).toMatchObject({ viewMode: "settings", settingsTab: "accounts" });
    expect(useSettingsTarget.getState().id).toBe("account-card-mail-7");
  });

  it("shows nothing while every account fetches", async () => {
    state.accounts = [account({ id: 9 })];
    const { container } = render(<FetchSignInWarning />, { wrapper: wrapper() });
    await new Promise((r) => setTimeout(r, 20));
    expect(container.textContent).toBe("");
  });
});
