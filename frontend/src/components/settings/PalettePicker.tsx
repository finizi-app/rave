"use client";

import { useEffect, useRef, useState } from "react";
import { Check } from "lucide-react";
import { toast } from "sonner";
import { cn } from "@/lib/utils";
import { useTranslations } from "@/lib/i18n";
import { PALETTES, applyPalette, paletteSwatch, type PaletteChoice, type PaletteId, type Tint } from "@/lib/palette";
import { useUpdateDisplayPreferences, type DisplayPreferences } from "@/hooks/useDisplayPreferences";

/**
 * Colour palette (Settings → Appearance): presets with a light and a dark variant,
 * and a custom one from an accent colour and a background tone. Saved with the
 * account, so every device follows; applied here at once.
 */
export function PalettePicker({ prefs }: { prefs: DisplayPreferences }) {
  const update = useUpdateDisplayPreferences();
  const t = useTranslations("settings.palette");
  const tp = useTranslations("settings.panel");
  // The accent being picked, shown at once; saved shortly after the last change
  // (the browser's colour dialog may never blur the field, and a refetch of the
  // settings would otherwise put the old colour back).
  const [accent, setAccent] = useState(prefs.custom_accent ?? "#d9772b");
  useEffect(() => {
    setAccent(prefs.custom_accent ?? "#d9772b"); // eslint-disable-line react-hooks/set-state-in-effect -- follow the saved value
  }, [prefs.custom_accent]);
  const saveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const current: PaletteChoice = {
    palette: (prefs.palette ?? "rave") as PaletteId,
    accent,
    tint: (prefs.custom_tint ?? "warm") as Tint,
    contrast: prefs.text_contrast === "high" ? "high" : "standard",
  };

  const choose = (next: Partial<PaletteChoice>) => {
    const c = { ...current, ...next };
    applyPalette(c);
    update.mutate(
      { palette: c.palette, custom_accent: c.accent, custom_tint: c.tint },
      { onError: (e) => toast.error(tp("saveFailed", { error: e.message })) },
    );
  };

  return (
    <div className="space-y-2">
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        {PALETTES.map((p) => {
          const sw = paletteSwatch({ ...current, palette: p.id });
          const active = current.palette === p.id;
          return (
            <button
              key={p.id}
              type="button"
              onClick={() => choose({ palette: p.id })}
              aria-pressed={active}
              title={t(`hints.${p.id}`)}
              className={cn(
                "flex items-center gap-2 rounded-lg border p-2 text-left text-xs transition-colors hover:bg-accent",
                active ? "border-primary ring-1 ring-primary" : "border-border",
              )}
            >
              <span
                className="relative flex size-7 shrink-0 items-center justify-center overflow-hidden rounded-full border border-border"
                style={{ background: `linear-gradient(135deg, ${sw.surface} 50%, ${sw.accent} 50%)` }}
              >
                {active && <Check className="size-3.5 text-foreground mix-blend-difference" />}
              </span>
              <span className="min-w-0">
                <span className="block truncate font-medium">{t(`names.${p.id}`)}</span>
                <span className="block truncate text-muted-foreground">{t(`hints.${p.id}`)}</span>
              </span>
            </button>
          );
        })}
      </div>
      {current.palette === "custom" && (
        <div className="flex flex-wrap items-center gap-4 rounded-lg border border-border bg-background p-3">
          <label className="flex items-center gap-2 text-xs">
            {t("accent")}
            <input
              type="color"
              value={accent}
              onChange={(e) => {
                const value = e.target.value;
                setAccent(value);
                applyPalette({ ...current, accent: value });
                if (saveTimer.current) clearTimeout(saveTimer.current);
                saveTimer.current = setTimeout(() => choose({ accent: value }), 400);
              }}
              className="h-7 w-10 cursor-pointer rounded border border-border bg-transparent"
              aria-label={t("accentColour")}
            />
          </label>
          <div className="flex items-center gap-1 text-xs">
            <span className="mr-1">{t("background")}</span>
            {(["warm", "neutral", "cool"] as const).map((tint) => (
              <button
                key={tint}
                type="button"
                onClick={() => choose({ tint })}
                aria-pressed={current.tint === tint}
                className={cn(
                  "rounded-md border px-2 py-1 capitalize",
                  current.tint === tint ? "border-primary bg-accent font-medium" : "border-border hover:bg-accent",
                )}
              >
                {t(`tints.${tint}`)}
              </button>
            ))}
          </div>
          <p className="w-full text-[11px] text-muted-foreground">
            {t("note")}
          </p>
        </div>
      )}
    </div>
  );
}
