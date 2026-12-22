import { readFileSync } from "node:fs";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  CONTRAST_TARGETS,
  HOVER_SURFACES,
  PALETTES,
  PALETTE_BOOT_SCRIPT,
  PALETTE_STORAGE_KEY,
  RAVE_VARS,
  SURFACES,
  TEXT_TOKENS,
  applyPalette,
  contrastRatio,
  customParams,
  hexToHsl,
  paletteVars,
  type PaletteChoice,
  type TextContrast,
  type Tint,
} from "../palette";

describe("palette", () => {
  afterEach(() => {
    localStorage.clear();
    document.documentElement.removeAttribute("style");
    document.documentElement.removeAttribute("data-contrast");
    document.documentElement.classList.remove("dark");
  });

  it("leaves the default palette to the stylesheet", () => {
    expect(paletteVars({ palette: "rave", accent: "#000000", tint: "warm" })).toBeNull();
    expect(paletteVars({ palette: "rave", accent: "#000000", tint: "warm", contrast: "standard" })).toBeNull();
  });

  it("builds every variable for presets in light and dark", () => {
    const v = paletteVars({ palette: "nordic", accent: "#000000", tint: "warm" })!;
    for (const key of ["background", "foreground", "primary", "primary-foreground", "border", "sidebar"]) {
      expect(v.light[key]).toMatch(/^hsl\(/);
      expect(v.dark[key]).toMatch(/^hsl\(/);
    }
    expect(v.light.background).not.toEqual(v.dark.background);
  });

  it("keeps a custom accent readable", () => {
    expect(hexToHsl("#ff0000")).toMatchObject({ h: 0, s: 100, l: 50 });
    const pale = customParams("#fffaf0", "cool"); // almost white
    expect(pale.l).toBeLessThanOrEqual(54);
    const dark = customParams("#0a0a14", "neutral"); // almost black
    expect(dark.l).toBeGreaterThanOrEqual(36);
    expect(dark.ld).toBeGreaterThanOrEqual(56);
  });

  it("measures contrast as WCAG does", () => {
    expect(contrastRatio("hsl(0 0% 0%)", "hsl(0 0% 100%)")).toBeCloseTo(21, 5);
    expect(contrastRatio("hsl(0 0% 100%)", "hsl(0 0% 100%)")).toBe(1);
    // #767676 on white is the classic 4.54:1.
    expect(contrastRatio("hsl(0 0% 46.27%)", "hsl(0 0% 100%)")).toBeCloseTo(4.54, 2);
  });

  it("keeps RAVE_VARS equal to the stylesheet's own colours", () => {
    const css = readFileSync(path.resolve(__dirname, "../../app/globals.css"), "utf8");
    const block = (selector: string) => {
      const body = new RegExp(`\\n${selector.replace(".", "\\.")} \\{([^}]*)\\}`).exec(css)![1];
      return Object.fromEntries([...body.matchAll(/--([\w-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
    };
    const light = block(":root");
    const dark = block(".dark");
    for (const [k, v] of Object.entries(RAVE_VARS.light)) expect([k, light[k]]).toEqual([k, v]);
    for (const [k, v] of Object.entries(RAVE_VARS.dark)) expect([k, dark[k]]).toEqual([k, v]);
  });

  // Every palette, custom with accents across the colour wheel and every tone,
  // in light and dark, at both contrast levels.
  const ACCENTS = ["#d9772b", "#ffd400", "#00a000", "#00c8c8", "#1e40ff", "#8000ff", "#ff00aa", "#ff0000", "#808080", "#fffaf0", "#0a0a14"];
  const choices = PALETTES.flatMap(({ id }): { name: string; choice: PaletteChoice }[] =>
    id === "custom"
      ? ACCENTS.flatMap((accent) =>
          (["warm", "neutral", "cool"] as Tint[]).map((tint) => ({ name: `custom ${accent} ${tint}`, choice: { palette: id, accent, tint } })),
        )
      : [{ name: id, choice: { palette: id, accent: "#d9772b", tint: "warm" } }],
  );
  const varsFor = (choice: PaletteChoice, level: TextContrast) => paletteVars({ ...choice, contrast: level }) ?? RAVE_VARS;
  /** Lowest ratio of a text colour on the given surfaces. */
  const worst = (v: Record<string, string>, text: string, surfaces: readonly string[]) =>
    Math.min(...surfaces.map((s) => contrastRatio(v[text], v[s])));

  for (const level of ["standard", "high"] as TextContrast[]) {
    const target = CONTRAST_TARGETS[level];
    it(`gives readable text on every surface (${level})`, () => {
      const failures: string[] = [];
      const check = (what: string, ratio: number, min: number) => {
        if (ratio < min) failures.push(`${what}: ${ratio.toFixed(2)} < ${min}`);
      };
      for (const { name, choice } of choices) {
        const vars = varsFor(choice, level);
        for (const mode of ["light", "dark"] as const) {
          const v = vars[mode];
          const at = `${name} ${mode}`;
          check(`${at} muted-foreground`, worst(v, "muted-foreground", SURFACES), target.surface);
          check(`${at} muted-foreground on hover`, worst(v, "muted-foreground", HOVER_SURFACES), target.hover);
          for (const text of TEXT_TOKENS.filter((t) => t !== "muted-foreground")) {
            // The main text is AAA at both levels.
            check(`${at} ${text}`, worst(v, text, [...SURFACES, ...HOVER_SURFACES]), CONTRAST_TARGETS.high.surface);
          }
          if (level === "high") {
            check(`${at} primary as text`, worst(v, "primary", SURFACES), target.surface);
            check(`${at} text on primary`, contrastRatio(v.primary, v["primary-foreground"]), target.surface);
            check(`${at} text on sidebar-primary`, contrastRatio(v["sidebar-primary"], v["sidebar-primary-foreground"]), target.surface);
          }
        }
      }
      expect(failures).toEqual([]);
    });
  }

  it("keeps hues with high contrast, and the contrast preset as it is where it already reads", () => {
    for (const { choice } of choices) {
      const std = varsFor(choice, "standard");
      const high = varsFor(choice, "high");
      for (const mode of ["light", "dark"] as const) {
        for (const k of ["primary", "muted-foreground", "foreground", "background", "card"]) {
          expect(high[mode][k].split(" ")[0]).toBe(std[mode][k].split(" ")[0]);
        }
        expect(high[mode].background).toBe(std[mode].background);
      }
    }
    const std = paletteVars({ palette: "contrast", accent: "#000000", tint: "warm" })!;
    const high = paletteVars({ palette: "contrast", accent: "#000000", tint: "warm", contrast: "high" })!;
    expect(high.light).toEqual(std.light);
    // Dark: only the secondary text, which is 5.5:1 on the yellow-brown hover.
    expect({ ...high.dark, "muted-foreground": std.dark["muted-foreground"] }).toEqual(std.dark);
  });

  it("marks high contrast on <html> and for the next start", () => {
    const root = document.documentElement;
    applyPalette({ palette: "rave", accent: "#d9772b", tint: "warm", contrast: "high" });
    expect(root.dataset.contrast).toBe("high");
    expect(root.style.getPropertyValue("--muted-foreground")).toBe(paletteVars({ palette: "rave", accent: "#d9772b", tint: "warm", contrast: "high" })!.light["muted-foreground"]);
    expect(JSON.parse(localStorage.getItem(PALETTE_STORAGE_KEY)!).high).toBe(true);

    // The head script applies it before the app has loaded.
    root.removeAttribute("data-contrast");
    root.removeAttribute("style");
    localStorage.setItem("rav-theme", "light");
    new Function(PALETTE_BOOT_SCRIPT)();
    expect(root.dataset.contrast).toBe("high");
    expect(root.style.getPropertyValue("--muted-foreground")).not.toBe("");

    applyPalette({ palette: "rave", accent: "#d9772b", tint: "warm", contrast: "standard" });
    expect(root.dataset.contrast).toBeUndefined();
    expect(root.style.getPropertyValue("--muted-foreground")).toBe("");
    expect(localStorage.getItem(PALETTE_STORAGE_KEY)).toBeNull();
  });

  // CONTRAST_REPORT=1 prints the worst ratios per palette (for release notes and reviews).
  it.runIf(!!process.env.CONTRAST_REPORT)("reports the worst ratios", () => {
    const rows = [];
    for (const { name, choice } of choices.filter((c) => c.choice.palette !== "custom" || c.choice.accent === "#d9772b")) {
      for (const mode of ["light", "dark"] as const) {
        const row: Record<string, string> = { palette: name, mode };
        for (const level of ["standard", "high"] as TextContrast[]) {
          const v = varsFor(choice, level)[mode];
          row[`${level} muted`] = v["muted-foreground"];
          row[`${level} surfaces`] = worst(v, "muted-foreground", SURFACES).toFixed(2);
          row[`${level} hover`] = worst(v, "muted-foreground", HOVER_SURFACES).toFixed(2);
          row[`${level} primary`] = Math.min(worst(v, "primary", SURFACES), contrastRatio(v.primary, v["primary-foreground"])).toFixed(2);
        }
        rows.push(row);
      }
    }
    console.table(rows);
  });
});
