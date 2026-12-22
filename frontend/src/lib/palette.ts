/**
 * Colour palettes. Every colour in Rave is a CSS variable (globals.css); a
 * palette sets them for light and dark mode on <html>, so it combines with the
 * Light/Dark/System setting. "rave" is the stylesheet's own colours (nothing
 * set). "custom" is derived from one accent colour and a background tone, with
 * lightness kept in a range that stays readable.
 *
 * Secondary text (muted-foreground) is placed so it reads at CONTRAST_TARGETS
 * on every surface it sits on. The "Text contrast: High" setting works with any
 * palette: it moves every text colour (and the accent used as text) to WCAG
 * AAA, keeping hues; <html data-contrast="high"> lets the stylesheet drop the
 * faded text classes too (globals.css).
 *
 * The computed variables are also kept in localStorage, so an inline script in
 * the page head (layout.tsx) can apply them before the first paint.
 */

export type PaletteId = "rave" | "nordic" | "forest" | "ocean" | "rose" | "graphite" | "contrast" | "custom";
export type Tint = "warm" | "neutral" | "cool";
export type TextContrast = "standard" | "high";

/**
 * WCAG contrast ratios text must reach: on plain surfaces, and on hover and
 * selected rows (accent, sidebar-accent). Standard is AA (4.5:1) with a
 * margin; High is AAA (7:1) everywhere.
 */
export const CONTRAST_TARGETS: Record<TextContrast, { surface: number; hover: number }> = {
  standard: { surface: 5.3, hover: 4.8 },
  high: { surface: 7.1, hover: 7.1 },
};

/** Surfaces text sits on, and the hover/selected ones. */
export const SURFACES = ["background", "card", "popover", "secondary", "muted", "sidebar"] as const;
export const HOVER_SURFACES = ["accent", "sidebar-accent"] as const;
/** Text colours for reading (all but muted-foreground are the main text colour). */
export const TEXT_TOKENS = [
  "foreground",
  "card-foreground",
  "popover-foreground",
  "secondary-foreground",
  "accent-foreground",
  "sidebar-foreground",
  "sidebar-accent-foreground",
  "muted-foreground",
] as const;

/** The palettes, in the picker's order. Names and hints: settings.palette in the messages. */
export const PALETTES: { id: PaletteId }[] = [
  { id: "rave" },
  { id: "nordic" },
  { id: "forest" },
  { id: "ocean" },
  { id: "rose" },
  { id: "graphite" },
  { id: "contrast" },
  { id: "custom" },
];

interface Params {
  /** Accent hue and saturation; lightness for light and dark mode. */
  h: number;
  s: number;
  l: number;
  ld: number;
  /** Surface (background) hue and saturation. */
  sh: number;
  ss: number;
}

const PRESETS: Record<Exclude<PaletteId, "rave" | "contrast" | "custom">, Params> = {
  nordic: { h: 210, s: 45, l: 45, ld: 64, sh: 215, ss: 14 },
  forest: { h: 145, s: 42, l: 34, ld: 52, sh: 90, ss: 10 },
  ocean: { h: 232, s: 62, l: 52, ld: 68, sh: 228, ss: 16 },
  rose: { h: 335, s: 52, l: 48, ld: 70, sh: 330, ss: 10 },
  graphite: { h: 220, s: 10, l: 32, ld: 78, sh: 220, ss: 4 },
};

const TINTS: Record<Tint, { sh: number; ss: number }> = {
  warm: { sh: 30, ss: 10 },
  neutral: { sh: 220, ss: 2 },
  cool: { sh: 215, ss: 14 },
};

const hsl = (h: number, s: number, l: number) => `hsl(${Math.round(h)} ${Math.round(s)}% ${Math.round(l)}%)`;
const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));

/** Hex colour to hue/saturation/lightness. */
export function hexToHsl(hex: string): { h: number; s: number; l: number } {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  const n = m ? parseInt(m[1], 16) : 0xd9772b;
  const r = ((n >> 16) & 255) / 255;
  const g = ((n >> 8) & 255) / 255;
  const b = (n & 255) / 255;
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const l = (max + min) / 2;
  let h = 0;
  let s = 0;
  if (max !== min) {
    const d = max - min;
    s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
    h = max === r ? (g - b) / d + (g < b ? 6 : 0) : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
    h *= 60;
  }
  return { h, s: s * 100, l: l * 100 };
}

/** Text on the accent: white on dark accents, near-black on light ones. */
function onAccent(l: number, h: number): string {
  return l > 58 ? hsl(h, 20, 8) : "hsl(0 0% 100%)";
}

