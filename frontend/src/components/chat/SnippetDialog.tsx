"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { Dialog } from "@/components/ui/Dialog";
import { Button } from "@/components/ui/button";
import { useConfirm } from "@/components/shared/confirmStore";
import { detectSnippetType, snippetFile, snippetTypeOfLanguage, SNIPPET_TYPES, type SnippetType } from "@/lib/chatSnippet";
import { guessLanguage, loadHighlighter } from "@/lib/syntax";
import { useTranslations } from "@/lib/i18n";
import { cn } from "@/lib/utils";

/**
 * Writing a text snippet, as in Slack: a title, a type and the text in a
 * monospace field. Added to the files waiting in the composer, so it goes
 * with the message written there.
 */
/** A snippet to edit: its file name, text, and the type picked under "View as" (null: auto). */
export interface SnippetDraft {
  name: string;
  content: string;
  type: string | null;
}

/** The name to edit: a text file's extension left out, so the type picked or detected names it again. */
function editableName(name: string): string {
  const dot = name.lastIndexOf(".");
  if (dot <= 0) return name;
  const ext = name.slice(dot + 1).toLowerCase();
  return ext === "txt" || SNIPPET_TYPES.some((s) => s.ext === ext) ? name.slice(0, dot) : name;
}

export function SnippetDialog({ onAdd, onClose, initial }: { onAdd: (file: File) => void; onClose: () => void; initial?: SnippetDraft | null }) {
  const t = useTranslations("chat");
  const confirm = useConfirm();
  const [title, setTitle] = useState(() => (initial ? editableName(initial.name) : ""));
  const [type, setType] = useState(() => initial?.type ?? "auto");
  const [content, setContent] = useState(() => initial?.content ?? "");
  const changed = !initial || content !== initial.content || title !== editableName(initial.name) || type !== (initial.type ?? "auto");
  const [wrap, setWrap] = useState(false);
  const field = useRef<HTMLTextAreaElement>(null);
  // What the text plainly is (JSON, a script with #!, XML, a diff), else highlight.js's guess at
  // the language (loaded on demand), shown in "Auto-detect (…)" shortly after typing stops.
  const sure = useMemo(() => detectSnippetType(content), [content]);
  const [guess, setGuess] = useState<{ text: string; type: SnippetType | null } | null>(null);
  const needsGuess = sure.id === "text" && content.trim() !== "";
  useEffect(() => {
    if (!needsGuess) return;
    let live = true;
    const timer = setTimeout(() => {
      loadHighlighter().then(
        (hl) => live && setGuess({ text: content, type: snippetTypeOfLanguage(guessLanguage(hl, content)) }),
        () => {
          // No highlighter (offline, a stale page): "Auto-detect" stays with what is sure.
        },
      );
    }, 250);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [content, needsGuess]);
  const detected = (needsGuess && guess?.text === content ? guess.type : null) ?? sure;
  const chosen = type === "auto" ? "auto" : (SNIPPET_TYPES.find((s) => s.id === type) ?? "auto");
  const canAdd = content.trim() !== "" && changed;

  // A second Add (or Ctrl+Enter) while the guess is loaded would add the snippet twice.
  const adding = useRef(false);
  const add = async () => {
    if (!canAdd || adding.current) return;
    adding.current = true;
    try {
      // The guess for exactly this text, also when Add came before the guess;
      // without a highlighter, what is sure.
      let auto = detected;
      if (type === "auto" && needsGuess && guess?.text !== content) {
        auto = await loadHighlighter().then(
          (hl) => snippetTypeOfLanguage(guessLanguage(hl, content)) ?? sure,
          () => sure,
        );
      }
      onAdd(snippetFile(title, content, chosen, auto));
      onClose();
    } finally {
      adding.current = false;
    }
  };

  return (
    <Dialog
      title={initial ? t("snippetEditTitle") : t("snippetTitle")}
      onClose={onClose}
      size="lg"
      movable
      bodyClassName="flex flex-col"
      testId="chat-snippet-dialog"
      initialFocus={field}
      dismissOnOutside={false}
      confirmClose={async () => !canAdd || (await confirm({ message: t("snippetDiscard"), confirmLabel: t("snippetDiscardYes"), destructive: true }))}
      footer={
        <>
          <Button variant="outline" onClick={onClose}>
            {t("snippetCancel")}
          </Button>
          <Button onClick={() => void add()} disabled={!canAdd} data-testid="chat-snippet-add">
            {initial ? t("snippetSave") : t("snippetAdd")}
          </Button>
        </>
      }
    >
      <div className="flex min-h-0 flex-1 flex-col gap-3">
        <div className="flex flex-col gap-3 sm:flex-row">
          <label className="flex min-w-0 flex-1 flex-col gap-1 text-sm font-medium">
            {t("snippetName")}
            <input
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder={`snippet.${type === "auto" ? detected.ext : (SNIPPET_TYPES.find((s) => s.id === type)?.ext ?? "txt")}`}
              data-testid="chat-snippet-name"
              className="h-9 rounded-md border border-input bg-background px-3 text-sm font-normal"
            />
          </label>
          <label className="flex flex-col gap-1 text-sm font-medium sm:w-56">
            {t("snippetType")}
            <select
              value={type}
              onChange={(e) => setType(e.target.value)}
              data-testid="chat-snippet-type"
              className="h-9 rounded-md border border-input bg-background px-2 text-sm font-normal"
            >
              <option value="auto">
                {content.trim() ? t("snippetAutoDetected", { type: detected.label ?? t("snippetPlainText") }) : t("snippetAuto")}
              </option>
              {SNIPPET_TYPES.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.label ?? t("snippetPlainText")}
                </option>
              ))}
            </select>
          </label>
        </div>
        <label className="flex min-h-0 flex-1 flex-col gap-1 text-sm font-medium">
          {t("snippetContent")}
          <textarea
            ref={field}
            value={content}
            onChange={(e) => setContent(e.target.value)}
            onKeyDown={(e) => {
              // Ctrl/Cmd+Enter adds it; Tab writes a tab (code), as in Slack.
              if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
                e.preventDefault();
                void add();
              } else if (e.key === "Tab" && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) {
                e.preventDefault();
                const el = e.currentTarget;
                const { selectionStart: s, selectionEnd: end } = el;
                const next = `${content.slice(0, s)}\t${content.slice(end)}`;
                setContent(next);
                requestAnimationFrame(() => el.setSelectionRange(s + 1, s + 1));
              }
            }}
            wrap={wrap ? "soft" : "off"}
            spellCheck={false}
            rows={14}
            data-testid="chat-snippet-content"
            className={cn(
              "min-h-48 flex-1 resize-y rounded-md md:resize-none border border-input bg-muted/40 p-3 font-mono text-xs font-normal leading-relaxed [tab-size:4]",
              wrap ? "whitespace-pre-wrap" : "overflow-x-auto whitespace-pre",
            )}
          />
        </label>
        <label className="flex items-center gap-2 text-sm">
          <input type="checkbox" checked={wrap} onChange={(e) => setWrap(e.target.checked)} data-testid="chat-snippet-wrap" />
          {t("snippetWrap")}
        </label>
      </div>
    </Dialog>
  );
}
