import { fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { BridgeNotice } from "../BridgeNotice";
import { CHAT_ON, callsTo, json, stubChatServer } from "@/test/chatServer";
import { useUiStore } from "@/stores/useUiStore";
import type { BridgeLogin, ChatBridge, ChatState } from "@/types/chat";

const bridge = (id: string, logins: BridgeLogin[]): ChatBridge => ({ id, name: id, network: id, login_flows: [], logins, active_login: null });

function setup(bridges: ChatBridge[], state: ChatState = CHAT_ON) {
  const fetchMock = stubChatServer({ "GET /chat/bridges": () => json(200, { user_id: CHAT_ON.user_id, bridges }) });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <BridgeNotice state={state} />
    </QueryClientProvider>,
  );
  return fetchMock;
}

afterEach(() => vi.unstubAllGlobals());

describe("BridgeNotice", () => {
  it("says which account must be signed in again and leads to Settings → Chat", async () => {
    setup([bridge("whatsapp", [{ id: "1", name: "+46 70 000 00 00", state: "BAD_CREDENTIALS" }]), bridge("signal", [{ id: "2", name: "Test", state: "CONNECTED" }])]);
    expect((await screen.findByTestId("chat-bridge-notice")).textContent).toContain("WhatsApp (+46 70 000 00 00) needs signing in again");
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(useUiStore.getState().viewMode).toBe("settings");
    expect(useUiStore.getState().settingsTab).toBe("chat");
  });

  it("counts several", async () => {
    setup([bridge("whatsapp", [{ id: "1", name: "One", state: "LOGGED_OUT" }]), bridge("signal", [{ id: "2", name: "Two", state: "BAD_CREDENTIALS" }])]);
    expect((await screen.findByTestId("chat-bridge-notice")).textContent).toContain("2 chat accounts need signing in again");
  });

  it("stays away for passing trouble, and does not ask without bridges", async () => {
    setup([bridge("whatsapp", [{ id: "1", name: "One", state: "TRANSIENT_DISCONNECT" }])]);
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByTestId("chat-bridge-notice")).toBeNull();
    const fetchMock = setup([], { ...CHAT_ON, bridges_available: false });
    await new Promise((r) => setTimeout(r, 20));
    expect(callsTo(fetchMock, "GET", "/chat/bridges")).toHaveLength(0);
  });
});
