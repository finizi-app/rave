import { afterEach, describe, it, expect, vi, beforeEach } from "vitest";
import type { ReactNode } from "react";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useAuthStore } from "@/stores/useAuthStore";
import { notDelivered, stalledAccounts, STALLED_AFTER_SECONDS, type FetchAccount } from "@/hooks/useFetchAccounts";
import { mailboxDown, MAILBOX_DOWN_AFTER_SECONDS } from "@/hooks/useStatus";
import { MailWarnings } from "../MailWarnings";

const state = vi.hoisted(() => ({ accounts: [] as unknown[], connection: { idle: "connected", since: 1, error: null, failing_since: null } as unknown }));

vi.mock("@/hooks/usePgp", async (orig) => ({
  ...(await orig<typeof import("@/hooks/usePgp")>()),
  useServerCapability: () => true,
}));
vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  apiGet: async (path: string) =>
    path.startsWith("/fetch-accounts") ? { accounts: state.accounts } : path === "/status/connection" ? state.connection : {},
}));

const NOW = 2_000_000_000;

function account(over: Partial<FetchAccount>): FetchAccount {
  return {
    id: 1,
    name: "Work",
    host: "imap.example.com",
    port: 993,
    security: "tls",
    username: "alex@example.com",
    auth: "password",
    fetch_spam: false,
    enabled: true,
    apply_filters: true,
    cleanup_days: null,
    backfill_pending: false,
    last_ok_at: NOW - 60,
    last_error: null,
    last_error_code: null,
    last_error_at: null,
    last_cleanup_at: null,
    last_cleanup_moved: null,
    fetched_today: 0,
    not_delivered: 0,
    last_not_delivered: null,
    last_not_delivered_at: null,
    ...over,
  } as FetchAccount;
}

function wrapper() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return function Wrapper({ children }: { children: ReactNode }) {
    return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
  };
}

describe("which problems the mail view warns about", () => {
  it("takes accounts failing for hours for another reason than their sign-in", () => {
    const old = NOW - STALLED_AFTER_SECONDS - 60;
    const stalled = account({ id: 1, last_ok_at: old, last_error: "connection refused", last_error_code: "FETCH_CONNECT", last_error_at: NOW - 30 });
    const recent = account({ id: 2, last_ok_at: NOW - 600, last_error: "timeout", last_error_at: NOW - 30 });
    const signIn = account({ id: 3, last_ok_at: old, last_error: "auth", last_error_code: "FETCH_AUTH_FAILED", last_error_at: NOW - 30 });
    const recovered = account({ id: 4, last_ok_at: NOW - 30, last_error: "timeout", last_error_at: old });
    const never = account({ id: 5, last_ok_at: null, last_error: "bad certificate", last_error_at: NOW - 30 });
    const off = account({ id: 6, enabled: false, last_ok_at: old, last_error: "x", last_error_at: NOW - 30 });
    expect(stalledAccounts([stalled, recent, signIn, recovered, never, off], NOW).map((a) => a.id)).toEqual([1, 5]);
  });

  it("takes mail not delivered since it was dismissed, in the last two weeks", () => {
    const fresh = account({ id: 1, not_delivered: 2, last_not_delivered_at: NOW - 3600 });
    const dismissed = account({ id: 2, not_delivered: 2, last_not_delivered_at: NOW - 3600 });
    const old = account({ id: 3, not_delivered: 9, last_not_delivered_at: NOW - 30 * 86400 });
    const none = account({ id: 4 });
    expect(notDelivered([fresh, dismissed, old, none], { "2": NOW - 60 }, NOW).map((a) => a.id)).toEqual([1]);
  });

  it("calls the mail connection down after minutes of failing", () => {
    const failing = (since: number) => ({ idle: "error" as const, since: NOW, error: "x", failing_since: since });
    expect(mailboxDown(failing(NOW - MAILBOX_DOWN_AFTER_SECONDS - 1), NOW)).toBe(true);
    expect(mailboxDown(failing(NOW - 30), NOW)).toBe(false);
    expect(mailboxDown({ idle: "connected", since: NOW, error: null, failing_since: null }, NOW)).toBe(false);
  });
});

describe("MailWarnings", () => {
  beforeEach(() => {
    useAuthStore.setState({ activeAccountId: "alex" } as never);
    localStorage.clear();
    vi.spyOn(Date, "now").mockReturnValue(NOW * 1000);
  });
  afterEach(() => vi.restoreAllMocks());

  it("shows a stalled account, undelivered mail (until dismissed) and a lost mail connection", async () => {
    state.accounts = [
      account({ id: 1, username: "old@example.com", last_ok_at: NOW - 7 * 3600, last_error: "connection refused", last_error_at: NOW - 30 }),
      account({ id: 2, username: "full@example.com", not_delivered: 1, last_not_delivered: "Quota exceeded", last_not_delivered_at: NOW - 600 }),
    ];
    state.connection = { idle: "error", since: NOW - 10, error: "connection reset", failing_since: NOW - 900 };
    render(<MailWarnings />, { wrapper: wrapper() });
    expect((await screen.findByTestId("fetch-stalled-warning")).textContent).toContain("old@example.com");
    expect(screen.getByTestId("not-delivered-warning").textContent).toContain("full@example.com");
    expect(await screen.findByTestId("mailbox-down-warning")).toBeTruthy();
    fireEvent.click(screen.getByTestId("not-delivered-dismiss"));
    await waitFor(() => expect(screen.queryByTestId("not-delivered-warning")).toBeNull());
    expect(JSON.parse(localStorage.getItem("rave:mail-warnings:not-delivered:alex") ?? "{}")["2"]).toBe(NOW);
  });

  it("keeps a dismissed warning away when the server clock is ahead", async () => {
    state.accounts = [account({ id: 2, username: "full@example.com", not_delivered: 1, last_not_delivered_at: NOW + 120 })];
    state.connection = { idle: "connected", since: NOW - 10, error: null, failing_since: null };
    render(<MailWarnings />, { wrapper: wrapper() });
    fireEvent.click(await screen.findByTestId("not-delivered-dismiss"));
    await waitFor(() => expect(screen.queryByTestId("not-delivered-warning")).toBeNull());
    expect(JSON.parse(localStorage.getItem("rave:mail-warnings:not-delivered:alex") ?? "{}")["2"]).toBe(NOW + 120);
  });

  it("shows nothing when all is well", async () => {
    state.accounts = [account({ id: 1 })];
    state.connection = { idle: "connected", since: NOW - 10, error: null, failing_since: null };
    const { container } = render(<MailWarnings />, { wrapper: wrapper() });
    await new Promise((r) => setTimeout(r, 20));
    expect(container.textContent).toBe("");
  });
});
