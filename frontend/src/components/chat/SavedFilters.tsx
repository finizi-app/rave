"use client";

import { useEffect, useRef, useState } from "react";
import { ListFilter } from "lucide-react";
import { useDeleteSavedSearch, useUpdateSavedSearch, type SavedSearch } from "@/hooks/useSavedSearches";
import { useTranslations } from "@/lib/i18n";
import { cn } from "@/lib/utils";

/** A saved chat filter as a chip: a click runs it (again: shows all), double-click or right-click edits it. */
export function SavedFilterChip({
  filter,
  active,
  onRun,
  onEdit,
}: {
  filter: SavedSearch;
  active: boolean;
  onRun: () => void;
  onEdit: () => void;
}) {
  const t = useTranslations("chat");
  // A long press on a touch screen edits too.
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const long = useRef(false);
  const cancel = () => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
  };
  return (
    <button
      type="button"
      aria-pressed={active}
      title={`${filter.query} · ${t("savedFilterEditHint")}`}
      data-testid="chat-saved-filter"
      onClick={() => {
        if (long.current) {
          long.current = false;
          return;
        }
        onRun();
      }}
      onDoubleClick={onEdit}
      onContextMenu={(e) => {
        e.preventDefault();
        onEdit();
      }}
      onTouchStart={() => {
        long.current = false;
        timer.current = setTimeout(() => {
          long.current = true;
          onEdit();
        }, 500);
      }}
      onTouchEnd={cancel}
      onTouchMove={cancel}
      className={cn(
        "max-w-[12rem] shrink-0 rounded-full px-2.5 py-1 text-xs font-medium transition-colors",
        active ? "bg-primary text-primary-foreground" : "bg-muted text-muted-foreground hover:bg-accent hover:text-foreground",
      )}
    >
      <span className="inline-flex min-w-0 items-center gap-1">
        <ListFilter className="size-3.5 shrink-0" aria-hidden />
        <span className="truncate">{filter.name}</span>
      </span>
    </button>
  );
}

/** Rename, change or delete a saved chat filter. */
export function SavedFilterEditor({ filter, onClose, onChanged }: { filter: SavedSearch; onClose: () => void; onChanged: (query: string | null) => void }) {
  const t = useTranslations("chat");
  const tc = useTranslations("common");
  const update = useUpdateSavedSearch("chat");
  const remove = useDeleteSavedSearch("chat");
  const [name, setName] = useState(filter.name);
  const [query, setQuery] = useState(filter.query);
  const nameRef = useRef<HTMLInputElement>(null);
  useEffect(() => nameRef.current?.focus(), []);

  const submit = () => {
    if (!query.trim()) return;
    update.mutate(
      { id: filter.id, name: name.trim() || query.trim(), query: query.trim() },
      {
        onSuccess: () => {
          onChanged(query.trim());
          onClose();
        },
      },
    );
  };
  const keys = (e: React.KeyboardEvent) => {
    if (e.key === "Enter") submit();
    if (e.key === "Escape") {
      e.stopPropagation();
      onClose();
    }
  };
  const input =
    "min-w-0 w-full rounded border border-input bg-background px-2 py-1 text-sm outline-none focus:border-ring focus:ring-1 focus:ring-ring/50";

  return (
    <div className="flex flex-col gap-1.5 rounded-md border border-border bg-muted/40 p-2" data-testid="chat-saved-filter-editor">
      <input ref={nameRef} value={name} onChange={(e) => setName(e.target.value)} onKeyDown={keys} placeholder={tc("name")} aria-label={tc("name")} className={input} />
      <input
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={keys}
        placeholder={t("savedFilterQuery")}
        aria-label={t("savedFilterQuery")}
        className={cn(input, "font-mono text-xs")}
      />
      <div className="flex gap-1.5">
        <button
          type="button"
          onClick={submit}
          disabled={!query.trim() || update.isPending}
          className="flex-1 rounded-md bg-primary px-2 py-1 text-xs font-medium text-primary-foreground hover:bg-primary/90 disabled:opacity-50"
        >
          {tc("save")}
        </button>
        <button
          type="button"
          onClick={() =>
            remove.mutate(filter.id, {
              onSuccess: () => {
                onChanged(null);
                onClose();
              },
            })
          }
          className="rounded-md px-2 py-1 text-xs text-destructive hover:bg-destructive/10"
        >
          {tc("delete")}
        </button>
        <button type="button" onClick={onClose} className="rounded-md px-2 py-1 text-xs text-muted-foreground hover:text-foreground">
          {tc("cancel")}
        </button>
      </div>
      {(update.isError || remove.isError) && <p className="text-xs text-destructive">{((update.error ?? remove.error) as Error).message}</p>}
    </div>
  );
}
