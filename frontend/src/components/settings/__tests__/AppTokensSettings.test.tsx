import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";
import { AppTokensSettings } from "../AppTokensSettings";
import { answerConfirm } from "@/test/confirm";

const h = vi.hoisted(() => ({
  create: vi.fn(),
  revoke: vi.fn(),
  tokens: [] as unknown[],
}));

vi.mock("@/hooks/useAppTokens", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/useAppTokens")>()),
  useAppTokens: () => ({ data: h.tokens, isLoading: false, isError: false }),
  useCreateAppToken: () => ({ mutate: h.create, isPending: false }),
  useRevokeAppToken: () => ({ mutate: h.revoke, isPending: false }),
}));

const now = Math.floor(Date.now() / 1000);
const TOKEN = "rave_0a1b2c3d4e5f60718a_c2VjcmV0LXNlY3JldC1zZWNyZXQtc2VjcmV0LXNlY3JldA";

describe("AppTokensSettings", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    h.create.mockReset();
    h.revoke.mockReset();
    h.tokens = [
      { id: "aa", name: "Work laptop", scope: "unread:read", created_at: now - 86400, last_used_at: now - 600 },
      { id: "bb", name: "Desktop", scope: "unread:read", created_at: now - 100, last_used_at: null },
    ];
  });

  it("lists tokens with when they were last used", () => {
    render(<AppTokensSettings />);
    const rows = screen.getAllByTestId("app-token-row");
    expect(rows).toHaveLength(2);
    expect(within(rows[0]).getByText("Work laptop")).toBeDefined();
    expect(within(rows[0]).getByText(/Last used 10 min ago/)).toBeDefined();
    expect(within(rows[1]).getByText(/Never used/)).toBeDefined();
    expect(screen.getByText(/rave-badge/)).toBeDefined();
  });

  it("leaves AI agents' tokens to Settings → AI agents", () => {
    h.tokens = [...h.tokens, { id: "cc", name: "Claude", scope: "mail.read calendar.read", created_at: now, last_used_at: null }];
    render(<AppTokensSettings />);
    expect(screen.getAllByTestId("app-token-row")).toHaveLength(2);
    expect(screen.queryByText("Claude")).toBeNull();
  });

  it("creates a token and shows it once", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    render(<AppTokensSettings />);
    fireEvent.click(screen.getByRole("button", { name: /Create token/ }));
    fireEvent.change(screen.getByLabelText("Token name"), { target: { value: " Laptop " } });
    fireEvent.click(screen.getByRole("button", { name: "Create" }));
    expect(h.create).toHaveBeenCalledWith("Laptop", expect.anything());

    const { onSuccess } = h.create.mock.calls[0][1];
    act(() => onSuccess({ id: "cc", name: "Laptop", scope: "unread:read", created_at: now, last_used_at: null, token: TOKEN }));
    const shown = screen.getByTestId("new-app-token");
    expect(within(shown).getByText(TOKEN)).toBeDefined();
    expect(within(shown).getByText(/shown only once/)).toBeDefined();
    await act(async () => fireEvent.click(within(shown).getByRole("button", { name: "Copy" })));
    expect(writeText).toHaveBeenCalledWith(TOKEN);

    fireEvent.click(within(shown).getByRole("button", { name: "Done" }));
    expect(screen.queryByTestId("new-app-token")).toBeNull();
    expect(screen.queryByText(TOKEN)).toBeNull();
  });

  it("revokes a token after confirming", async () => {
    render(<AppTokensSettings />);
    const button = screen.getByRole("button", { name: "Revoke Desktop" });
    fireEvent.click(button);
    expect(await answerConfirm("Cancel")).toMatch(/^Revoke the token Desktop\?/);
    expect(h.revoke).not.toHaveBeenCalled();
    fireEvent.click(button);
    await answerConfirm("Revoke");
    expect(h.revoke).toHaveBeenCalledWith("bb", expect.anything());
  });

  it("speaks Swedish", () => {
    renderWithIntl(<AppTokensSettings />, { locale: "sv" });
    expect(screen.getByText("Apptoken")).toBeDefined();
    expect(screen.getAllByRole("button", { name: /Återkalla/ })).toHaveLength(2);
    expect(screen.getByText(/Aldrig använd/)).toBeDefined();
  });
});
