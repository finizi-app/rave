import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { useEffect, useState } from "react";
import { renderWithIntl } from "@/test/intl";

const { apiGet, assign, nav } = vi.hoisted(() => {
  const listeners = new Set<() => void>();
  let current = "";
  const notify = () => listeners.forEach((listener) => listener());
  const set = (href: string) => {
    const url = new URL(href, "http://localhost");
    current = url.search;
    window.history.pushState(null, "", href);
    notify();
  };
  return {
    apiGet: vi.fn(),
    assign: vi.fn(),
    nav: {
      router: { replace: vi.fn(), push: vi.fn((href: string) => set(href)) },
      get: () => current,
      subscribe: (listener: () => void) => {
        listeners.add(listener);
        return () => {
          listeners.delete(listener);
        };
      },
      sync: () => {
        current = window.location.search;
        notify();
      },
      jump: set,
    },
  };
});

vi.mock("next/navigation", () => ({
  useRouter: () => nav.router,
  useSearchParams: () => {
    const [search, setSearch] = useState(nav.get());
    useEffect(() => nav.subscribe(() => setSearch(nav.get())), []);
    return new URLSearchParams(search);
  },
}));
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
  vi.useRealTimers();
  vi.unstubAllGlobals();
  apiGet.mockReset();
  assign.mockReset();
  nav.router.push.mockClear();
  window.history.replaceState(null, "", "/");
  nav.sync();
  sessionStorage.clear();
});

function server(providers: Array<{ id: string; display_name: string }>) {
  apiGet.mockImplementation(async (path: string) => {
    if (path === "/health") return { capabilities: [] };
    if (path === "/auth/providers") return { providers, ssoOnly: true };
    throw new Error(`unexpected ${path}`);
  });
}

describe("SSO-only sign-in page", () => {
  it("skips the login form and redirects to the only provider", async () => {
    vi.stubGlobal("location", { ...window.location, assign });
    server([{ id: "idp", display_name: "Example IdP" }]);
    renderWithIntl(<Home />, { wrapper });
    await waitFor(() => expect(assign).toHaveBeenCalledWith("/api/auth/oidc/idp/start"));
    expect(screen.queryByLabelText("Email address")).toBeNull();
  });

  it("shows the normal sign-in when the providers answer is slow, and still redirects when it arrives", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.stubGlobal("location", { ...window.location, assign });
    let answer: (value: unknown) => void = () => {};
    apiGet.mockImplementation((path: string) => {
      if (path === "/health") return Promise.resolve({ capabilities: [] });
      if (path === "/auth/providers") return new Promise((resolve) => (answer = resolve));
      return Promise.reject(new Error(`unexpected ${path}`));
    });
    renderWithIntl(<Home />, { wrapper });
    await act(async () => {
      vi.advanceTimersByTime(1000);
    });
    expect(screen.queryByLabelText("Email address")).toBeNull();
    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    expect(await screen.findByLabelText("Email address")).toBeTruthy();
    expect(assign).not.toHaveBeenCalled();
    await act(async () => {
      answer({ providers: [{ id: "idp", display_name: "Example IdP" }], ssoOnly: true });
    });
    await waitFor(() => expect(assign).toHaveBeenCalledWith("/api/auth/oidc/idp/start"));
  });

  it("shows only a provider choice when several are enabled", async () => {
    vi.stubGlobal("location", { ...window.location, assign });
    server([
      { id: "idp-a", display_name: "IdP A" },
      { id: "idp-b", display_name: "IdP B" },
    ]);
    renderWithIntl(<Home />, { wrapper });
    expect(await screen.findByRole("button", { name: "Continue with IdP A" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Continue with IdP B" })).toBeTruthy();
    expect(screen.queryByLabelText("Email address")).toBeNull();
    expect(assign).not.toHaveBeenCalled();
  });

  it("shows the signed-out page when signing out navigates to /?signed_out=1", async () => {
    vi.stubGlobal("location", { ...window.location, assign });
    let resolveProviders: (() => void) | undefined;
    apiGet.mockImplementation((path: string) => {
      if (path === "/health") return Promise.resolve({ capabilities: [] });
      if (path === "/auth/providers") {
        return new Promise((resolve) => {
          resolveProviders = () => resolve({ providers: [{ id: "idp", display_name: "Example IdP" }], ssoOnly: true });
        });
      }
      return Promise.reject(new Error(`unexpected ${path}`));
    });
    // Mount at "/" first, as Next renders the page before updating the URL on
    // a client-side sign-out navigation.
    renderWithIntl(<Home />, { wrapper });
    await waitFor(() => expect(resolveProviders).toBeDefined());
    act(() => nav.router.push("/?signed_out=1"));
    act(() => resolveProviders?.());
    expect(await screen.findByText("You are signed out")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Continue with Example IdP" })).toBeTruthy();
    expect(screen.queryByLabelText("Email address")).toBeNull();
    expect(assign).not.toHaveBeenCalled();
  });

  it("shows the provider button instead of redirecting in a loop when the last attempt failed", async () => {
    vi.stubGlobal("location", { ...window.location, assign });
    sessionStorage.setItem("rave-sso-redirect", JSON.stringify({ count: 1, at: Date.now() }));
    server([{ id: "idp", display_name: "Example IdP" }]);
    renderWithIntl(<Home />, { wrapper });
    const retry = await screen.findByRole("button", { name: "Try again with SSO" });
    expect(assign).not.toHaveBeenCalled();
    fireEvent.click(retry);
    expect(assign).toHaveBeenCalledWith("/api/auth/oidc/idp/start");
    expect(sessionStorage.getItem("rave-sso-redirect")).toBeNull();
  });

  it("shows a signed-out page when mounted with signed_out already in the URL", async () => {
    window.history.replaceState(null, "", "/?signed_out=1");
    nav.sync();
    vi.stubGlobal("location", { ...window.location, assign });
    server([{ id: "idp", display_name: "Example IdP" }]);
    renderWithIntl(<Home />, { wrapper });
    expect(await screen.findByText("You are signed out")).toBeTruthy();
    expect(assign).not.toHaveBeenCalled();
  });
});
