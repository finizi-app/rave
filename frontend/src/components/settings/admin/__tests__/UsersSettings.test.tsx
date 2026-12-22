import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/useAuthStore";
import { useUiStore } from "@/stores/useUiStore";
import { UsersSettings } from "../UsersSettings";
import { answerConfirm } from "@/test/confirm";

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn(), warning: vi.fn() } }));

const ANNA = { id: "acc-1", email: "anna@example.com", imapHost: "imap", smtpHost: "smtp", isAdmin: true };
const OTP = "abcd-efgh-jkmn-pqrs-tuvw-xyz2";

/** The row's actions are in its ⋯ menu: open it and return the menu. */
function openActions(row: HTMLElement): HTMLElement {
  fireEvent.click(within(row).getByTestId("user-actions"));
  return screen.getByTestId("user-actions-menu");
}
const rowOf = (login: string) => screen.getAllByRole("row").find((r) => within(r).queryByText(login, { selector: "div" }))!;
const actionNames = (row: HTMLElement) => {
  if (!within(row).queryByTestId("user-actions")) return [];
  const names = within(openActions(row)).getAllByRole("menuitem").map((i) => i.textContent);
  fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
  return names;
};

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const reauthRequired = () =>
  json(401, { error: { code: "REAUTH_REQUIRED", message: "Enter your password again to continue", status: 401 } });

const USERS = [
  { login: "anna@example.com", isAdmin: true, disabled: false, disabledAt: null, createdAt: null, createdBy: null, lastLoginAt: 1700000000, mustChangePassword: false, dataBytes: 2048, twoStep: false },
  { login: "carol@example.com", isAdmin: false, disabled: false, disabledAt: null, createdAt: 1700000000, createdBy: "anna@example.com", lastLoginAt: null, mustChangePassword: true, dataBytes: null, twoStep: null },
];

const INVITE_PROVIDERS = [
  { id: "idp", displayName: "Example IdP" },
  { id: "other", displayName: "Other IdP" },
];

