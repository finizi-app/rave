import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/useAuthStore";
import type { AdminUser } from "@/types/admin";
import { answerConfirm } from "@/test/confirm";
import { SharedMailboxes } from "../SharedMailboxes";

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

const ANNA = { id: "acc-1", email: "anna@example.com", imapHost: "imap", smtpHost: "smtp", isAdmin: true };
const user = (login: string, patch: Partial<AdminUser> = {}): AdminUser => ({
  login, isAdmin: false, disabled: false, disabledAt: null, createdAt: null, createdBy: null,
  lastLoginAt: null, mustChangePassword: false, dataBytes: null, twoStep: null, ...patch,
});
const USERS = [user("anna@example.com", { isAdmin: true }), user("bob@example.com"), user("carol@example.com"), user("dave@example.com", { disabled: true })];

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const TEAM = {
  id: 3, login: "team@example.com", name: "Team", createdAt: 1700000000, createdBy: "anna@example.com",
  members: [{ login: "bob@example.com", role: "read", pendingRemoval: false }],
};

function stubServer(list: unknown) {
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input).replace(/^.*\/api/, "");
    const method = init?.method ?? "GET";
    if (path === "/admin/shared-mailboxes" && method === "GET") return json(200, list);
    if (path.startsWith("/admin/shared-mailbox-accounts/fetch-accounts")) return json(200, { accounts: [], lmtp: true, allow_plain: false, oauth: [] });
    if (path.startsWith("/admin/shared-mailboxes/3/members/")) return json(200, { status: "ok" });
    if (path === "/admin/shared-mailboxes/3/activity") {
      return json(200, { entries: [{ id: 1, at: 1700000000, source: "member", source_name: "bob@example.com", kind: "send", summary: "Hello" }] });
    }
    return json(404, { error: { code: "NOT_FOUND", message: path, status: 404 } });
  });
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

const callsTo = (fetchMock: ReturnType<typeof vi.fn>, method: string, suffix: string) =>
  fetchMock.mock.calls.filter(([input, init]) => String(input).includes(`/api${suffix}`) && (init?.method ?? "GET") === method);

function renderSection() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <SharedMailboxes users={USERS} graceDays={30} />
    </QueryClientProvider>,
  );
}

describe("Administration: shared mailboxes", () => {
  beforeEach(() => useAuthStore.setState({ accounts: [ANNA], activeAccountId: ANNA.id }));
  afterEach(() => vi.unstubAllGlobals());

  it("says why there are none without Rave's own mail server, and offers no New button", async () => {
    stubServer({ available: false, mailboxes: [], maxMembers: 20 });
    renderSection();
    expect(await screen.findByText(/need Rave's own mail server/)).toBeDefined();
    expect(screen.queryByRole("button", { name: "New shared mailbox" })).toBeNull();
  });

  it("lists a mailbox with its members and offers only active users who are not members yet", async () => {
    stubServer({ available: true, mailboxes: [TEAM], maxMembers: 20 });
    renderSection();
    const card = (await screen.findByText("team@example.com")).closest("[data-testid=shared-mailbox]")!.parentElement!;
    expect(within(card).getByText("1 of 20")).toBeDefined();
    expect((within(card).getByLabelText("Role of bob@example.com") as HTMLSelectElement).value).toBe("read");
    const options = within(within(card).getByLabelText("User to add")).getAllByRole("option").map((o) => o.textContent);
    expect(options).toEqual(["Choose a user", "anna@example.com", "carol@example.com"]);
  });

  it("adds a member with a role, changes a role and removes a member after asking", async () => {
    const fetchMock = stubServer({ available: true, mailboxes: [TEAM], maxMembers: 20 });
    renderSection();
    await screen.findByText("team@example.com");

    fireEvent.change(screen.getByLabelText("User to add"), { target: { value: "carol@example.com" } });
    fireEvent.change(screen.getByLabelText("Role"), { target: { value: "send" } });
    fireEvent.click(screen.getByRole("button", { name: "Add member" }));
    await waitFor(() => expect(callsTo(fetchMock, "PUT", "/admin/shared-mailboxes/3/members/carol%40example.com")).toHaveLength(1));
    const add = callsTo(fetchMock, "PUT", "/admin/shared-mailboxes/3/members/carol%40example.com")[0];
    expect(JSON.parse(String(add[1]?.body))).toEqual({ role: "send" });

    fireEvent.change(screen.getByLabelText("Role of bob@example.com"), { target: { value: "send" } });
    await waitFor(() => expect(callsTo(fetchMock, "PUT", "/admin/shared-mailboxes/3/members/bob%40example.com")).toHaveLength(1));

    fireEvent.click(screen.getByRole("button", { name: "Remove bob@example.com" }));
    expect(await answerConfirm("Remove")).toContain("bob@example.com");
    await waitFor(() => expect(callsTo(fetchMock, "DELETE", "/admin/shared-mailboxes/3/members/bob%40example.com")).toHaveLength(1));
  });

  it("shows who sent what in the activity", async () => {
    stubServer({ available: true, mailboxes: [TEAM], maxMembers: 20 });
    renderSection();
    fireEvent.click(await screen.findByRole("button", { name: "Activity" }));
    expect(await screen.findByText("bob@example.com sent “Hello”")).toBeDefined();
  });
});
