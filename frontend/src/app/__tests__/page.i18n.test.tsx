import { fireEvent, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { renderWithIntl } from "@/test/intl";
import { ApiRequestError } from "@/lib/apiErrors";

const { apiPost } = vi.hoisted(() => ({ apiPost: vi.fn() }));

vi.mock("next/navigation", () => ({ useRouter: () => ({ replace: vi.fn(), push: vi.fn() }), useSearchParams: () => new URLSearchParams(window.location.search) }));
vi.mock("@/lib/api", () => ({
  apiPost,
  apiGet: vi.fn(async () => ({ capabilities: [], providers: [] })),
  fetchAccounts: vi.fn(async () => ({ accounts: [] })),
}));
vi.mock("@/hooks/useUrlSync", () => ({ applyViewFromHash: vi.fn() }));
vi.mock("@/lib/persistCache", () => ({ dropCache: vi.fn() }));

import Home from "../page";

function wrapper({ children }: { children: ReactNode }) {
  return <QueryClientProvider client={new QueryClient()}>{children}</QueryClientProvider>;
}

async function toPasswordStep() {
  renderWithIntl(<Home />, { locale: "sv", wrapper });
  expect(await screen.findByText("Välkommen tillbaka")).toBeTruthy();
  expect(screen.getByText("Logga in på ditt konto")).toBeTruthy();
  expect(screen.getByText("Ange din e-postadress för att fortsätta")).toBeTruthy();
  fireEvent.change(screen.getByLabelText("E-postadress"), { target: { value: "anna@example.com" } });
  fireEvent.click(screen.getByRole("button", { name: "Fortsätt" }));
  // No WebAuthn in jsdom: straight to the password.
  await screen.findByLabelText("Lösenord");
  fireEvent.change(screen.getByLabelText("Lösenord"), { target: { value: "secret" } });
}

afterEach(() => apiPost.mockReset());

describe("Login page in Swedish", () => {
  it("shows the password step and a wrong password in Swedish", async () => {
    apiPost.mockImplementation(async () => {
      throw new ApiRequestError({ code: "INVALID_CREDENTIALS", message: "Invalid credentials", status: 401 });
    });
    await toPasswordStep();
    expect(screen.getByText("anna@example.com")).toBeTruthy();
    expect(screen.getByText(/Loggar in som/)).toBeTruthy();
    expect(screen.getByText("Håll mig inloggad")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Logga in" }));
    expect(await screen.findByText("Fel e-postadress eller lösenord")).toBeTruthy();
  });

  it("asks for the verification code, and a rejection is the password or the code", async () => {
    apiPost.mockResolvedValueOnce({ mfa_required: true, mfa_type: "totp" });
    await toPasswordStep();
    fireEvent.click(screen.getByRole("button", { name: "Logga in" }));
    expect(await screen.findByText("Tvåstegsverifiering")).toBeTruthy();
    expect(screen.getByText("Ange den sexsiffriga koden från din autentiseringsapp.")).toBeTruthy();
    expect(screen.getByText("Använd ett annat konto")).toBeTruthy();

    apiPost.mockImplementationOnce(async () => {
      throw new ApiRequestError({ code: "INVALID_CREDENTIALS", message: "Invalid credentials", status: 401 });
    });
    fireEvent.change(screen.getByLabelText("Verifieringskod"), { target: { value: "123456" } });
    fireEvent.click(screen.getByRole("button", { name: "Verifiera" }));
    expect(await screen.findByText("Fel lösenord eller verifieringskod")).toBeTruthy();
  });

  it("shows an unreachable mail server and a network failure in Swedish", async () => {
    apiPost.mockImplementationOnce(async () => {
      throw new ApiRequestError({ code: "SERVER_TIMEOUT", message: "Connection timed out", status: 503 });
    });
    await toPasswordStep();
    fireEvent.click(screen.getByRole("button", { name: "Logga in" }));
    expect(await screen.findByText("E-postservern svarade inte i tid")).toBeTruthy();

    apiPost.mockImplementationOnce(async () => {
      throw new TypeError("Failed to fetch");
    });
    fireEvent.click(screen.getByRole("button", { name: "Logga in" }));
    expect(await screen.findByText("Det gick inte att nå servern")).toBeTruthy();
    expect(screen.queryByText("E-postservern svarade inte i tid")).toBeNull();
  });
});
