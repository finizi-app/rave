import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";
import { installFakeBridge } from "@/test/fakeNativeBridge";
import { nativeDeviceId, setNativeDeviceId } from "@/lib/nativeBridge";
import { SessionsSettings } from "../SessionsSettings";
import { answerConfirm } from "@/test/confirm";

const h = vi.hoisted(() => ({
  revoke: vi.fn(),
  revokeOthers: vi.fn(),
  removeDevice: vi.fn(),
  sessions: [] as unknown[],
  devices: [] as unknown[],
}));

vi.mock("@/hooks/useSessions", () => ({
  useSessions: () => ({ data: h.sessions, isLoading: false, isError: false }),
  useRevokeSession: () => ({ mutate: h.revoke, isPending: false }),
  useRevokeOtherSessions: () => ({ mutate: h.revokeOthers, isPending: false }),
  usePushDevices: () => ({ data: h.devices, isLoading: false }),
  useRemovePushDevice: () => ({ mutate: h.removeDevice, isPending: false }),
}));

const now = Math.floor(Date.now() / 1000);

describe("SessionsSettings", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    h.revoke.mockReset();
    h.revokeOthers.mockReset();
    h.removeDevice.mockReset();
    h.sessions = [
      { id: "aaa", user_agent: "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0", ip: "203.0.113.7", created_at: now - 86400, last_active: now, current: true },
      { id: "bbb", user_agent: "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 Chrome/131.0 Mobile Safari/537.36", ip: "198.51.100.2", created_at: null, last_active: now - 600, current: false },
    ];
    h.devices = [
      { id: "d1", service: "fcm.googleapis.com", created_at: now - 1000, current: false },
      { id: "d2", service: "updates.push.services.mozilla.com", created_at: now - 100, current: true },
    ];
  });

  it("lists the sessions with browser, address and this device", () => {
    render(<SessionsSettings />);
    const rows = screen.getAllByTestId("session-row");
    expect(rows).toHaveLength(2);
    expect(within(rows[0]).getByText("Firefox on Linux")).toBeDefined();
    expect(within(rows[0]).getByText("This device")).toBeDefined();
    expect(within(rows[0]).queryByRole("button", { name: "Sign out" })).toBeNull();
    expect(within(rows[1]).getByText("Chrome on Android")).toBeDefined();
    expect(within(rows[1]).getByText(/198\.51\.100\.2 · Last active 10 min ago/)).toBeDefined();
  });

  it("speaks Swedish", () => {
    renderWithIntl(<SessionsSettings />, { locale: "sv" });
    const rows = screen.getAllByTestId("session-row");
    expect(within(rows[0]).getByText("Den här enheten")).toBeDefined();
    expect(within(rows[1]).getByText(/198\.51\.100\.2 · Senast aktiv för 10 min sedan/)).toBeDefined();
    expect(within(rows[1]).getByRole("button", { name: "Logga ut" })).toBeDefined();
    expect(screen.getByRole("button", { name: /Logga ut alla andra sessioner/ })).toBeDefined();
    expect(screen.getByText("Push-enheter")).toBeDefined();
  });

  it("signs out another session after confirming", async () => {
    render(<SessionsSettings />);
    const row = screen.getAllByTestId("session-row")[1];
    fireEvent.click(within(row).getByRole("button", { name: "Sign out" }));
    expect(await answerConfirm("Cancel")).toMatch(/^Sign out .*\? It has to sign in again/);
    expect(h.revoke).not.toHaveBeenCalled();
    fireEvent.click(within(row).getByRole("button", { name: "Sign out" }));
    await answerConfirm("Sign out");
    expect(h.revoke).toHaveBeenCalledWith("bbb", expect.anything());
  });

  it("signs out all other sessions", async () => {
    render(<SessionsSettings />);
    fireEvent.click(screen.getByRole("button", { name: /Sign out all other sessions/ }));
    await answerConfirm("Sign out");
    expect(h.revokeOthers).toHaveBeenCalled();
  });

  it("offers no sign-out-all when this is the only session", () => {
    h.sessions = [h.sessions[0]];
    render(<SessionsSettings />);
    expect(screen.queryByRole("button", { name: /Sign out all other sessions/ })).toBeNull();
  });

  it("lists push devices and removes one", async () => {
    render(<SessionsSettings />);
    const rows = screen.getAllByTestId("push-device-row");
    expect(within(rows[0]).getByText("Chrome or Android")).toBeDefined();
    expect(within(rows[1]).getByText("This device")).toBeDefined();
    fireEvent.click(within(rows[0]).getByRole("button", { name: "Remove Chrome or Android" }));
    await answerConfirm("Remove");
    expect(h.removeDevice).toHaveBeenCalledWith("d1", expect.anything());
  });

  it("tells the app to stop when this app device is removed", async () => {
    h.removeDevice.mockImplementation((_id: string, opts: { onSuccess?: () => void }) => opts.onSuccess?.());
    h.devices = [
      { id: "app-other", service: "app", name: "Tablet", platform: "android", created_at: now - 500, current: false },
      { id: "app-this", service: "app", name: "Pixel 8", platform: "android", created_at: now - 100, current: true },
    ];
    const bridge = installFakeBridge();
    setNativeDeviceId("3f2b8c1e-0000-4000-8000-000000000001");
    try {
      render(<SessionsSettings />);
      const rows = screen.getAllByTestId("push-device-row");
      // Another app device: no message to this app.
      fireEvent.click(within(rows[0]).getByRole("button", { name: /Remove/ }));
      await answerConfirm("Remove");
      expect(h.removeDevice).toHaveBeenCalledWith("app-other", expect.anything());
      expect(bridge.sent.filter((m) => m.type === "push-disable")).toHaveLength(0);
      // This one: removed on the server, and the app is told.
      fireEvent.click(within(rows[1]).getByRole("button", { name: /Remove/ }));
      await answerConfirm("Remove");
      expect(h.removeDevice).toHaveBeenCalledWith("app-this", expect.anything());
      expect(bridge.sent.filter((m) => m.type === "push-disable")).toHaveLength(1);
      expect(nativeDeviceId()).toBeNull();
    } finally {
      bridge.remove();
      setNativeDeviceId(null);
    }
  });
});
