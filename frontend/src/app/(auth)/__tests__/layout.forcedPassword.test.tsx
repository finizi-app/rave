import { fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { apiGet } from "@/lib/api";
import { useAuthStore } from "@/stores/useAuthStore";
import AuthLayout from "../layout";

vi.mock("next/navigation", () => ({ useRouter: () => ({ replace: vi.fn(), push: vi.fn() }), useSearchParams: () => new URLSearchParams(window.location.search) }));
vi.mock("@/components/shared/LazyPanels", () => ({ ComposeDialog: () => null }));
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

const CAROL = { id: "acc-c", email: "carol@example.com", imapHost: "imap", smtpHost: "smtp" };

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

function stubServer() {
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input).replace(/^.*\/api/, "");
    if (path === "/auth/accounts") return json(200, { accounts: [CAROL] });
    if (path === "/health") return json(200, { status: "ok", capabilities: [] });
    if (path === "/auth/password" && init?.method === "POST") {
      return json(200, { status: "changed", verified: true, passkeysRemoved: 0, otherSessionsSignedOut: 0 });
    }
    return json(403, { error: { code: "PASSWORD_CHANGE_REQUIRED", message: "Choose a new password first", status: 403 } });
  });
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

function renderLayout() {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <AuthLayout>
        <div>Mail app</div>
      </AuthLayout>
    </QueryClientProvider>,
  );
}

describe("forced password change", () => {
  beforeEach(() => {
    useAuthStore.setState({ accounts: [CAROL], activeAccountId: CAROL.id });
  });
  afterEach(() => vi.unstubAllGlobals());

  it("a PASSWORD_CHANGE_REQUIRED answer replaces the app with the new-password screen until it is changed", async () => {
    const fetchMock = stubServer();
    renderLayout();
    expect(screen.getByText("Mail app")).toBeDefined();

    // Any API call answered PASSWORD_CHANGE_REQUIRED.
    await expect(apiGet("/folders")).rejects.toThrow("Choose a new password first");
    expect(await screen.findByRole("heading", { name: "Choose a new password" })).toBeDefined();
    expect(screen.queryByText("Mail app")).toBeNull();

    fireEvent.change(screen.getByLabelText("Password you signed in with"), { target: { value: "one-time" } });
    fireEvent.change(screen.getByLabelText("New password"), { target: { value: "carols-own" } });
    fireEvent.change(screen.getByLabelText("Confirm new password"), { target: { value: "carols-own" } });
    fireEvent.click(screen.getByRole("button", { name: "Save password" }));

    expect(await screen.findByText("Mail app")).toBeDefined();
    const change = fetchMock.mock.calls.find(([i]) => String(i).endsWith("/api/auth/password"));
    expect(JSON.parse(String(change?.[1]?.body))).toEqual({ current_password: "one-time", new_password: "carols-own" });
    expect(useAuthStore.getState().accounts[0].mustChangePassword).toBe(false);
  });

  it("shows the screen right away when the account list says so", () => {
    stubServer();
    useAuthStore.setState({ accounts: [{ ...CAROL, mustChangePassword: true }], activeAccountId: CAROL.id });
    renderLayout();
    expect(screen.getByRole("heading", { name: "Choose a new password" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Sign out" })).toBeDefined();
    expect(screen.queryByText("Mail app")).toBeNull();
  });
});
