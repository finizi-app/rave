"use client";

import { useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { useTranslations } from "@/lib/i18n";
import type { RecurrenceScope } from "@/types/calendar";

type RecurringScopeProps = {
  mode: "edit" | "delete";
  /** Offer "This event" (not when the repetition itself changed). */
  allowThis?: boolean;
  pending?: boolean;
  onChoose: (scope: RecurrenceScope) => void;
  onCancel: () => void;
  /** Shown above the buttons (deleting: who is emailed a cancellation). */
  children?: ReactNode;
};

/**
 * Which occurrences of a repeating event a change or deletion applies to:
 * this event, this and the following ones, or all of them.
 */
export function RecurringScope({ mode, allowThis = true, pending = false, onChoose, onCancel, children }: RecurringScopeProps) {
  const tf = useTranslations("calendar.form");
  const tc = useTranslations("common");
  const [scope, setScope] = useState<RecurrenceScope>(allowThis ? "this" : "following");
  const options: { value: RecurrenceScope; label: string }[] = [
    ...(allowThis ? [{ value: "this" as const, label: tf("scopeThis") }] : []),
    { value: "following", label: tf("scopeFollowing") },
    { value: "all", label: tf("scopeAll") },
  ];
  const title = mode === "edit" ? tf("scopeEditTitle") : tf("scopeDeleteTitle");
  return (
    <div role="group" aria-label={title} className="space-y-2" data-testid="recurring-scope">
      <p className="text-sm font-medium text-foreground">{title}</p>
      {!allowThis && <p className="text-xs text-muted-foreground">{tf("scopeRuleChanged")}</p>}
      <div className="space-y-1">
        {options.map((o) => (
          <label key={o.value} className="flex items-center gap-2 text-sm text-foreground">
            <input type="radio" name="recurring-scope" value={o.value} checked={scope === o.value} onChange={() => setScope(o.value)} />
            {o.label}
          </label>
        ))}
      </div>
      {children}
      <div className="flex justify-end gap-2 pt-1">
        <Button type="button" variant="outline" size="sm" onClick={onCancel} disabled={pending}>
          {tc("cancel")}
        </Button>
        <Button
          type="button"
          size="sm"
          variant={mode === "delete" ? "destructive" : "default"}
          disabled={pending}
          onClick={() => onChoose(scope)}
        >
          {mode === "delete" ? tc("delete") : tc("save")}
        </Button>
      </div>
    </div>
  );
}
