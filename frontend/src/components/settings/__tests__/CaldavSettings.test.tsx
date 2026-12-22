import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";
import { CaldavSettings } from "../CaldavSettings";
import { AppTokensSettings } from "../AppTokensSettings";
import { answerConfirm } from "@/test/confirm";

const h = vi.hoisted(() => ({
  create: vi.fn(),
  revoke: vi.fn(),
  tokens: [] as unknown[],
  caps: new Set<string>(),
}));

vi.mock("@/hooks/useAppTokens", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/useAppTokens")>()),
  useAppTokens: () => ({ data: h.tokens, isLoading: false, isError: false }),
  useCreateCaldavPassword: () => ({ mutate: h.create, isPending: false }),
  useCreateAppToken: () => ({ mutate: vi.fn(), isPending: false }),
  useRevokeAppToken: () => ({ mutate: h.revoke, isPending: false }),
}));
vi.mock("@/hooks/usePgp", () => ({ useServerCapability: (cap: string) => h.caps.has(cap) }));
vi.mock("@/stores/useAuthStore", () => ({
  useAuthStore: (sel: (s: unknown) => unknown) => sel({ activeAccountId: "a1", accounts: [{ id: "a1", email: "alice@example.com" }] }),
}));

const now = Math.floor(Date.now() / 1000);
const TOKEN = "rave_0a1b2c3d4e5f60718a_c2VjcmV0LXNlY3JldC1zZWNyZXQtc2VjcmV0LXNlY3JldA";

describe("CaldavSettings", () => {
  beforeEach(() => {
    h.create.mockReset();
    h.revoke.mockReset();
    h.caps = new Set(["calendar_dav", "files_webdav"]);
    h.tokens = [
      { id: "aa", name: "My phone", scope: "calendar:dav", created_at: now - 86400, last_used_at: now - 600 },
      { id: "bb", name: "Tablet", scope: "files:webdav calendar:dav", created_at: now - 86400, last_used_at: null },
      { id: "cc", name: "Work laptop", scope: "files:webdav", created_at: now - 86400, last_used_at: null },
      { id: "dd", name: "Badge", scope: "unread:read", created_at: now - 100, last_used_at: null },
    ];
  });

  it("shows the address, the user name, how to connect and only calendar app passwords", () => {
    render(<CaldavSettings />);
    expect(screen.getByTestId("caldav-url").textContent).toMatch(/\/dav\/$/);
    expect(screen.getByText("alice@example.com")).toBeDefined();
    expect(screen.getByText(/DAVx⁵ \(Android\)/)).toBeDefined();
    expect(screen.getByText(/Thunderbird: New Calendar/)).toBeDefined();
    const rows = screen.getAllByTestId("caldav-row");
    expect(rows.map((r) => within(r).getByText(/My phone|Tablet/).textContent)).toEqual(["My phone", "Tablet"]);
    expect(within(rows[1]).getByText(/also Files/)).toBeDefined();
    expect(within(rows[0]).queryByText(/also Files/)).toBeNull();
  });

  it("is not there when the server does not offer CalDAV", () => {
    h.caps = new Set(["files_webdav"]);
    const { container } = render(<CaldavSettings />);
    expect(container.textContent).toBe("");
  });

  it("leaves calendar app passwords out of the app tokens", () => {
    render(<AppTokensSettings />);
    expect(screen.getAllByTestId("app-token-row")).toHaveLength(1);
    expect(screen.queryByText("My phone")).toBeNull();
  });

  it("creates an app password, for Files too when asked, and shows it once", () => {
    render(<CaldavSettings />);
    fireEvent.click(screen.getByRole("button", { name: /Create app password/ }));
    fireEvent.change(screen.getByLabelText("Device name"), { target: { value: " Phone " } });
    fireEvent.click(screen.getByRole("switch", { name: "Also for Files (WebDAV)" }));
    fireEvent.click(screen.getByRole("button", { name: "Create" }));
    expect(h.create).toHaveBeenCalledWith({ name: "Phone", withFiles: true }, expect.anything());
    const { onSuccess } = h.create.mock.calls[0][1];
    act(() => onSuccess({ id: "ee", name: "Phone", scope: "files:webdav calendar:dav", created_at: now, last_used_at: null, token: TOKEN, login: "alice@example.com" }));
    const shown = screen.getByTestId("new-caldav-password");
    expect(within(shown).getByText(TOKEN)).toBeDefined();
    fireEvent.click(within(shown).getByRole("button", { name: "Done" }));
    expect(screen.queryByText(TOKEN)).toBeNull();
  });

  it("offers no Files option without Files on the server", () => {
    h.caps = new Set(["calendar_dav"]);
    render(<CaldavSettings />);
    fireEvent.click(screen.getByRole("button", { name: /Create app password/ }));
    expect(screen.queryByRole("switch")).toBeNull();
    fireEvent.change(screen.getByLabelText("Device name"), { target: { value: "Phone" } });
    fireEvent.click(screen.getByRole("button", { name: "Create" }));
    expect(h.create).toHaveBeenCalledWith({ name: "Phone", withFiles: false }, expect.anything());
  });

  it("revokes after confirming", async () => {
    render(<CaldavSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Revoke My phone" }));
    await answerConfirm("Revoke");
    expect(h.revoke).toHaveBeenCalledWith("aa", expect.anything());
  });

  it("speaks Swedish", () => {
    renderWithIntl(<CaldavSettings />, { locale: "sv" });
    expect(screen.getByText("Kalendrar i telefonen (CalDAV)")).toBeDefined();
    expect(screen.getByRole("button", { name: /Skapa applösenord/ })).toBeDefined();
  });
});
