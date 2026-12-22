"use client";

import { useEffect, useRef, useState } from "react";
import { HelpCircle } from "lucide-react";
import { CONTACT_FILTER_TIPS } from "@/lib/contactFilter";
import { useTranslations } from "@/lib/i18n";

/**
 * The "?" in the contacts search field and its panel: every operator with
 * what it does (as mail's search tips and chat's filter help); a click puts
 * its example in the field. The field's wrapper (position: relative) places
 * both; the panel is as wide as the field. `chat`: the network operator is
 * listed only while chat is on.
 */
export function useContactFilterHelp({ onInsert, chat, id }: { onInsert: (example: string) => void; chat: boolean; id: string }) {
  const t = useTranslations("contacts");
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    const outside = (e: MouseEvent | TouchEvent) => {
      const target = e.target as Node;
      if (!box.current?.contains(target) && !button.current?.contains(target)) setOpen(false);
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setOpen(false);
        button.current?.focus();
      }
    };
    document.addEventListener("mousedown", outside);
    document.addEventListener("touchstart", outside);
    document.addEventListener("keydown", escape, true);
    return () => {
      document.removeEventListener("mousedown", outside);
      document.removeEventListener("touchstart", outside);
      document.removeEventListener("keydown", escape, true);
    };
  }, [open]);

  const tips = CONTACT_FILTER_TIPS.filter((tip) => chat || !tip.chat);

  const helpButton = (
    <button
      ref={button}
      type="button"
      onClick={() => setOpen((o) => !o)}
      aria-expanded={open}
      aria-controls={id}
      aria-label={t("filterHelp")}
      title={t("filterHelp")}
      data-testid="contacts-filter-help"
      className="touch-expand flex size-4 items-center justify-center rounded-sm text-muted-foreground hover:text-foreground"
    >
      <HelpCircle className="size-3.5" />
    </button>
  );

  const panel = open ? (
    <div
      ref={box}
      id={id}
      role="dialog"
      aria-label={t("filterHelpTitle")}
      data-testid="contacts-filter-tips"
      className="absolute left-0 top-full z-50 mt-1 w-full rounded-md border border-border bg-popover p-2 shadow-md"
    >
      <p className="mb-1.5 text-xs font-medium text-foreground">{t("filterHelpTitle")}</p>
      <div className="space-y-1">
        {tips.map((tip) => (
          <button
            key={tip.operator}
            type="button"
            onClick={() => {
              onInsert(tip.example);
              setOpen(false);
            }}
            className="flex w-full items-center gap-2 rounded px-1.5 py-1 text-left text-xs transition-colors hover:bg-accent active:bg-accent/70"
          >
            <code className="shrink-0 rounded bg-muted px-1 py-0.5 font-mono text-[11px] text-primary">{tip.operator}</code>
            <span className="min-w-0 flex-1 text-muted-foreground">{t(`filterTip.${tip.desc}`)}</span>
          </button>
        ))}
      </div>
      <p className="mt-1.5 px-1.5 text-[11px] text-muted-foreground">{t("filterHelpFooter")}</p>
    </div>
  ) : null;

  return { helpButton, panel };
}
