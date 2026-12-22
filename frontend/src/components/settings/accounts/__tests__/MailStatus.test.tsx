import { fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { describe, expect, it } from "vitest";
import { useUiStore } from "@/stores/useUiStore";
import type { FetchAccount } from "@/hooks/useFetchAccounts";
import { MailStatus } from "../MailStatus";

const account = {
  id: 5,
  name: "Work",
  enabled: true,
  last_ok_at: null,
  fetched_today: 0,
  backfill_pending: false,
  not_delivered: 0,
  last_not_delivered: null,
} as unknown as FetchAccount;

describe("MailStatus", () => {
  it("links the account to the Activity log filtered to it", () => {
    useUiStore.setState({ viewMode: "settings", settingsTab: "accounts", settingsQuery: "" });
    render(
      <QueryClientProvider client={new QueryClient()}>
        <MailStatus mail={account} />
      </QueryClientProvider>,
    );
    const link = screen.getByTestId("activity-link-5");
    expect(link.getAttribute("href")).toBe("#/settings/activity?source=account:5");
    fireEvent.click(link);
    expect(useUiStore.getState()).toMatchObject({ settingsTab: "activity", settingsQuery: "source=account:5" });
  });
});
