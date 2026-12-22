import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { ChatSuggestion, ChatSuggestionsView } from "@/types/contact";

const api = vi.hoisted(() => ({
  apiGet: vi.fn(async () => ({})),
  apiPost: vi.fn<(path: string, body: unknown) => Promise<unknown>>(async () => ({})),
  apiDelete: vi.fn<(path: string, body?: unknown) => Promise<unknown>>(async () => ({})),
  apiPut: vi.fn(async () => ({})),
  apiLinkUrl: (p: string) => `/api${p}`,
}));
vi.mock("@/lib/api", () => api);
const toast = vi.hoisted(() => Object.assign(vi.fn(), { success: vi.fn(), error: vi.fn() }));
vi.mock("sonner", () => ({ toast }));

import { ChatSuggestions, byPerson } from "../ChatSuggestions";

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

const wa = "@whatsapp_46700000001:chat.example.com";
const slack = "@slack_t1-u1:chat.example.com";

function suggestion(user_id: string, name: string, network: string, contact: string, extra: Partial<ChatSuggestion> = {}): ChatSuggestion {
  return {
    person: { user_id, name, network },
    contact: { id: contact.toLowerCase().replace(/ /g, "-"), name: contact, email: "" },
    score: 50,
    certain: false,
    reasons: ["same_name"],
    ...extra,
  };
}

let view: ChatSuggestionsView;

beforeEach(() => {
  vi.clearAllMocks();
  view = {
    available: true,
    suggestions: [
      suggestion(wa, "Mamma", "whatsapp", "Anna Berg", { score: 90, certain: true, reasons: ["same_phone"] }),
      suggestion(slack, "Sara Holm", "slack", "Sara Holm"),
      suggestion(slack, "Sara Holm", "slack", "Sara Holmberg", { reasons: ["similar_name"] }),
    ],
    dismissed: [{ user_id: "@telegram_5:chat.example.com", name: "Bo", contact_id: "bo", contact: { id: "bo", name: "Bo Ek", email: "" }, created_at: 1 }],
    links: [{ id: 4, created_at: 1, batch: null, user_id: "@carl:example.org", name: "Carl", contact: { id: "c", name: "Carl Lind", email: "" }, state: "done", can_undo: true }],
  };
});

describe("ChatSuggestions", () => {
  it("lists each person once with the contacts they may be and why", () => {
    expect(byPerson(view.suggestions).map((l) => l.length)).toEqual([1, 2]);
    render(<ChatSuggestions view={view} />, { wrapper });
    expect(screen.getByText("People in chats who look like a contact (2)")).toBeTruthy();
    const people = screen.getAllByTestId("chat-suggestion");
    expect(people).toHaveLength(2);
    expect(within(people[0]).getByText("Mamma")).toBeTruthy();
    expect(within(people[0]).getByText("Certain")).toBeTruthy();
    expect(within(people[0]).getByText("Same phone number")).toBeTruthy();
    expect(within(people[1]).getByText("Sara Holmberg")).toBeTruthy();
    expect(within(people[1]).queryByText("Certain")).toBeNull();
  });

  it("links one person, with Undo in the toast", async () => {
    api.apiPost.mockResolvedValueOnce({ batch: null, results: [{ user_id: slack, contact_id: "sara-holm", id: 9 }] });
    render(<ChatSuggestions view={view} />, { wrapper });
    const sara = screen.getAllByTestId("chat-suggestion")[1];
    fireEvent.click(within(sara).getAllByText("Link")[0]);
    await waitFor(() =>
      expect(api.apiPost).toHaveBeenCalledWith("/contacts/chat-suggestions/link", { links: [{ user_id: slack, contact_id: "sara-holm", name: "Sara Holm" }] }),
    );
    await waitFor(() => expect(toast.success).toHaveBeenCalled());
    const [text, opts] = toast.success.mock.calls[0] as [string, { action: { onClick: () => void } }];
    expect(text).toBe("Sara Holm linked to Sara Holm");
    opts.action.onClick();
    await waitFor(() => expect(api.apiPost).toHaveBeenCalledWith("/contacts/chat-links/9/undo", {}));
  });

  it("links all certain ones in one go", async () => {
    api.apiPost.mockResolvedValueOnce({ batch: "run", results: [{ user_id: wa, contact_id: "anna-berg", id: 1 }] });
    render(<ChatSuggestions view={view} />, { wrapper });
    fireEvent.click(screen.getByText("Link all certain (1)"));
    await waitFor(() =>
      expect(api.apiPost).toHaveBeenCalledWith("/contacts/chat-suggestions/link", { links: [{ user_id: wa, contact_id: "anna-berg", name: "Mamma" }] }),
    );
    await waitFor(() => expect(toast.success).toHaveBeenCalledWith("Linked 1 person", expect.anything()));
  });

  it("remembers Not the same, and undoes it and a recent link", async () => {
    render(<ChatSuggestions view={view} />, { wrapper });
    const mamma = screen.getAllByTestId("chat-suggestion")[0];
    fireEvent.click(within(mamma).getByText("Not the same"));
    await waitFor(() =>
      expect(api.apiPost).toHaveBeenCalledWith("/contacts/chat-suggestions/dismiss", { user_id: wa, contact_id: "anna-berg", name: "Mamma" }),
    );
    fireEvent.click(screen.getByText("Not the same (1)"));
    expect(screen.getByText("Bo → Bo Ek")).toBeTruthy();
    fireEvent.click(screen.getByText("Undo"));
    await waitFor(() =>
      expect(api.apiDelete).toHaveBeenCalledWith("/contacts/chat-suggestions/dismiss", { user_id: "@telegram_5:chat.example.com", contact_id: "bo" }),
    );
    fireEvent.click(screen.getByText("Recent links (1)"));
    const row = screen.getByTestId("chat-link-log");
    expect(within(row).getByText("Carl → Carl Lind")).toBeTruthy();
    fireEvent.click(within(row).getByText("Undo"));
    await waitFor(() => expect(api.apiPost).toHaveBeenCalledWith("/contacts/chat-links/4/undo", {}));
  });

  it("shows nothing without anything to show", () => {
    const { container } = render(<ChatSuggestions view={{ available: false, suggestions: [], dismissed: [], links: [] }} />, { wrapper });
    expect(container.innerHTML).toBe("");
  });
});
