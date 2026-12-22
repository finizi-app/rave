import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useUiStore } from "@/stores/useUiStore";
import { useAuthStore } from "@/stores/useAuthStore";
import { SettingsPanel } from "../SettingsPanel";

const caps = vi.hoisted(() => ({ on: new Set(["pgp"]) }));
vi.mock("@/hooks/usePgp", () => ({ useServerCapability: (cap: string) => caps.on.has(cap) }));

// The tabs themselves are tested on their own; here they are placeholders
// with the row a search result points to.
vi.mock("../AppearanceSettings", () => ({ AppearanceSettings: () => <div id="setting-theme">Appearance tab</div> }));
vi.mock("../SecuritySettings", () => ({ SecuritySettings: () => <div id="setting-authenticator">Security tab</div> }));
vi.mock("../VacationSettings", () => ({ VacationSettings: () => <div id="setting-vacation">Vacation tab</div> }));
vi.mock("../admin/UsersSettings", () => ({ UsersSettings: () => <div id="setting-admin-users">Users tab</div> }));
const signOut = vi.hoisted(() => ({ push: vi.fn(), logout: vi.fn(), unsubscribe: vi.fn() }));
vi.mock("next/navigation", () => ({ useRouter: () => ({ push: signOut.push }) }));
vi.mock("@/lib/pushSignOut", () => ({ pushEndpointHeader: async () => ({ "X-Push-Endpoint": "https://push.example.com/e" }), unsubscribeThisBrowser: signOut.unsubscribe }));
vi.mock("@/lib/api", async (orig) => ({ ...(await orig<typeof import("@/lib/api")>()), apiPost: signOut.logout }));
vi.mock("../AgentsSettings", () => ({ AgentsSettings: () => <div id="setting-mcp">Agents tab</div> }));

function renderPanel() {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <SettingsPanel />
    </QueryClientProvider>,
  );
}

const sidebarSearch = () => screen.getAllByRole("combobox", { name: "Search settings" })[0];

