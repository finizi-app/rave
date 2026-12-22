import { fireEvent, render as rtlRender, screen, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { AppearanceSettings } from "../AppearanceSettings";
import { getI18nState } from "@/lib/i18n/runtime";

const { mockUseDisplayPreferences, mockUseUpdateDisplayPreferences, mockMutate } = vi.hoisted(() => ({
  mockUseDisplayPreferences: vi.fn(),
  mockUseUpdateDisplayPreferences: vi.fn(),
  mockMutate: vi.fn(),
}));

vi.mock("@/hooks/useDisplayPreferences", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/useDisplayPreferences")>()),
  useDisplayPreferences: mockUseDisplayPreferences,
  useUpdateDisplayPreferences: mockUseUpdateDisplayPreferences,
}));

function render(ui: ReactElement) {
  return rtlRender(<QueryClientProvider client={new QueryClient()}>{ui}</QueryClientProvider>);
}

/** The Animations row. */
function animationsRow() {
  return within(document.getElementById("setting-animations") as HTMLElement);
}

describe("AppearanceSettings", () => {
  beforeEach(() => {
    mockMutate.mockReset();
    mockUseUpdateDisplayPreferences.mockReturnValue({ mutate: mockMutate });
    mockUseDisplayPreferences.mockReturnValue({
      isLoading: false,
      data: {
        density: "comfortable",
        theme: "system",
        language: "en",
        compose_format: "html",
        deep_index: false,
        animation_mode: "subtle",
        updated_at: "2026-03-14T00:00:00Z",
      },
    });
  });

  it("shows the existing animation mode selected", () => {
    render(<AppearanceSettings />);

    const subtleButton = animationsRow().getByRole("button", { name: "Subtle" });
    expect(subtleButton.getAttribute("aria-pressed")).toBe("true");
  });

  it("updates animation_mode when selecting each option", () => {
    render(<AppearanceSettings />);

    const options: Array<{ label: string; value: "rich" | "medium" | "subtle" | "off" }> = [
      { label: "Rich", value: "rich" },
      { label: "Medium", value: "medium" },
      { label: "Subtle", value: "subtle" },
      { label: "Off", value: "off" },
    ];

    for (const option of options) {
      fireEvent.click(animationsRow().getByRole("button", { name: option.label }));
      expect(mockMutate).toHaveBeenCalledWith(
        { animation_mode: option.value },
        expect.objectContaining({ onError: expect.any(Function) }),
      );
    }
  });

  it("resets only this tab's settings", () => {
    render(<AppearanceSettings />);

    fireEvent.click(screen.getByRole("button", { name: "Reset to defaults" }));

    expect(mockMutate).toHaveBeenCalledTimes(1);
    const [patch] = mockMutate.mock.calls[0];
    expect(patch).toEqual({
      density: "comfortable",
      theme: "system",
      language: "auto",
      animation_mode: null,
      palette: "rave",
      text_contrast: "standard",
      date_format: "browser",
      reading_pane_buttons: "auto",
    });
  });

  it("saves the reading pane buttons, Automatic when never chosen", () => {
    render(<AppearanceSettings />);
    const row = within(document.getElementById("setting-reading-buttons") as HTMLElement);
    expect(row.getByRole("button", { name: "Automatic" }).getAttribute("aria-pressed")).toBe("true");
    for (const [label, value] of [["Text on all", "text"], ["Icons only", "icons"], ["Automatic", "auto"]] as const) {
      fireEvent.click(row.getByRole("button", { name: label }));
      expect(mockMutate).toHaveBeenLastCalledWith({ reading_pane_buttons: value }, expect.objectContaining({ onError: expect.any(Function) }));
    }
  });

  it("switches text contrast at once with the palette kept, and saves it", () => {
    const { data } = mockUseDisplayPreferences();
    mockUseDisplayPreferences.mockReturnValue({ isLoading: false, data: { ...data, palette: "forest" } });
    render(<AppearanceSettings />);
    const row = within(document.getElementById("setting-text-contrast") as HTMLElement);
    expect(row.getByRole("button", { name: "Standard" }).getAttribute("aria-pressed")).toBe("true");
    const root = document.documentElement;

    fireEvent.click(row.getByRole("button", { name: "High" }));
    expect(mockMutate).toHaveBeenLastCalledWith({ text_contrast: "high" }, expect.objectContaining({ onError: expect.any(Function) }));
    expect(root.dataset.contrast).toBe("high");
    const highMuted = root.style.getPropertyValue("--muted-foreground");
    expect(root.style.getPropertyValue("--primary")).toMatch(/^hsl\(145 /); // forest's accent hue is kept

    fireEvent.click(row.getByRole("button", { name: "Standard" }));
    expect(mockMutate).toHaveBeenLastCalledWith({ text_contrast: "standard" }, expect.anything());
    expect(root.dataset.contrast).toBeUndefined();
    expect(root.style.getPropertyValue("--muted-foreground")).not.toBe(highMuted);
  });

  it("gives every searchable row of the tab its anchor id", () => {
    render(<AppearanceSettings />);
    for (const id of ["setting-theme", "setting-palette", "setting-text-contrast", "setting-density", "setting-reading-buttons", "setting-animations", "setting-language", "setting-date-format"]) {
      expect(document.getElementById(id)).not.toBeNull();
    }
  });

  it("switches the language at once and saves it", async () => {
    const { data } = mockUseDisplayPreferences();
    mockUseDisplayPreferences.mockReturnValue({ isLoading: false, data: { ...data, language: "auto" } });
    render(<AppearanceSettings />);
    const row = within(document.getElementById("setting-language") as HTMLElement);
    expect(row.getByRole("button", { name: "Automatic (English)" }).getAttribute("aria-pressed")).toBe("true");

    fireEvent.click(row.getByRole("button", { name: "Svenska" }));
    expect(mockMutate).toHaveBeenCalledWith({ language: "sv" }, expect.anything());
    // The Swedish messages load (a dynamic import), then the tab is redrawn in Swedish.
    expect(await screen.findByRole("heading", { name: "Utseende" })).toBeTruthy();
    expect(getI18nState().locale).toBe("sv");
    expect(document.documentElement.lang).toBe("sv");
  });
});
