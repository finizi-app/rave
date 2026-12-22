import { fireEvent, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { renderWithIntl } from "@/test/intl";

const { apiPost } = vi.hoisted(() => ({ apiPost: vi.fn() }));

vi.mock("next/navigation", () => ({ useRouter: () => ({ replace: vi.fn(), push: vi.fn() }), useSearchParams: () => new URLSearchParams(window.location.search) }));
vi.mock("@/lib/api", () => ({
  apiPost,
  apiGet: vi.fn(async () => ({ capabilities: [] })),
  fetchAccounts: vi.fn(async () => ({ accounts: [] })),
}));
vi.mock("@/hooks/useUrlSync", () => ({ applyViewFromHash: vi.fn() }));
vi.mock("@/lib/persistCache", () => ({ dropCache: vi.fn() }));
vi.mock("@/lib/webauthn", () => ({
  webauthnAvailable: () => false,
  prepareRequestOptions: (o: unknown) => o,
  serializeAssertion: (c: unknown) => c,
  answerSecondFactor: vi.fn(),
}));

import Home from "../page";
import { AddAccountModal } from "@/components/accounts/AddAccountModal";

function wrapper({ children }: { children: ReactNode }) {
  return <QueryClientProvider client={new QueryClient()}>{children}</QueryClientProvider>;
}

afterEach(() => apiPost.mockReset());

/** A text field with the email keyboard: no browser "@" check, no capitals or corrections. */
function expectLoginField(field: HTMLElement) {
  expect(field.getAttribute("type")).toBe("text");
  expect(field.getAttribute("inputmode")).toBe("email");
  expect(field.getAttribute("autocomplete")).toBe("username");
  expect(field.getAttribute("autocapitalize")).toBe("none");
  expect(field.getAttribute("spellcheck")).toBe("false");
}

describe("the sign-in login field", () => {
  it("takes a login without @ (LOGIN_REQUIRE_ADDRESS=false)", async () => {
    renderWithIntl(<Home />, { wrapper });
    const field = await screen.findByLabelText("Email address");
    expectLoginField(field);

    fireEvent.change(field, { target: { value: "anna.example" } });
    expect((field as HTMLInputElement).checkValidity()).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    // On to the password step with the bare login.
    expect(await screen.findByLabelText("Password")).toBeTruthy();
  });

  it("is the same in Add account", async () => {
    renderWithIntl(<AddAccountModal open onClose={vi.fn()} />, { wrapper });
    const field = await screen.findByLabelText("Email address");
    expectLoginField(field);
    fireEvent.change(field, { target: { value: "anna" } });
    fireEvent.change(screen.getByLabelText("Password"), { target: { value: "pw" } });
    apiPost.mockResolvedValueOnce({ account: { id: "acc2" } });
    fireEvent.submit(field.closest("form")!);
    await waitFor(() => expect(apiPost).toHaveBeenCalled());
    expect(apiPost.mock.calls[0][1]).toMatchObject({ email: "anna" });
  });
});