describe("SettingsPanel", () => {
  beforeEach(() => {
    act(() => {
      useUiStore.getState().setViewMode("settings");
      useUiStore.getState().setSettingsTab("");
    });
    Element.prototype.scrollIntoView = vi.fn();
    caps.on = new Set(["pgp"]);
    useAuthStore.setState({ accounts: [], activeAccountId: null });
  });

  it("signs out from the bottom of the list, this browser's push included, but not in the demo", async () => {
    useAuthStore.setState({ accounts: [{ id: "a", email: "anna@example.com" }] as never, activeAccountId: "a" });
    signOut.logout.mockResolvedValue({});
    const { unmount } = renderPanel();
    const buttons = screen.getAllByTestId("settings-sign-out");
    expect(buttons[0].textContent).toBe("Sign out");
    fireEvent.click(buttons[0]);
    await waitFor(() => expect(signOut.push).toHaveBeenCalledWith("/?signed_out=1"));
    expect(signOut.logout).toHaveBeenCalledWith("/auth/logout", {}, { "X-Push-Endpoint": "https://push.example.com/e" });
    expect(signOut.unsubscribe).toHaveBeenCalled();
    expect(useAuthStore.getState().accounts).toEqual([]);
    unmount();

    caps.on = new Set(["pgp", "demo"]);
    renderPanel();
    expect(screen.queryByTestId("settings-sign-out")).toBeNull();
  });

  it("shows which mailbox the settings are for, with a switch, when several are signed in", () => {
    useAuthStore.setState({
      accounts: [
        { id: "a", email: "anna@example.com", imapHost: "mail.example.com" },
        { id: "b", email: "bo@example.org", imapHost: "mail.example.org" },
      ] as never,
      activeAccountId: "a",
    });
    renderPanel();
    expect(screen.getAllByText("anna@example.com").length).toBeGreaterThan(0);
    expect(screen.getAllByTestId("settings-sign-out")[0].textContent).not.toBe("Sign out");
  });

  it("groups the tabs and opens the first one on a wide screen", () => {
    renderPanel();
    for (const group of ["My account", "General", "Mail", "Calendar", "Server"]) {
      expect(screen.getAllByText(group).length).toBeGreaterThan(0);
    }
    expect(screen.getAllByRole("button", { name: "PGP keys" }).length).toBeGreaterThan(0);
    expect(screen.getByText("Appearance tab")).toBeDefined();
  });

  it("filters to matching settings and opens the chosen one with Enter", async () => {
    renderPanel();
    fireEvent.change(sidebarSearch(), { target: { value: "totp" } });
    expect(screen.getAllByRole("option")[0].textContent).toContain("Security › Authenticator app");
    fireEvent.keyDown(sidebarSearch(), { key: "Enter" });
    expect(useUiStore.getState().settingsTab).toBe("security");
    // Scrolled to and flashed once the tab has drawn the row.
    await waitFor(() => expect(document.getElementById("setting-authenticator")?.classList.contains("settings-flash")).toBe(true));
    expect(Element.prototype.scrollIntoView).toHaveBeenCalled();
    // The search is cleared again.
    expect((sidebarSearch() as HTMLInputElement).value).toBe("");
  });

  it("offers AI agents only when the server has MCP, found by searching for claude", () => {
    renderPanel();
    expect(screen.queryAllByRole("button", { name: "AI agents" })).toHaveLength(0);
    fireEvent.change(sidebarSearch(), { target: { value: "claude" } });
    expect(screen.queryAllByRole("option")).toHaveLength(0);
  });

  it("opens AI agents from a search for mcp", async () => {
    caps.on = new Set(["pgp", "mcp"]);
    renderPanel();
    expect(screen.getAllByRole("button", { name: "AI agents" }).length).toBeGreaterThan(0);
    for (const word of ["mcp", "claude", "agent", "ai"]) {
      fireEvent.change(sidebarSearch(), { target: { value: word } });
      expect(screen.getAllByRole("option").some((o) => o.textContent?.includes("AI agents › AI agents (MCP)")), word).toBe(true);
    }
    fireEvent.change(sidebarSearch(), { target: { value: "mcp" } });
    fireEvent.keyDown(sidebarSearch(), { key: "Enter" });
    expect(useUiStore.getState().settingsTab).toBe("agents");
    expect(await screen.findByText("Agents tab")).toBeDefined();
  });

  it("moves through results with the arrows and clears with Escape", () => {
    renderPanel();
    const input = sidebarSearch();
    fireEvent.change(input, { target: { value: "out of office" } });
    const options = () => screen.getAllByRole("option");
    expect(options()[0].getAttribute("aria-selected")).toBe("true");
    fireEvent.change(input, { target: { value: "sign" } });
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(options()[1].getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(input, { key: "Escape" });
    expect((input as HTMLInputElement).value).toBe("");
    expect(screen.queryAllByRole("option")).toHaveLength(0);
  });

  it("shows the security, sign-in and notification tabs in the demo with a notice instead of their controls", async () => {
    caps.on = new Set(["demo"]);
    act(() => useUiStore.getState().setSettingsTab("security"));
    renderPanel();
    expect(screen.getAllByRole("button", { name: "Sign-in" }).length).toBeGreaterThan(0);
    expect(screen.getAllByRole("button", { name: "Notifications" }).length).toBeGreaterThan(0);
    const notice = screen.getByTestId("demo-tab-notice");
    expect(notice.textContent).toContain("change your password");
    expect(notice.textContent).toContain("turned off in the demo");
    expect(screen.queryByText("Security tab")).toBeNull();
    act(() => useUiStore.getState().setSettingsTab("notifications"));
    await waitFor(() => expect(screen.getByTestId("demo-tab-notice").textContent).toContain("quiet hours"));
  });

  it("draws the security tab as usual outside the demo", () => {
    act(() => useUiStore.getState().setSettingsTab("security"));
    renderPanel();
    expect(screen.getByText("Security tab")).toBeDefined();
    expect(screen.queryByTestId("demo-tab-notice")).toBeNull();
  });

  it("says so when nothing matches", () => {
    renderPanel();
    fireEvent.change(sidebarSearch(), { target: { value: "xyzzy" } });
    expect(screen.getByText(/No settings match/)).toBeDefined();
  });

  it("goes back from a tab to the list of tabs, then out of Settings", () => {
    act(() => useUiStore.getState().setSettingsTab("vacation"));
    renderPanel();
    expect(screen.getByRole("heading", { name: "Vacation" })).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(useUiStore.getState().settingsTab).toBe("");
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(useUiStore.getState().viewMode).toBe("mail");
  });

  it("shows Administration only to an administrator on a server with a user directory", async () => {
    const account = { id: "a1", email: "bob@example.com", imapHost: "imap", smtpHost: "smtp", isAdmin: false };
    caps.on = new Set(["pgp", "admin"]);
    useAuthStore.setState({ accounts: [account], activeAccountId: "a1" });
    const { unmount } = renderPanel();
    expect(screen.queryByText("Administration")).toBeNull();
    fireEvent.change(sidebarSearch(), { target: { value: "add user" } });
    expect(screen.queryAllByRole("option")).toHaveLength(0);
    unmount();

    // An administrator, but no user directory on this server.
    useAuthStore.setState({ accounts: [{ ...account, isAdmin: true }], activeAccountId: "a1" });
    caps.on = new Set(["pgp"]);
    const second = renderPanel();
    expect(screen.queryByText("Administration")).toBeNull();
    second.unmount();

    caps.on = new Set(["pgp", "admin"]);
    renderPanel();
    expect(screen.getAllByText("Administration").length).toBeGreaterThan(0);
    fireEvent.click(screen.getAllByRole("button", { name: "Users" })[0]);
    expect(useUiStore.getState().settingsTab).toBe("users");
    expect(await screen.findByText("Users tab")).toBeDefined();
  });
});
