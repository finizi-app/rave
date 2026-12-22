"use client";

import { useEffect, useRef, useState } from "react";
import { HelpCircle } from "lucide-react";
import { CHAT_FILTER_TIPS } from "@/lib/chatFilter";
import { useTranslations } from "@/lib/i18n";

/**
 * The "?" beside the chat list's field and its panel: every filter with what
 * it does (as mail's search tips); a click puts its example in the field. The
 * button sits in the field and the panel under it, as wide as the field: the
 * field's wrapper (position: relative) places both.
 */
export function useChatFilterHelp({ onInsert, searchable, id }: { onInsert: (example: string) => void; searchable: boolean; id: string }) {
  const t = useTranslations("chat");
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

  // Without message search (the list only), the search-only filters do nothing here.
  const tips = CHAT_FILTER_TIPS.filter((tip) => searchable || !tip.search);

  const helpButton = (
    <button
      ref={button}
      type="button"
      onClick={() => setOpen((o) => !o)}
      aria-expanded={open}
      aria-controls={id}
      aria-label={t("filterHelp")}
      title={t("filterHelp")}
      data-testid="chat-filter-help"
      className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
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
      data-testid="chat-filter-tips"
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
            <span className="min-w-0 flex-1 truncate text-muted-foreground">{t(`filterTip.${tip.desc}`)}</span>
            {tip.search && <span className="shrink-0 text-[10px] text-muted-foreground">{t("filterTipMessages")}</span>}
          </button>
        ))}
      </div>
      <p className="mt-1.5 px-1.5 text-[11px] text-muted-foreground">{t("filterHelpFooter")}</p>
    </div>
  ) : null;

  return { helpButton, panel };
}
