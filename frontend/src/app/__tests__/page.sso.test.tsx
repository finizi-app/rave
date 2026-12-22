import { screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { renderWithIntl } from "@/test/intl";

const { apiGet } = vi.hoisted(() => ({ apiGet: vi.fn() }));

vi.mock("next/navigation", () => ({ useRouter: () => ({ replace: vi.fn(), push: vi.fn() }), useSearchParams: () => new URLSearchParams(window.location.search) }));
vi.mock("@/lib/api", () => ({
  apiPost: vi.fn(),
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

afterEach(() => {
  apiGet.mockReset();
  window.history.replaceState(null, "", "/");
});

describe("SSO on the sign-in page", () => {
  it("offers the enabled providers beside the password form", async () => {
    apiGet.mockImplementation(async (path: string) => {
      if (path === "/auth/providers") return { providers: [{ id: "example", display_name: "Example" }] };
      if (path === "/health") return { capabilities: [] };
      throw new Error(`unexpected GET ${path}`);
    });
    renderWithIntl(<Home />, { wrapper });
    expect(await screen.findByRole("button", { name: "Continue with Example" })).toBeTruthy();
    expect(screen.getByLabelText("Email address")).toBeTruthy();
  });

  it("shows a failed SSO sign-in and removes it from the address", async () => {
    apiGet.mockImplementation(async (path: string) => {
      if (path === "/auth/providers") return { providers: [] };
      if (path === "/health") return { capabilities: [] };
      throw new Error(`unexpected GET ${path}`);
    });
    window.history.replaceState(null, "", "/?sso_login=unlinked&provider=example");
    renderWithIntl(<Home />, { wrapper });
    expect(
      await screen.findByText("That SSO account is not linked to a Rave account. Sign in with your password and connect it under Settings → Security."),
    ).toBeTruthy();
    expect(window.location.search).toBe("");
  });
});