/** A server whose admin routes want a re-authentication until /admin/reauth got the password. */
function stubServer({
  reauthed,
  twoStepRequired = false,
  files = false,
  invitations = [] as unknown[],
  ssoOnly = false,
  inviteAvailable = true,
  inviteProviders = INVITE_PROVIDERS,
  invitePending = false,
  keepUsedUser = false,
  extraUsers = [] as Record<string, unknown>[],
}: {
  reauthed: boolean;
  twoStepRequired?: boolean;
  files?: boolean;
  invitations?: unknown[];
  ssoOnly?: boolean;
  inviteAvailable?: boolean;
  inviteProviders?: { id: string; displayName: string }[];
  invitePending?: boolean;
  keepUsedUser?: boolean;
  extraUsers?: Record<string, unknown>[];
}) {
  const state = { reauthed };
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input).replace(/^.*\/api/, "");
    const method = init?.method ?? "GET";
    if (path === "/auth/accounts") return json(200, { accounts: [ANNA] });
    if (path === "/mfa/status") return json(200, { totp_enabled: false, passkey_count: 0, passkey_only: false });
    if (twoStepRequired && path.startsWith("/admin/")) {
      return json(403, { error: { code: "ADMIN_2FA_REQUIRED", message: "Administrators must turn on two-step verification first", status: 403 } });
    }
    if (path === "/admin/reauth" && method === "POST") {
      if (JSON.parse(String(init?.body)).password !== "anna-secret") {
        return json(403, { error: { code: "INVALID_CURRENT_PASSWORD", message: "wrong", status: 403 } });
      }
      state.reauthed = true;
      return json(200, { status: "ok" });
    }
    if (!state.reauthed) return reauthRequired();
    if (path === "/admin/users" && method === "GET") {
      const users = [{ ...USERS[0], invitePending: false }, { ...USERS[1], invitePending }, ...extraUsers];
      if (!files) return json(200, { users, ssoOnly, inviteAvailable, inviteProviders });
      return json(200, {
        users: [{ ...users[0], filesBytes: 3 * 1024 * 1024, filesQuotaMb: null }, { ...users[1], filesBytes: 0, filesQuotaMb: 100 }],
        filesEnabled: true,
        filesQuotaMb: 5120,
        ssoOnly,
        inviteAvailable,
        inviteProviders,
      });
    }
    if (path.endsWith("/files-quota") && method === "PUT") return json(200, { quotaMb: JSON.parse(String(init?.body)).quotaMb });
    if (path.startsWith("/admin/log")) return json(200, { entries: [{ id: 1, at: 1700000000, admin: "anna@example.com", action: "add_user", target: "carol@example.com", detail: null }] });
    if (path === "/admin/users" && method === "POST") return json(201, { login: JSON.parse(String(init?.body)).login, password: OTP });
    if (path === "/admin/invitations" && method === "GET") return json(200, { invitations });
    if (path === "/admin/invitations" && method === "POST") {
      const { login, providerId } = JSON.parse(String(init?.body));
      return json(201, {
        invitation: {
          id: "inv-1",
          login,
          providerId: providerId ?? "idp",
          providerName: providerId === "other" ? "Other IdP" : "Example IdP",
          createdBy: "anna@example.com",
          createdAt: 1700000000,
          expiresAt: 1700604800,
          lastSentAt: 1700000000,
          expired: false,
          createdUser: login !== "carol@example.com",
        },
        sent: false,
        inviteUrl: "https://mail.example.com/onboarding?token=t0ken",
      });
    }
    if (path === "/admin/invitations/inv-1/resend" && method === "POST") {
      return json(200, {
        invitation: {
          id: "inv-1",
          login: "carol@example.com",
          providerId: "idp",
          providerName: "Example IdP",
          createdBy: "anna@example.com",
          createdAt: 1700000000,
          expiresAt: 1700604800,
          lastSentAt: 1700000100,
          expired: false,
          createdUser: false,
        },
        sent: false,
        inviteUrl: "https://mail.example.com/onboarding?token=new-t0ken",
      });
    }
    if (path.startsWith("/admin/invitations/inv-1") && method === "DELETE") {
      const removeUser = path.includes("removeUser=true");
      if (removeUser && keepUsedUser) return json(200, { removed: true, userRemoved: false, userKept: "used" });
      return json(200, { removed: true, userRemoved: removeUser, userKept: null });
    }
    return json(404, { error: { code: "NOT_FOUND", message: path, status: 404 } });
  });
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

const calls = (fetchMock: ReturnType<typeof vi.fn>, path: string) =>
  fetchMock.mock.calls.filter(([input]) => String(input).endsWith(`/api${path}`)).length;

function renderUsers() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <UsersSettings />
    </QueryClientProvider>,
  );
}

