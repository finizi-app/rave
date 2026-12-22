import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";

const api = vi.hoisted(() => ({
  chosen: null as string | null,
  apiGet: vi.fn(),
  apiPut: vi.fn(),
  apiPost: vi.fn(),
  apiDelete: vi.fn(),
}));
vi.mock("@/lib/api", () => api);

import { ContactsSettings } from "../ContactsSettings";

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

beforeEach(() => {
  api.chosen = null;
  api.apiGet.mockImplementation(async () => ({ phone_country: { chosen: api.chosen, guessed: "46" } }));
  api.apiPut.mockImplementation(async (_path: string, body: { phone_country: string | null }) => {
    api.chosen = body.phone_country;
    return { phone_country: { chosen: api.chosen, guessed: "46" } };
  });
});

describe("ContactsSettings", () => {
  it("shows the guessed country code and saves a chosen one", async () => {
    render(<ContactsSettings />, { wrapper });
    expect(await screen.findByText(/Guessed from your contacts: \+46/)).toBeTruthy();
    const input = screen.getByRole("textbox", { name: "Default country code" }) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "4a" } });
    expect(screen.getByText("1 to 3 digits, such as 46")).toBeTruthy();
    fireEvent.change(input, { target: { value: "+358" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.apiPut).toHaveBeenCalledWith("/contacts/settings", { phone_country: "358" }));
    // Back to guessing.
    fireEvent.click(await screen.findByRole("button", { name: "Guess from my contacts" }));
    await waitFor(() => expect(api.apiPut).toHaveBeenLastCalledWith("/contacts/settings", { phone_country: null }));
  });
});
