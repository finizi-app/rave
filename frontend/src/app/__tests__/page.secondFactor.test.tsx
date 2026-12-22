import { fireEvent, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { renderWithIntl } from "@/test/intl";
import { ApiRequestError } from "@/lib/apiErrors";

const { apiPost, push, answerSecondFactor } = vi.hoisted(() => ({
  apiPost: vi.fn(),
  push: vi.fn(),
  answerSecondFactor: vi.fn(),
}));

vi.mock("next/navigation", () => ({ useRouter: () => ({ replace: vi.fn(), push }), useSearchParams: () => new URLSearchParams(window.location.search) }));
vi.mock("@/lib/api", () => ({
  apiPost,
  apiGet: vi.fn(async () => ({ capabilities: [] })),
  fetchAccounts: vi.fn(async () => ({ accounts: [] })),
}));
vi.mock("@/hooks/useUrlSync", () => ({ applyViewFromHash: vi.fn() }));
vi.mock("@/lib/persistCache", () => ({ dropCache: vi.fn() }));
vi.mock("@/lib/webauthn", () => ({
  webauthnAvailable: () => true,
  prepareRequestOptions: (o: unknown) => o,
  serializeAssertion: (c: unknown) => c,
  answerSecondFactor,
}));

import Home from "../page";

const CHALLENGE = { nonce: "n1", options: { publicKey: { challenge: "AQ", userVerification: "preferred" } } };
const PASSKEY_AND_TOTP = { mfa_required: true, mfa_type: "passkey", mfa_methods: ["passkey", "totp"], passkey: CHALLENGE };

function wrapper({ children }: { children: ReactNode }) {
  return <QueryClientProvider client={new QueryClient()}>{children}</QueryClientProvider>;
}

/** Email, the passwordless attempt declined, then the password. */
async function toPasswordStep() {
  renderWithIntl(<Home />, { wrapper });
  fireEvent.change(await screen.findByLabelText("Email address"), { target: { value: "anna@example.com" } });
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  fireEvent.change(await screen.findByLabelText("Password"), { target: { value: "secret" } });
}

beforeEach(() => {
  // The passwordless attempt on the email step: no passkey answers.
  Object.defineProperty(navigator, "credentials", {
    configurable: true,
    value: { get: vi.fn(async () => Promise.reject(new Error("NotAllowedError"))) },
  });
  apiPost.mockImplementation(async (path: string) => {
    if (path === "/auth/mfa/passkey/login/begin") return { nonce: "n0", options: { publicKey: { challenge: "AA" } } };
    throw new Error(`unexpected ${path}`);
  });
});

afterEach(() => {
  apiPost.mockReset();
  push.mockReset();
  answerSecondFactor.mockReset();
});

const loginCalls = () => apiPost.mock.calls.filter(([path]) => path === "/auth/login");

describe("sign-in with a passkey as the second step", () => {
  it("confirms with the passkey after the password", async () => {
    await toPasswordStep();
    apiPost.mockResolvedValueOnce(PASSKEY_AND_TOTP).mockResolvedValueOnce({ account: { id: "acc1" } });
    answerSecondFactor.mockResolvedValueOnce({ nonce: "n1", credential: { id: "cred" } });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(() => expect(push).toHaveBeenCalled());
    expect(answerSecondFactor.mock.calls[0][0]).toEqual(CHALLENGE);
    const [first, second] = loginCalls();
    expect(first[1]).toMatchObject({ email: "anna@example.com", password: "secret" });
    expect(first[1]).not.toHaveProperty("passkey_assertion");
    expect(second[1]).toMatchObject({
      email: "anna@example.com",
      password: "secret",
      passkey_assertion: { nonce: "n1", credential: { id: "cred" } },
    });
  });

  it("offers to try again or use the authenticator app when the passkey is not used", async () => {
    await toPasswordStep();
    apiPost.mockResolvedValueOnce(PASSKEY_AND_TOTP);
    answerSecondFactor.mockRejectedValueOnce(new Error("NotAllowedError"));
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    expect(await screen.findByText("The passkey was not used. Try again, or choose another way below.")).toBeTruthy();
    expect(screen.getByText("Confirm your sign-in with your passkey.")).toBeTruthy();

    // Try again: a fresh challenge from the server.
    apiPost.mockResolvedValueOnce({ ...PASSKEY_AND_TOTP, passkey: { ...CHALLENGE, nonce: "n2" } });
    apiPost.mockImplementationOnce(async () => {
      throw new ApiRequestError({ code: "INVALID_CREDENTIALS", message: "Invalid credentials", status: 401 });
    });
    answerSecondFactor.mockResolvedValueOnce({ nonce: "n2", credential: {} });
    fireEvent.click(screen.getByRole("button", { name: "Use passkey" }));
    expect(await screen.findByText("Wrong password, or the passkey was not accepted")).toBeTruthy();
    expect(answerSecondFactor.mock.calls.at(-1)?.[0]).toMatchObject({ nonce: "n2" });

    // The authenticator app instead.
    fireEvent.click(screen.getByRole("button", { name: "Use the authenticator app instead" }));
    const code = await screen.findByLabelText("Verification code");
    expect(screen.getByRole("button", { name: "Use a passkey instead" })).toBeTruthy();
    apiPost.mockResolvedValueOnce({ account: { id: "acc1" } });
    fireEvent.change(code, { target: { value: "123456" } });
    fireEvent.click(screen.getByRole("button", { name: "Verify" }));
    await waitFor(() => expect(push).toHaveBeenCalled());
    expect(loginCalls().at(-1)?.[1]).toMatchObject({ totp_code: "123456" });
  });

  it("asks for the code when the account has TOTP only", async () => {
    await toPasswordStep();
    apiPost.mockResolvedValueOnce({ mfa_required: true, mfa_type: "totp", mfa_methods: ["totp"] });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(await screen.findByLabelText("Verification code")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Use a passkey instead" })).toBeNull();
    expect(answerSecondFactor).not.toHaveBeenCalled();
  });
});