function build(p: Params, dark: boolean): Record<string, string> {
  const { h, s, sh, ss } = p;
  const al = dark ? p.ld : p.l;
  const primary = hsl(h, s, al);
  const v: Record<string, string> = dark
    ? {
        background: hsl(sh, ss, 7),
        foreground: hsl(sh, 15, 95),
        card: hsl(sh, Math.min(ss, 10), 12),
        popover: hsl(sh, Math.min(ss, 10), 12),
        secondary: hsl(sh, Math.min(ss, 10), 12),
        muted: hsl(sh, Math.min(ss, 10), 12),
        "muted-foreground": hsl(sh, 6, 64), // raised as needed by readable()
        accent: hsl(h, Math.min(s, 20), 22),
        border: hsl(sh, Math.min(ss, 8), 20),
        input: hsl(sh, Math.min(ss, 8), 20),
        sidebar: hsl(sh, Math.min(ss, 10), 12),
        "sidebar-accent": hsl(sh, Math.min(ss, 10), 20),
        "sidebar-border": hsl(sh, Math.min(ss, 8), 20),
      }
    : {
        background: hsl(sh, Math.min(ss, 20), 99.5),
        foreground: hsl(sh, Math.min(ss + 5, 20), 10),
        card: hsl(sh, ss, 96),
        popover: "hsl(0 0% 100%)",
        secondary: hsl(sh, ss, 96),
        muted: hsl(sh, ss, 96),
        "muted-foreground": hsl(sh, 6, 44), // lowered as needed by readable()
        accent: hsl(h, Math.min(s, 35), 89),
        border: hsl(sh, Math.min(ss, 10), 89),
        input: hsl(sh, Math.min(ss, 10), 89),
        sidebar: hsl(sh, ss, 96),
        "sidebar-accent": hsl(sh, ss, 89),
        "sidebar-border": hsl(sh, Math.min(ss, 10), 89),
      };
  const fg = v.foreground;
  return {
    ...v,
    "card-foreground": fg,
    "popover-foreground": fg,
    "secondary-foreground": fg,
    "accent-foreground": fg,
    "sidebar-foreground": fg,
    "sidebar-accent-foreground": fg,
    primary,
    "primary-foreground": dark ? hsl(sh, 10, 7) : onAccent(al, h),
    ring: primary,
    "sidebar-primary": primary,
    "sidebar-primary-foreground": dark ? hsl(sh, 10, 7) : onAccent(al, h),
    "sidebar-ring": primary,
    "chart-1": primary,
    "chart-2": hsl(h + 15, s, al + 5),
    "chart-3": hsl(h + 30, s - 10, al),
    "chart-4": hsl(h - 10, s, al - 5),
    "chart-5": hsl(h + 5, s - 5, al + 10),
  };
}

function contrast(dark: boolean): Record<string, string> {
  const fg = dark ? "hsl(0 0% 100%)" : "hsl(0 0% 0%)";
  const bg = dark ? "hsl(0 0% 0%)" : "hsl(0 0% 100%)";
  const surface = dark ? "hsl(0 0% 8%)" : "hsl(0 0% 96%)";
  const primary = dark ? "hsl(50 100% 60%)" : "hsl(220 90% 33%)";
  const onPrimary = dark ? "hsl(0 0% 0%)" : "hsl(0 0% 100%)";
  const line = dark ? "hsl(0 0% 62%)" : "hsl(0 0% 40%)";
  return {
    background: bg, foreground: fg, card: surface, "card-foreground": fg, popover: bg, "popover-foreground": fg,
    primary, "primary-foreground": onPrimary, secondary: surface, "secondary-foreground": fg,
    muted: surface, "muted-foreground": dark ? "hsl(0 0% 82%)" : "hsl(0 0% 22%)",
    accent: dark ? "hsl(50 100% 18%)" : "hsl(220 90% 90%)", "accent-foreground": fg,
    border: line, input: line, ring: primary,
    sidebar: surface, "sidebar-foreground": fg, "sidebar-primary": primary, "sidebar-primary-foreground": onPrimary,
    "sidebar-accent": dark ? "hsl(0 0% 18%)" : "hsl(0 0% 86%)", "sidebar-accent-foreground": fg,
    "sidebar-border": line, "sidebar-ring": primary,
    "chart-1": primary, "chart-2": primary, "chart-3": primary, "chart-4": primary, "chart-5": primary,
  };
}

/**
 * The stylesheet's own colours ("rave", globals.css :root and .dark), for the
 * High text contrast; a test keeps them equal to the stylesheet.
 */
