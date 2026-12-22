import { fireEvent, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { renderWithIntl } from "@/test/intl";
import { ApiRequestError } from "@/lib/apiErrors";

const { apiPost, apiGet, router } = vi.hoisted(() => ({
  apiPost: vi.fn(),
  apiGet: vi.fn(),
  // One router, as Next.js gives: the page checks the server again when it changes.
  router: { replace: vi.fn(), push: vi.fn() },
}));

vi.mock("next/navigation", () => ({ useRouter: () => router, useSearchParams: () => new URLSearchParams(window.location.search) }));
vi.mock("@/lib/api", () => ({
  apiPost,
  apiGet,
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

function wrapper({ children }: { children: ReactNode }) {
  return <QueryClientProvider client={new QueryClient()}>{children}</QueryClientProvider>;
}

/** A server with a user directory (capability `admin`) and `/setup` answering `setup`. */
function server(setup: unknown, capabilities = ["admin"]) {
  apiGet.mockImplementation(async (path: string) => {
    if (path === "/health") return { capabilities };
    if (path === "/setup") return setup;
    throw new Error(`unexpected GET ${path}`);
  });
}

const NEEDED = { needed: true, passwordMinLength: 10, loginRequireAddress: false };

function setupError(code: string, status: number) {
  return new ApiRequestError({ code, message: code, status }, status);
}

function fill(code: string, login: string, password: string, confirm = password) {
  fireEvent.change(screen.getByLabelText("Setup code"), { target: { value: code } });
  fireEvent.change(screen.getByLabelText("Login"), { target: { value: login } });
  fireEvent.change(screen.getByLabelText("Password"), { target: { value: password } });
  fireEvent.change(screen.getByLabelText("Confirm password"), { target: { value: confirm } });
}

const submit = () => screen.getByRole("button", { name: "Create administrator" }) as HTMLButtonElement;

afterEach(() => {
  apiPost.mockReset();
  apiGet.mockReset();
});

describe("the first-run page", () => {
  it("is shown instead of the sign-in, makes the administrator, then signs in", async () => {
    server(NEEDED);
    renderWithIntl(<Home />, { wrapper });
    expect(await screen.findByText("Create the first administrator")).toBeTruthy();
    expect(screen.queryByText("Welcome back")).toBeNull();
    expect(screen.getByText(/container log/)).toBeTruthy();

    // The rules before anything is sent: length and the confirmation.
    fill("abcd-efgh", "anna@example.com", "short");
    expect(submit().disabled).toBe(true);
    expect(screen.getByText("At least 10 characters.").className).toContain("destructive");
    fill("abcd-efgh", "anna@example.com", "a long password", "a long passwort");
    expect(screen.getByText("The passwords do not match")).toBeTruthy();
    expect(submit().disabled).toBe(true);

    // A wrong code: said, and nothing else happens.
    fill("abcd-efgh", "anna@example.com", "a long password");
    expect(submit().disabled).toBe(false);
    apiPost.mockRejectedValueOnce(setupError("SETUP_CODE_INVALID", 403));
    fireEvent.click(submit());
    expect(await screen.findByText(/not the setup code/)).toBeTruthy();
    expect(apiPost).toHaveBeenCalledWith("/setup", { code: "abcd-efgh", login: "anna@example.com", password: "a long password" });

    // The right one: on to the sign-in, login and password filled in.
    fill(" wxyz-2345 ", "anna@example.com", "a long password");
    apiPost.mockResolvedValueOnce({ login: "anna@example.com" });
    fireEvent.click(submit());
    expect(await screen.findByText("anna@example.com is the administrator. Sign in with the new password.")).toBeTruthy();
    expect(apiPost.mock.calls[1][1]).toMatchObject({ code: "wxyz-2345" });
    expect((screen.getByLabelText("Password") as HTMLInputElement).value).toBe("a long password");
    expect(screen.getByRole("button", { name: "Sign in" })).toBeTruthy();
  });

  it("shows the server's refusals in words", async () => {
    server(NEEDED);
    renderWithIntl(<Home />, { wrapper });
    await screen.findByText("Create the first administrator");
    fill("abcd", "anna", "a long password");
    apiPost.mockRejectedValueOnce(setupError("SETUP_LOGIN_NOT_ADMIN", 400));
    fireEvent.click(submit());
    expect(await screen.findByText(/RAVE_ADMINS is set/)).toBeTruthy();
    apiPost.mockRejectedValueOnce(setupError("INVALID_NEW_PASSWORD", 400));
    fireEvent.click(submit());
    expect(await screen.findByText("The password must be at least 10 characters long")).toBeTruthy();
    apiPost.mockRejectedValueOnce(
      new ApiRequestError({ code: "SETUP_RECORD_FAILED", message: "x", status: 500, detail: "anna" }, 500),
    );
    fireEvent.click(submit());
    expect(await screen.findByText(/Set RAVE_ADMINS=anna in Rave's settings/)).toBeTruthy();
  });

  it("asks for an address with LOGIN_REQUIRE_ADDRESS", async () => {
    server({ ...NEEDED, loginRequireAddress: true });
    renderWithIntl(<Home />, { wrapper });
    expect(await screen.findByText("An email address such as you@example.com.")).toBeTruthy();
  });

  it("goes to the sign-in when someone else was quicker", async () => {
    server(NEEDED);
    renderWithIntl(<Home />, { wrapper });
    await screen.findByText("Create the first administrator");
    fill("abcd", "anna@example.com", "a long password");
    apiPost.mockRejectedValueOnce(setupError("SETUP_CLOSED", 410));
    fireEvent.click(submit());
    expect(await screen.findByText("The first administrator exists already. Sign in.")).toBeTruthy();
    expect(screen.getByText("Welcome back")).toBeTruthy();
  });

  it("is not shown when the server has users", async () => {
    server({ needed: false, passwordMinLength: 8, loginRequireAddress: false });
    renderWithIntl(<Home />, { wrapper });
    expect(await screen.findByText("Welcome back")).toBeTruthy();
    expect(screen.queryByText("Create the first administrator")).toBeNull();
  });

  it("is never asked for without a user directory (nor in the demo, which has none)", async () => {
    server(NEEDED, []);
    renderWithIntl(<Home />, { wrapper });
    expect(await screen.findByText("Welcome back")).toBeTruthy();
    await waitFor(() => expect(apiGet).toHaveBeenCalledWith("/health"));
    expect(apiGet).not.toHaveBeenCalledWith("/setup");
  });
});
