import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ChatKeepDeletedSetting } from "../ChatKeepDeleted";
import { callsTo, json, stubChatServer } from "@/test/chatServer";
import { answerConfirm } from "@/test/confirm";

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

function setup(start: { enabled: boolean; kept: number }) {
  let state = { ...start };
  const fetchMock = stubChatServer({
    "GET /chat/keep-deleted": () => json(200, state),
    "PUT /chat/keep-deleted": (body) => {
      state = { ...state, enabled: (body as { enabled: boolean }).enabled };
      return json(200, state);
    },
    "DELETE /chat/kept": () => {
      const deleted = state.kept;
      state = { ...state, kept: 0 };
      return json(200, { deleted });
    },
  });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <ChatKeepDeletedSetting />
    </QueryClientProvider>,
  );
  return { fetchMock };
}

afterEach(() => vi.unstubAllGlobals());

describe("ChatKeepDeletedSetting", () => {
  it("is off until turned on, and says what it means", async () => {
    const { fetchMock } = setup({ enabled: false, kept: 0 });
    const toggle = await screen.findByRole("switch", { name: "Keep messages others delete" });
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    expect(screen.getByText(/Only from when you turn this on/)).toBeTruthy();
    expect(screen.queryByTestId("chat-kept-purge")).toBeNull();
    fireEvent.click(toggle);
    await waitFor(() => expect(callsTo(fetchMock, "PUT", "/chat/keep-deleted")).toHaveLength(1));
    expect(JSON.parse(String(callsTo(fetchMock, "PUT", "/chat/keep-deleted")[0][1]?.body))).toEqual({ enabled: true });
    await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  });

  it("deletes the kept messages after asking", async () => {
    const { fetchMock } = setup({ enabled: false, kept: 3 });
    expect(await screen.findByText("3 deleted messages kept")).toBeTruthy();
    fireEvent.click(screen.getByTestId("chat-kept-purge"));
    expect(await answerConfirm("Cancel")).toBe("Delete the 3 kept messages for good?");
    expect(callsTo(fetchMock, "DELETE", "/chat/kept")).toHaveLength(0);
    fireEvent.click(screen.getByTestId("chat-kept-purge"));
    await answerConfirm("Delete");
    await waitFor(() => expect(callsTo(fetchMock, "DELETE", "/chat/kept")).toHaveLength(1));
    await waitFor(() => expect(screen.queryByTestId("chat-kept-purge")).toBeNull());
  });
});