describe("UsersSettings", () => {
  beforeEach(() => {
    useAuthStore.setState({ accounts: [ANNA], activeAccountId: ANNA.id });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("asks for the password again and retries the calls that needed it", async () => {
    const fetchMock = stubServer({ reauthed: false });
    renderUsers();

    // One dialog for the list and the log, which both failed.
    const dialog = await screen.findByRole("dialog", { name: "Confirm it is you" });
    expect(screen.getAllByRole("dialog")).toHaveLength(1);

    fireEvent.change(within(dialog).getByLabelText("Your password"), { target: { value: "wrong" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Continue" }));
    expect(await within(dialog).findByRole("alert")).toBeDefined();

    fireEvent.change(within(dialog).getByLabelText("Your password"), { target: { value: "anna-secret" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Continue" }));

    expect(await screen.findByText("carol@example.com", { selector: "div" })).toBeDefined();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(calls(fetchMock, "/admin/reauth")).toBe(2);
    expect(calls(fetchMock, "/admin/users")).toBe(2);
    // The log came back too.
    expect(await screen.findByText("User added")).toBeDefined();
  });

  it("shows each user's Files use and quota, and sets a quota of their own", async () => {
    const fetchMock = stubServer({ reauthed: true, files: true });
    renderUsers();
    const uses = await screen.findAllByTestId("user-files");
    expect(uses.map((u) => u.textContent)).toEqual(["Files: 3.0 MB of 5.00 GB", "Files: 0 B of 100.0 MB (own quota) *"]);
    fireEvent.click(within(openActions(rowOf("anna@example.com"))).getByRole("menuitem", { name: "Files quota" }));
    const dialog = await screen.findByRole("dialog", { name: "Files quota of anna@example.com" });
    expect(within(dialog).getByRole("radio", { name: "The server's (5.00 GB)" })).toHaveProperty("checked", true);
    fireEvent.click(within(dialog).getByRole("radio", { name: "Their own" }));
    fireEvent.change(within(dialog).getByLabelText("Quota in MB"), { target: { value: "2048" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => {
      const put = fetchMock.mock.calls.find(([input, init]) => String(input).endsWith("/admin/users/anna%40example.com/files-quota") && init?.method === "PUT");
      expect(JSON.parse(String(put?.[1]?.body))).toEqual({ quotaMb: 2048 });
    });
    await waitFor(() => expect(screen.queryByRole("dialog", { name: /Files quota/ })).toBeNull());
  });

  it("adds a user and shows the generated password only once", async () => {
    const fetchMock = stubServer({ reauthed: true });
    renderUsers();
    await screen.findByText("carol@example.com", { selector: "div" });

    // No actions on oneself (or another administrator), they are on carol's row.
    const rows = screen.getAllByRole("row");
    expect(actionNames(rows[1])).not.toContain("Reset password");
    expect(actionNames(rows[2])).toContain("Reset password");
    // Two-step verification is recommended to an administrator without it.
    expect(screen.getByText("Turn on two-step verification")).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Add user" }));
    const addDialog = screen.getByRole("dialog", { name: "Add user" });
    fireEvent.change(within(addDialog).getByLabelText("Login"), { target: { value: "Dave@Example.com" } });
    fireEvent.click(within(addDialog).getByRole("button", { name: "Add user" }));

    const shown = await screen.findByRole("dialog", { name: "One-time password" });
    expect(within(shown).getByTestId("one-time-password").textContent).toBe(OTP);
    expect(within(shown).getByText(/shown only once/)).toBeDefined();
    expect(JSON.parse(String(fetchMock.mock.calls.find(([i, init]) => String(i).endsWith("/api/admin/users") && init?.method === "POST")?.[1]?.body))).toEqual({ login: "dave@example.com" });

    fireEvent.click(within(shown).getByRole("button", { name: "Done" }));
    await waitFor(() => expect(screen.queryByText(OTP)).toBeNull());
  });

  it("invites a user with the chosen provider and shows the link to share when the email could not be sent", async () => {
    const fetchMock = stubServer({ reauthed: true });
    renderUsers();
    await screen.findByText("carol@example.com", { selector: "div" });
    // Existing users can be invited from their row; new ones from the header.
    const carolRow = screen.getAllByRole("row").find((r) => within(r).queryByText("carol@example.com", { selector: "div" }))!;
    expect(actionNames(carolRow)).toContain("Invite user");
    fireEvent.click(screen.getByRole("button", { name: "Invite user" }));

    const inviteDialog = screen.getByRole("dialog", { name: "Invite a user to SSO" });
    fireEvent.change(within(inviteDialog).getByLabelText("Login"), { target: { value: "Dave@Example.com" } });
    const providerSelect = within(inviteDialog).getByLabelText("SSO provider") as HTMLSelectElement;
    expect(providerSelect.value).toBe("idp");
    fireEvent.change(providerSelect, { target: { value: "other" } });
    fireEvent.click(within(inviteDialog).getByRole("button", { name: "Invite user" }));

    const shown = await screen.findByRole("dialog", { name: "Invitation created" });
    expect(within(shown).getByTestId("invitation-url").textContent).toBe("https://mail.example.com/onboarding?token=t0ken");
    expect(within(shown).getByText(/share it securely/)).toBeDefined();
    const post = fetchMock.mock.calls.find(([i, init]) => String(i).endsWith("/api/admin/invitations") && init?.method === "POST");
    expect(JSON.parse(String(post?.[1]?.body))).toEqual({ login: "dave@example.com", providerId: "other" });
    expect(screen.queryByRole("dialog", { name: "One-time password" })).toBeNull();
  });

  it("invites an existing user from their row with their login filled in", async () => {
    const fetchMock = stubServer({ reauthed: true });
    renderUsers();
    const carolRow = await screen.findByText("carol@example.com", { selector: "div" });
    const row = carolRow.closest("tr")!;
    fireEvent.click(within(openActions(row)).getByRole("menuitem", { name: "Invite user" }));
    const inviteDialog = await screen.findByRole("dialog", { name: "Invite a user to SSO" });
    expect((within(inviteDialog).getByLabelText("Login") as HTMLInputElement).value).toBe("carol@example.com");
    fireEvent.change(within(inviteDialog).getByLabelText("SSO provider"), { target: { value: "other" } });
    fireEvent.click(within(inviteDialog).getByRole("button", { name: "Invite user" }));
    await screen.findByRole("dialog", { name: "Invitation created" });
    const post = fetchMock.mock.calls.find(([i, init]) => String(i).endsWith("/api/admin/invitations") && init?.method === "POST");
    expect(JSON.parse(String(post?.[1]?.body))).toEqual({ login: "carol@example.com", providerId: "other" });
  });

  it("offers Invite only for accounts that never signed in and have no data", async () => {
    const base = { isAdmin: false, disabled: false, disabledAt: null, createdAt: null, createdBy: null, mustChangePassword: false, twoStep: false };
    stubServer({
      reauthed: true,
      extraUsers: [
        { ...base, login: "bob@example.com", lastLoginAt: 1700000000, dataBytes: 4096 },
        { ...base, login: "erin@example.com", lastLoginAt: null, dataBytes: 1024 },
      ],
    });
    renderUsers();
    await screen.findByText("bob@example.com", { selector: "div" });
    expect(actionNames(rowOf("carol@example.com"))).toContain("Invite user");
    expect(actionNames(rowOf("bob@example.com"))).not.toContain("Invite user");
    expect(actionNames(rowOf("erin@example.com"))).not.toContain("Invite user");
  });

  it("marks users with an unaccepted invitation in the users list", async () => {
    stubServer({ reauthed: true, invitePending: true });
    renderUsers();
    const carol = await screen.findByText("carol@example.com", { selector: "div" });
    expect(within(carol.closest("tr")!).getByText("Invited")).toBeDefined();
  });

  it("resends and revokes pending invitations", async () => {
    const pending = {
      id: "inv-1",
      login: "carol@example.com",
      providerId: "idp",
      providerName: "Example IdP",
      createdBy: "anna@example.com",
      createdAt: 1700000000,
      expiresAt: 1700604800,
      lastSentAt: 1700000000,
      expired: false,
      createdUser: false,
    };
    const fetchMock = stubServer({ reauthed: true, invitations: [pending] });
    renderUsers();
    const row = await screen.findByTestId("pending-invitation");
    expect(within(row).getByText("carol@example.com")).toBeDefined();
    expect(within(row).getByText("Example IdP")).toBeDefined();

    fireEvent.click(within(row).getByRole("button", { name: "Resend" }));
    const shown = await screen.findByRole("dialog", { name: "Invitation created" });
    expect(within(shown).getByTestId("invitation-url").textContent).toContain("token=new-t0ken");
    fireEvent.click(within(shown).getByRole("button", { name: "Done" }));

    const refreshed = await screen.findByTestId("pending-invitation");
    fireEvent.click(within(refreshed).getByRole("button", { name: "Revoke" }));
    await answerConfirm("Revoke");
    await waitFor(() =>
      expect(fetchMock.mock.calls.some(([i, init]) => String(i).endsWith("/api/admin/invitations/inv-1") && init?.method === "DELETE")).toBe(true),
    );
  });

  it("offers to remove an invite-created user when revoking its invitation", async () => {
    const pending = {
      id: "inv-1",
      login: "dave@example.com",
      providerId: "idp",
      providerName: "Example IdP",
      createdBy: "anna@example.com",
      createdAt: 1700000000,
      expiresAt: 1700604800,
      lastSentAt: 1700000000,
      expired: false,
      createdUser: true,
    };
    const fetchMock = stubServer({ reauthed: true, invitations: [pending] });
    renderUsers();
    const row = await screen.findByTestId("pending-invitation");
    fireEvent.click(within(row).getByRole("button", { name: "Revoke" }));
    await answerConfirm("Revoke and remove user");
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.some(
          ([i, init]) => String(i).endsWith("/api/admin/invitations/inv-1?removeUser=true") && init?.method === "DELETE",
        ),
      ).toBe(true),
    );
  });

  it("says so when the server kept an invite-created user who has signed in meanwhile", async () => {
    const { toast } = await import("sonner");
    const pending = {
      id: "inv-1",
      login: "dave@example.com",
      providerId: "idp",
      providerName: "Example IdP",
      createdBy: "anna@example.com",
      createdAt: 1700000000,
      expiresAt: 1700604800,
      lastSentAt: 1700000000,
      expired: false,
      createdUser: true,
    };
    stubServer({ reauthed: true, invitations: [pending], keepUsedUser: true });
    renderUsers();
    const row = await screen.findByTestId("pending-invitation");
    fireEvent.click(within(row).getByRole("button", { name: "Revoke" }));
    await answerConfirm("Revoke and remove user");
    await waitFor(() =>
      expect(toast.warning).toHaveBeenCalledWith(
        "Invitation for dave@example.com revoked. The user account was kept because it has been used (signed in or has data).",
      ),
    );
  });

  it("offers invitations instead of password actions while SSO-only sign-in is on", async () => {
    stubServer({ reauthed: true, ssoOnly: true });
    renderUsers();
    await screen.findByText("carol@example.com", { selector: "div" });
    expect(screen.getAllByRole("button", { name: "Invite user" }).length).toBeGreaterThan(0);
    expect(screen.queryByRole("button", { name: "Add user" })).toBeNull();
    const carolRow = screen.getAllByRole("row").find((r) => within(r).queryByText("carol@example.com", { selector: "div" }))!;
    const actions = actionNames(carolRow);
    expect(actions).toContain("Invite user");
    expect(actions).not.toContain("Reset password");
  });

  it("hides invitation actions when SSO invitations are not available", async () => {
    stubServer({ reauthed: true, inviteAvailable: false, inviteProviders: [] });
    renderUsers();
    await screen.findByText("carol@example.com", { selector: "div" });
    expect(screen.queryByRole("button", { name: "Invite user" })).toBeNull();
    expect(screen.getByRole("button", { name: "Add user" })).toBeTruthy();
    const carolRow = screen.getAllByRole("row").find((r) => within(r).queryByText("carol@example.com", { selector: "div" }))!;
    expect(actionNames(carolRow)).not.toContain("Invite user");
  });

  it("hides invitation actions when only providers that cannot invite are enabled", async () => {
    stubServer({ reauthed: true, inviteAvailable: true, inviteProviders: [] });
    renderUsers();
    await screen.findByText("carol@example.com", { selector: "div" });
    expect(screen.queryByRole("button", { name: "Invite user" })).toBeNull();
  });

  it("shows that two-step verification is required, with the way to Security, instead of the users", async () => {
    const fetchMock = stubServer({ reauthed: true, twoStepRequired: true });
    const setSettingsTab = vi.fn();
    useUiStore.setState({ setSettingsTab });
    renderUsers();

    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText("Two-step verification is required")).toBeDefined();
    expect(screen.queryByRole("table")).toBeNull();
    expect(screen.queryByRole("button", { name: "Add user" })).toBeNull();
    // Not the recommendation as well, and no password dialog.
    expect(screen.queryByText("Turn on two-step verification")).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(calls(fetchMock, "/admin/reauth")).toBe(0);

    fireEvent.click(within(alert).getByRole("button", { name: "Open Security" }));
    expect(setSettingsTab).toHaveBeenCalledWith("security");
  });

  describe("export and deletion", () => {
    const PENDING = {
      ...USERS[1],
      login: "bob@example.com",
      disabled: true,
      deletionPendingAt: 1700000000,
      purgeAt: 1700000000 + 30 * 86400,
    };

    /** A server with the doveadm API; `reauthFirst` paths answer REAUTH_REQUIRED once. */
    function stubMailServer(reauthFirst: string[] = []) {
      const asked = new Set<string>();
      const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const path = String(input).replace(/^.*\/api/, "");
        const method = init?.method ?? "GET";
        if (path === "/auth/accounts") return json(200, { accounts: [ANNA] });
        if (path === "/mfa/status") return json(200, { totp_enabled: true, passkey_count: 0, passkey_only: false });
        if (path === "/admin/reauth" && method === "POST") return json(200, { status: "ok" });
        if (reauthFirst.includes(path) && !asked.has(path)) {
          asked.add(path);
          return reauthRequired();
        }
        if (path === "/admin/users" && method === "GET") {
          return json(200, { users: [...USERS, PENDING], mailAccess: true, deleteGraceDays: 30 });
        }
        if (path.startsWith("/admin/log")) return json(200, { entries: [] });
        if (path.endsWith("/export")) return json(200, { token: "t0ken", fileName: "rave-export-carol_at_example.com-20261205-120000.tar.gz" });
        if (path.endsWith("/delete")) return json(200, { status: "pending", deletionPendingAt: 1700000000, purgeAt: 1702592000 });
        if (path.endsWith("/restore")) return json(200, { status: "restored" });
        if (path.endsWith("/purge")) return json(200, { status: "purged" });
        return json(404, { error: { code: "NOT_FOUND", message: path, status: 404 } });
      });
      vi.stubGlobal("fetch", fetchMock);
      return fetchMock;
    }

    const posted = (fetchMock: ReturnType<typeof vi.fn>, path: string) =>
      fetchMock.mock.calls.filter(([i, init]) => String(i).endsWith(`/api${path}`) && init?.method === "POST");

    it("Export asks for the password when needed, then downloads through a one-time link", async () => {
      const fetchMock = stubMailServer(["/admin/users/carol%40example.com/export"]);
      const clicked: string[] = [];
      const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
        clicked.push(`${this.getAttribute("href")} ${this.download}`);
      });
      renderUsers();
      await screen.findByText("carol@example.com", { selector: "div" });
      const carolRow = screen.getAllByRole("row").find((r) => within(r).queryByText("carol@example.com", { selector: "div" }))!;
      fireEvent.click(within(openActions(carolRow)).getByRole("menuitem", { name: "Export" }));

      const dialog = await screen.findByRole("dialog", { name: "Confirm it is you" });
      fireEvent.change(within(dialog).getByLabelText("Your password"), { target: { value: "anna-secret" } });
      fireEvent.change(within(dialog).getByLabelText("Code from your authenticator app"), { target: { value: "123456" } });
      fireEvent.click(within(dialog).getByRole("button", { name: "Continue" }));

      await waitFor(() => expect(clicked).toHaveLength(1));
      expect(clicked[0]).toBe("/api/admin/exports/t0ken?account_id=acc-1 rave-export-carol_at_example.com-20261205-120000.tar.gz");
      expect(posted(fetchMock, "/admin/users/carol%40example.com/export")).toHaveLength(2);
      click.mockRestore();
    });

    it("Delete needs the login typed before it goes ahead", async () => {
      const fetchMock = stubMailServer();
      renderUsers();
      await screen.findByText("carol@example.com", { selector: "div" });
      // Not on oneself.
      expect(actionNames(screen.getAllByRole("row")[1])).not.toContain("Delete");
      const carolRow = screen.getAllByRole("row").find((r) => within(r).queryByText("carol@example.com", { selector: "div" }))!;
      fireEvent.click(within(openActions(carolRow)).getByRole("menuitem", { name: "Delete" }));

      const dialog = screen.getByRole("dialog", { name: "Delete carol@example.com" });
      expect(within(dialog).getByText(/kept for 30 days/)).toBeDefined();
      const go = within(dialog).getByRole("button", { name: "Delete" }) as HTMLButtonElement;
      expect(go.disabled).toBe(true);
      const input = within(dialog).getByLabelText("Type carol@example.com to confirm");
      fireEvent.change(input, { target: { value: "carol" } });
      expect(go.disabled).toBe(true);
      fireEvent.click(go);
      expect(posted(fetchMock, "/admin/users/carol%40example.com/delete")).toHaveLength(0);

      fireEvent.change(input, { target: { value: "Carol@example.com " } });
      expect(go.disabled).toBe(false);
      fireEvent.click(go);
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      const calls = posted(fetchMock, "/admin/users/carol%40example.com/delete");
      expect(calls).toHaveLength(1);
      expect(JSON.parse(String(calls[0][1]?.body))).toEqual({ confirm: "carol@example.com" });
    });

    it("lists pending deletions with Restore and Delete now", async () => {
      const fetchMock = stubMailServer();
      renderUsers();
      const row = await screen.findByTestId("pending-user");
      expect(screen.getByText("Pending deletion")).toBeDefined();
      expect(within(row).getByText("bob@example.com")).toBeDefined();
      expect(within(row).getByText(/Mail kept until/)).toBeDefined();
      // Not among the active users.
      expect(screen.getAllByRole("row").some((r) => within(r).queryByText("bob@example.com"))).toBe(false);

      fireEvent.click(within(row).getByRole("button", { name: "Restore" }));
      expect(await answerConfirm("Restore")).toMatch(/^Restore bob@example.com\?/);
      await waitFor(() => expect(posted(fetchMock, "/admin/users/bob%40example.com/restore")).toHaveLength(1));

      fireEvent.click(within(row).getByRole("button", { name: "Delete now" }));
      const dialog = screen.getByRole("dialog", { name: "Delete bob@example.com now" });
      expect(within(dialog).getByText(/cannot be undone/)).toBeDefined();
      fireEvent.change(within(dialog).getByLabelText("Type bob@example.com to confirm"), { target: { value: "bob@example.com" } });
      fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
      await waitFor(() => expect(posted(fetchMock, "/admin/users/bob%40example.com/purge")).toHaveLength(1));
      expect(JSON.parse(String(posted(fetchMock, "/admin/users/bob%40example.com/purge")[0][1]?.body))).toEqual({ confirm: "bob@example.com" });
    });

    it("offers no export or deletion when the server cannot reach the mailboxes", async () => {
      stubServer({ reauthed: true });
      renderUsers();
      await screen.findByText("carol@example.com", { selector: "div" });
      expect(screen.queryByRole("button", { name: "Export" })).toBeNull();
      expect(screen.queryByRole("button", { name: "Delete" })).toBeNull();
    });
  });
});

describe("UsersSettings: resetting two-step verification", () => {
  beforeEach(() => {
    useAuthStore.setState({ accounts: [ANNA], activeAccountId: ANNA.id });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("offers it for a user with two-step verification and asks first", async () => {
    const users = [USERS[0], { ...USERS[1], twoStep: true }, { ...USERS[1], login: "dave@example.com", twoStep: false }];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = String(input).replace(/^.*\/api/, "");
      if (path === "/mfa/status") return json(200, { totp_enabled: false, passkey_count: 0, passkey_only: false, second_factor_count: 1 });
      if (path === "/admin/users") return json(200, { users });
      if (path.startsWith("/admin/log")) return json(200, { entries: [{ id: 1, at: 1700000000, admin: "anna@example.com", action: "reset_two_step", target: "carol@example.com", detail: null }] });
      if (path === "/admin/users/carol%40example.com/reset-two-step" && init?.method === "POST") {
        return json(200, { status: "reset", totp: true, secondFactorPasskeys: 1, passkeys: 0 });
      }
      return json(404, { error: { code: "NOT_FOUND", message: path, status: 404 } });
    });
    vi.stubGlobal("fetch", fetchMock);
    renderUsers();

    // Logged with its own text; no banner: a second-factor passkey counts.
    expect(await screen.findByText("Two-step verification reset")).toBeTruthy();
    expect(screen.queryByText("Turn on two-step verification")).toBeNull();
    await screen.findByText("carol@example.com", { selector: "div" });
    expect(screen.getAllByRole("row").filter((r) => r.querySelector('[data-testid="user-actions"]') && actionNames(r).includes("Reset two-step"))).toHaveLength(1);

    fireEvent.click(within(openActions(rowOf("carol@example.com"))).getByRole("menuitem", { name: "Reset two-step" }));
    expect(await answerConfirm("Cancel")).toContain("carol@example.com");
    expect(calls(fetchMock, "/admin/users/carol%40example.com/reset-two-step")).toBe(0);
    fireEvent.click(within(openActions(rowOf("carol@example.com"))).getByRole("menuitem", { name: "Reset two-step" }));
    await answerConfirm("Reset two-step");
    await waitFor(() => expect(calls(fetchMock, "/admin/users/carol%40example.com/reset-two-step")).toBe(1));
  });
});

describe("UsersSettings: single sign-on links", () => {
  beforeEach(() => {
    useAuthStore.setState({ accounts: [ANNA], activeAccountId: ANNA.id });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("lists a user's links and removes one after asking", async () => {
    const users = [{ ...USERS[0], ssoLinks: 1 }, { ...USERS[1], ssoLinks: 1 }, { ...USERS[1], login: "dave@example.com", ssoLinks: 0 }];
    let links = [{ providerId: "example", displayName: "Example ID", email: "carol@id.example.com" }];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = String(input).replace(/^.*\/api/, "");
      const method = init?.method ?? "GET";
      if (path === "/mfa/status") return json(200, { totp_enabled: true, passkey_count: 0, passkey_only: false });
      if (path === "/admin/users") return json(200, { users });
      if (path.startsWith("/admin/log")) return json(200, { entries: [{ id: 1, at: 1700000000, admin: "anna@example.com", action: "remove_sso_link", target: "carol@example.com", detail: "provider=example" }] });
      if (path === "/admin/users/carol%40example.com/sso-links" && method === "GET") return json(200, { links });
      if (path === "/admin/users/carol%40example.com/sso-links/example" && method === "DELETE") {
        links = [];
        return json(200, { removed: true });
      }
      return json(404, { error: { code: "NOT_FOUND", message: path, status: 404 } });
    });
    vi.stubGlobal("fetch", fetchMock);
    renderUsers();

    expect(await screen.findByText("SSO link removed")).toBeTruthy();
    await screen.findByText("carol@example.com", { selector: "div" });
    // Offered only for a user with links, not on oneself.
    expect(actionNames(rowOf("anna@example.com"))).not.toContain("Single sign-on links");
    expect(actionNames(rowOf("dave@example.com"))).not.toContain("Single sign-on links");

    fireEvent.click(within(openActions(rowOf("carol@example.com"))).getByRole("menuitem", { name: "Single sign-on links" }));
    const dialog = await screen.findByRole("dialog", { name: "Single sign-on links of carol@example.com" });
    expect(await within(dialog).findByText("Example ID")).toBeTruthy();
    expect(within(dialog).getByText("carol@id.example.com")).toBeTruthy();

    fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
    expect(await answerConfirm("Cancel")).toContain("Example ID");
    expect(calls(fetchMock, "/admin/users/carol%40example.com/sso-links/example")).toBe(0);
    fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
    await answerConfirm("Remove");
    await waitFor(() => expect(calls(fetchMock, "/admin/users/carol%40example.com/sso-links/example")).toBe(1));
    expect(await within(dialog).findByText("No single sign-on links.")).toBeTruthy();
  });
});