export const RAVE_VARS: { light: Record<string, string>; dark: Record<string, string> } = {
  light: {
    background: "hsl(0 0% 100%)", foreground: "hsl(20 15% 10%)", card: "hsl(30 10% 96%)", "card-foreground": "hsl(20 15% 10%)",
    popover: "hsl(0 0% 100%)", "popover-foreground": "hsl(20 15% 10%)", primary: "hsl(20 70% 50%)", "primary-foreground": "hsl(0 0% 100%)",
    secondary: "hsl(30 10% 96%)", "secondary-foreground": "hsl(20 15% 10%)", muted: "hsl(30 10% 96%)", "muted-foreground": "hsl(20 5% 37%)",
    accent: "hsl(25 30% 88%)", "accent-foreground": "hsl(20 15% 10%)", border: "hsl(30 8% 90%)", input: "hsl(30 8% 90%)", ring: "hsl(20 70% 50%)",
    sidebar: "hsl(30 10% 96%)", "sidebar-foreground": "hsl(20 15% 10%)", "sidebar-primary": "hsl(20 70% 50%)", "sidebar-primary-foreground": "hsl(0 0% 100%)",
    "sidebar-accent": "hsl(30 10% 89%)", "sidebar-accent-foreground": "hsl(20 15% 10%)", "sidebar-border": "hsl(30 8% 90%)", "sidebar-ring": "hsl(20 70% 50%)",
    "chart-1": "hsl(20 70% 50%)", "chart-2": "hsl(30 60% 55%)", "chart-3": "hsl(40 50% 50%)", "chart-4": "hsl(15 60% 45%)", "chart-5": "hsl(25 55% 60%)",
  },
  dark: {
    background: "hsl(20 10% 7%)", foreground: "hsl(30 15% 95%)", card: "hsl(20 8% 12%)", "card-foreground": "hsl(30 15% 95%)",
    popover: "hsl(20 8% 12%)", "popover-foreground": "hsl(30 15% 95%)", primary: "hsl(20 75% 55%)", "primary-foreground": "hsl(20 10% 7%)",
    secondary: "hsl(20 8% 12%)", "secondary-foreground": "hsl(30 15% 95%)", muted: "hsl(20 8% 12%)", "muted-foreground": "hsl(20 5% 66%)",
    accent: "hsl(25 15% 22%)", "accent-foreground": "hsl(30 15% 95%)", border: "hsl(20 6% 20%)", input: "hsl(20 6% 20%)", ring: "hsl(20 75% 55%)",
    sidebar: "hsl(20 8% 12%)", "sidebar-foreground": "hsl(30 15% 95%)", "sidebar-primary": "hsl(20 75% 55%)", "sidebar-primary-foreground": "hsl(20 10% 7%)",
    "sidebar-accent": "hsl(20 8% 20%)", "sidebar-accent-foreground": "hsl(30 15% 95%)", "sidebar-border": "hsl(20 6% 20%)", "sidebar-ring": "hsl(20 75% 55%)",
    "chart-1": "hsl(20 75% 55%)", "chart-2": "hsl(30 65% 60%)", "chart-3": "hsl(40 55% 55%)", "chart-4": "hsl(15 65% 50%)", "chart-5": "hsl(25 60% 65%)",
  },
};

function parseHsl(c: string): [number, number, number] {
  const m = /^hsl\(\s*([\d.]+)\s+([\d.]+)%\s+([\d.]+)%\s*\)$/.exec(c.trim());
  if (!m) throw new Error(`not an hsl() colour: ${c}`);
  return [Number(m[1]), Number(m[2]), Number(m[3])];
}

/** WCAG relative luminance of an hsl() colour. */
export function luminance(c: string): number {
  const [h, s, l] = parseHsl(c);
  const a = (s / 100) * Math.min(l / 100, 1 - l / 100);
  const f = (n: number) => {
    const k = (n + h / 30) % 12;
    return l / 100 - a * Math.max(-1, Math.min(k - 3, 9 - k, 1));
  };
  const lin = (v: number) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
  return 0.2126 * lin(f(0)) + 0.7152 * lin(f(8)) + 0.0722 * lin(f(4));
}

