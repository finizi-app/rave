import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { mockUiState, openComposeFromMailto } = vi.hoisted(() => ({
  mockUiState: {
    theme: "light" as "light" | "dark" | "system",
    effectiveAnimationMode: "medium" as "rich" | "medium" | "subtle" | "off",
  },
  openComposeFromMailto: vi.fn(() => true),
}));

vi.mock("@/stores/useUiStore", () => ({
  useUiStore: (selector: (state: typeof mockUiState) => unknown) => selector(mockUiState),
}));

vi.mock("@/hooks/usePgp", () => ({
  useServerCapability: () => false,
}));

vi.mock("@/hooks/useMailtoLaunch", () => ({ openComposeFromMailto }));

import { EmailRenderer } from "../EmailRenderer";

const BODY = [
  "Hi Anna,",
  "",
  "the agenda is at https://example.com/agenda?id=7. Questions to bo@example.org.",
  "> On Monday someone wrote:",
  "> see www.example.net",
  '<script>alert("x")</script>',
].join("\n");

describe("EmailRenderer: links in plain text", () => {
  beforeEach(() => {
    openComposeFromMailto.mockClear();
    if (!window.matchMedia) {
      Object.defineProperty(window, "matchMedia", {
        writable: true,
        value: vi.fn().mockImplementation(() => ({ matches: false, addEventListener: vi.fn(), removeEventListener: vi.fn() })),
      });
    }
  });

  for (const mode of ["off", "subtle", "medium", "rich"] as const) {
    it(`links web addresses like HTML mail does (${mode})`, () => {
      mockUiState.effectiveAnimationMode = mode;
      const { container } = render(<EmailRenderer html={null} text={BODY} />);
      const web = screen.getByRole("link", { name: "https://example.com/agenda?id=7" });
      expect(web.getAttribute("href")).toBe("https://example.com/agenda?id=7");
      expect(web.getAttribute("target")).toBe("_blank");
      expect(web.getAttribute("rel")).toBe("noopener noreferrer");
      expect(screen.getByRole("link", { name: "www.example.net" }).getAttribute("href")).toBe("https://www.example.net/");
      // The text reads as before, quoted lines and all, and markup stays text.
      expect(container.querySelector("pre")?.textContent).toBe(BODY);
      expect(container.querySelector("script")).toBeNull();
    });
  }

  it("strips meta refresh from mail HTML even when remote content is allowed", () => {
    const { container } = render(
      <EmailRenderer
        html={'<html><head><meta http-equiv="refresh" content="0;url=https://evil.example/"></head><body><p>Hi</p></body></html>'}
        text={null}
        blockRemoteResources={false}
      />,
    );
    const srcdoc = container.querySelector("iframe")?.getAttribute("srcdoc") ?? "";
    expect(srcdoc).not.toMatch(/http-equiv=["']?\s*refresh/i);
    expect(srcdoc).toContain("Hi");
  });

  it("starts a new message in Rave for an address", () => {
    render(<EmailRenderer html={null} text={BODY} />);
    const mail = screen.getByRole("link", { name: "bo@example.org" });
    expect(mail.getAttribute("href")).toBe("mailto:bo@example.org");
    expect(mail.getAttribute("target")).toBeNull();
    const click = new MouseEvent("click", { bubbles: true, cancelable: true });
    fireEvent(mail, click);
    expect(openComposeFromMailto).toHaveBeenCalledWith("mailto:bo@example.org");
    expect(click.defaultPrevented).toBe(true);
  });
});
