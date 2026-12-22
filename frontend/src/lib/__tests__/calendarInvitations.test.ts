import { beforeEach, describe, expect, it, vi } from "vitest";

const { toast, api } = vi.hoisted(() => ({ toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() }, api: { post: vi.fn() } }));
vi.mock("sonner", () => ({ toast }));
vi.mock("@/lib/api", () => ({ apiPost: api.post }));

import { reportHeldInvitations, reportInvitations, sendHeldInvitations } from "../calendarInvitations";

describe("reportInvitations", () => {
  beforeEach(() => {
    toast.success.mockClear();
    toast.error.mockClear();
  });

  it("tells invitations and cancellations in the outbox", () => {
    reportInvitations({ status: "queued", guests: 2, method: "REQUEST", from: "alice@example.com", code: null });
    expect(toast.success).toHaveBeenCalledWith("Invitations to 2 guests are in the outbox.");
    reportInvitations({ status: "queued", guests: 1, method: "CANCEL", from: "alice@example.com", code: null });
    expect(toast.success).toHaveBeenLastCalledWith("Cancellations to 1 guest are in the outbox.");
  });

  it("shows why the guests were not emailed", () => {
    reportInvitations({ status: "refused", guests: 0, method: null, from: null, code: "CALENDAR_INVITES_LIMIT" });
    expect(toast.error).toHaveBeenCalledWith(
      "The guests were not emailed: The limit for invitation mail is reached for now (per hour or per day). Try again later.",
    );
    reportInvitations({ status: "refused", guests: 0, method: null, from: null, code: "CALENDAR_INVITES_NO_SENDER" });
    expect(toast.error.mock.lastCall?.[0]).toContain("None of your addresses organizes this meeting");
    reportInvitations({ status: "failed", guests: 0, method: null, from: null, code: null });
    expect(toast.error).toHaveBeenCalledTimes(3);
  });

  it("says nothing when the user chose not to send or nothing was due", () => {
    reportInvitations({ status: "skipped", guests: 0, method: null, from: null, code: null });
    reportInvitations({ status: "none", guests: 0, method: null, from: null, code: null });
    reportInvitations(undefined);
    expect(toast.success).not.toHaveBeenCalled();
    expect(toast.error).not.toHaveBeenCalled();
  });
});

describe("held invitations", () => {
  beforeEach(() => {
    toast.success.mockClear();
    toast.error.mockClear();
    toast.info.mockClear();
    localStorage.clear();
  });

  it("tells once what went out or expired, and each time what still waits", () => {
    reportHeldInvitations({ waiting: 0, sent: 2, expired: 1, at: 100 });
    expect(toast.success).toHaveBeenCalledWith("Invitations from your phone waited for you to sign in and are now in the outbox (2 guests).");
    expect(toast.error).toHaveBeenCalledWith("Invitations from your phone to 1 guest were not sent: you did not sign in within 14 days.");
    reportHeldInvitations({ waiting: 3, sent: 2, expired: 1, at: 100 });
    expect(toast.success).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.info).toHaveBeenCalledWith("Invitations from your phone to 3 guests are waiting to be sent (the hourly or daily limit is reached).");
    reportHeldInvitations({ waiting: 0, sent: 1, expired: 0, at: 200 });
    expect(toast.success).toHaveBeenCalledTimes(2);
  });

  it("says nothing when nothing waited", () => {
    reportHeldInvitations({ waiting: 0, sent: 0, expired: 0, at: 0 });
    reportHeldInvitations(undefined);
    expect(toast.success).not.toHaveBeenCalled();
    expect(toast.info).not.toHaveBeenCalled();
  });

  it("asks the server to send them and stays quiet when it refuses (the demo)", async () => {
    api.post.mockResolvedValueOnce({ waiting: 0, sent: 1, expired: 0, at: 300 });
    await sendHeldInvitations();
    expect(api.post).toHaveBeenCalledWith("/calendar/scheduling/held", {});
    expect(toast.success).toHaveBeenCalledTimes(1);
    api.post.mockRejectedValueOnce(new Error("refused"));
    await sendHeldInvitations();
    expect(toast.success).toHaveBeenCalledTimes(1);
    expect(toast.error).not.toHaveBeenCalled();
  });
});