/** WCAG contrast ratio of two hsl() colours (1 to 21). */
export function contrastRatio(a: string, b: string): number {
  const x = luminance(a);
  const y = luminance(b);
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

/**
 * The colour with its lightness moved away from the surfaces (darker in light
 * mode, lighter in dark) until it reads at every ratio asked; unchanged if it
 * already does. Hue and saturation stay.
 */
function fit(colour: string, needs: [string, number][], dark: boolean): string {
  const reads = (c: string) => needs.every(([bg, min]) => contrastRatio(c, bg) >= min);
  if (reads(colour)) return colour;
  const [h, s] = parseHsl(colour);
  let l = Math.round(parseHsl(colour)[2]);
  while (!reads(hsl(h, s, l)) && (dark ? l < 100 : l > 0)) l += dark ? 1 : -1;
  return hsl(h, s, l);
}

/**
 * A palette's variables with text placed for the contrast level: secondary
 * text always; with High also the main text and the accent, which is text in
 * links and on buttons (with the text on it).
 */
export function readable(v: Record<string, string>, dark: boolean, level: TextContrast): Record<string, string> {
  const { surface, hover } = CONTRAST_TARGETS[level];
  const needs = (min: number, minHover: number): [string, number][] => [
    ...SURFACES.map((k): [string, number] => [v[k], min]),
    ...HOVER_SURFACES.map((k): [string, number] => [v[k], minHover]),
  ];
  const out: Record<string, string> = { ...v, "muted-foreground": fit(v["muted-foreground"], needs(surface, hover), dark) };
  if (level === "standard") return out;
  for (const k of TEXT_TOKENS) out[k] = fit(out[k], needs(surface, surface), dark);
  const primary = fit(v.primary, [...SURFACES.map((k): [string, number] => [v[k], surface]), [v["primary-foreground"], surface]], dark);
  return { ...out, primary, ring: primary, "sidebar-primary": primary, "sidebar-ring": primary };
}

/** Parameters of a custom palette from an accent colour and a tone. */
export function customParams(accentHex: string, tint: Tint): Params {
  const { h, s, l } = hexToHsl(accentHex);
  return {
    h,
    s: clamp(s, 20, 85),
    l: clamp(l, 36, 54),
    ld: clamp(l + 14, 56, 72),
    ...TINTS[tint],
  };
}

export interface PaletteChoice {
  palette: PaletteId;
  accent: string;
  tint: Tint;
  /** Text contrast (default standard). */
  contrast?: TextContrast;
}

/** The variables for light and dark mode (null: the stylesheet's own, "rave" with standard contrast). */
export function paletteVars(c: PaletteChoice): { light: Record<string, string>; dark: Record<string, string> } | null {
  const level = c.contrast ?? "standard";
  let base: { light: Record<string, string>; dark: Record<string, string> };
  if (c.palette === "rave") {
    if (level === "standard") return null;
    base = RAVE_VARS;
  } else if (c.palette === "contrast") {
    base = { light: contrast(false), dark: contrast(true) };
  } else {
    const p = c.palette === "custom" ? customParams(c.accent, c.tint) : PRESETS[c.palette];
    base = { light: build(p, false), dark: build(p, true) };
  }
  return { light: readable(base.light, false, level), dark: readable(base.dark, true, level) };
}

/** Swatch colours for the picker: accent and background in light mode (standard contrast). */
export function paletteSwatch(c: PaletteChoice): { accent: string; surface: string } {
  if (c.palette === "rave") return { accent: RAVE_VARS.light.primary, surface: RAVE_VARS.light.card };
  const v = paletteVars({ ...c, contrast: "standard" })!.light;
  return { accent: v.primary, surface: v.card };
}

export const PALETTE_STORAGE_KEY = "rav-palette-vars";
let observer: MutationObserver | null = null;

/** Apply a palette to <html> now and whenever light/dark changes; remember it for the next start. */
export function applyPalette(c: PaletteChoice): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  const vars = paletteVars(c);
  const high = c.contrast === "high";
  if (high) root.dataset.contrast = "high";
  else delete root.dataset.contrast;
  const paint = () => {
    // Only the palette's own variables (other code sets variables here too).
    for (const name of Object.keys(contrast(false))) root.style.removeProperty(`--${name}`);
    if (!vars) return;
    const set = root.classList.contains("dark") ? vars.dark : vars.light;
    for (const [k, val] of Object.entries(set)) root.style.setProperty(`--${k}`, val);
  };
  paint();
  observer?.disconnect();
  observer = new MutationObserver(paint);
  observer.observe(root, { attributes: true, attributeFilter: ["class"] });
  try {
    if (vars) localStorage.setItem(PALETTE_STORAGE_KEY, JSON.stringify(high ? { ...vars, high: true } : vars));
    else localStorage.removeItem(PALETTE_STORAGE_KEY);
  } catch {
    // only the head start is lost
  }
}

/**
 * Inline script for the page head: applies the remembered palette before the
 * app has loaded (the theme class is set the same way the app does), and the
 * High text contrast's marker.
 */
export const PALETTE_BOOT_SCRIPT = `(function(){try{var v=JSON.parse(localStorage.getItem("${PALETTE_STORAGE_KEY}")||"null");if(!v)return;var t=localStorage.getItem("rav-theme");var d=t==="dark"||(t!=="light"&&matchMedia("(prefers-color-scheme: dark)").matches);var r=document.documentElement;if(v.high)r.setAttribute("data-contrast","high");if(d)r.classList.add("dark");var s=d?v.dark:v.light;for(var k in s)r.style.setProperty("--"+k,s[k]);}catch(e){}})();`;
