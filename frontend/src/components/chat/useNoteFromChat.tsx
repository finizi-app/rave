"use client";

import { useState, type ReactNode } from "react";
import { toast } from "sonner";
import { useNotebookEnabled } from "@/hooks/useNotebook";
import { apiBytes } from "@/lib/api";
import { errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import { formatTime } from "@/lib/i18n/format";
import { roomTitle } from "@/lib/chat";
import { raveMessageLink } from "@/lib/chatActions";
import { chatMediaPath } from "@/lib/chatMedia";
import { chatNoteHeader, chatNoteTitle, fence, messageMd } from "@/lib/chatNote";
import { decodeSnippet, guessSnippetLanguage, isSnippetFile, SNIPPET_TYPES, SNIPPET_VIEW_AS } from "@/lib/chatSnippet";
import { noteFromChat, showNote, type ChatForNote } from "@/lib/notesCapture";
import { knownLanguage, languageOfFile, loadHighlighter } from "@/lib/syntax";
import type { ChatMessage, ChatRoom } from "@/types/chat";
import { NotePickerDialog } from "@/components/notebook/NotePickerDialog";

/** A snippet's language in the note: as picked under "View as", else by its name, else guessed. */
async function snippetLanguage(path: string, name: string, text: string): Promise<string | null> {
  const picked = SNIPPET_VIEW_AS.get(path);
  if (picked) return SNIPPET_TYPES.find((s) => s.id === picked)?.hljs ?? null;
  const hl = await loadHighlighter().catch(() => null);
  // Without a highlighter (offline, a stale page) the block keeps no language.
  if (!hl) return null;
  const ext = languageOfFile(name);
  if (knownLanguage(hl, ext)) return ext;
  const guessable = ext === "txt" || ext === "text" || !name.includes(".");
  return guessable ? guessSnippetLanguage(hl, path, text) : null;
}

/**
 * "Save as note" and "Add to note…" for a chat message (the ⋮ menu and the
 * phone's sheet): its text as Markdown under who wrote it, where and when,
 * with a link back; a snippet as a code block; a picture or file as the
 * note's attachment. `save`/`add` are null when the server has no Notes;
 * `dialog` (the note picker of Add to note…) is rendered by the caller.
 */
export function useNoteFromChat(room: ChatRoom, textOf: (m: ChatMessage) => string) {
  const t = useTranslations("notes.capture");
  const tc = useTranslations("chat");
  const enabled = useNotebookEnabled();
  const [picking, setPicking] = useState<ChatMessage | null>(null);

  const build = async (m: ChatMessage): Promise<ChatForNote> => {
    const who = m.own ? tc("you") : m.sender_name || m.sender;
    const header = chatNoteHeader(who, roomTitle(room), formatTime(new Date(m.ts)), raveMessageLink(room.id, m.event_id), {
      from: t("from"),
      date: t("date"),
      open: t("openChat"),
    });
    const media = (m.kind === "media" || m.kind === "sticker") && m.event_id ? m.media : null;
    if (!media) {
      const text = messageMd(m.body ?? "", m.formatted);
      return { title: chatNoteTitle(textOf(m), tc("chatMessage")), body: [header, text].filter(Boolean).join("\n\n") };
    }
    const name = m.filename || m.body || tc("chatMessage");
    // A caption beside the file (not its name repeated).
    const caption = m.body && m.body !== name && m.body !== m.filename ? messageMd(m.body, m.formatted) : "";
    const path = chatMediaPath(room.id, m.event_id);
    if (media.msgtype === "m.file" && isSnippetFile(media.mimetype, name, media.size)) {
      const text = decodeSnippet((await apiBytes(path)).bytes);
      if (text !== null) {
        const code = fence(text, await snippetLanguage(path, name, text));
        return { title: name, body: [header, caption, code].filter(Boolean).join("\n\n") };
      }
    }
    return { title: name, body: [header, caption].filter(Boolean).join("\n\n"), file: { path, name, mime: media.mimetype } };
  };

  const run = (m: ChatMessage, noteId?: string) => {
    build(m)
      .then((msg) => noteFromChat(msg, noteId))
      .then(
        (note) => toast.success(noteId ? t("added", { title: note.title }) : t("saved"), { action: { label: t("open"), onClick: () => showNote(note.id) } }),
        (err) => toast.error(errorMessage(err)),
      );
  };

  const dialog: ReactNode = picking ? (
    <NotePickerDialog
      title={t("addChatToNoteTitle")}
      confirmLabel={t("add")}
      allowTop={false}
      onClose={() => setPicking(null)}
      onPick={(id) => {
        const m = picking;
        setPicking(null);
        if (id) run(m, id);
      }}
    />
  ) : null;

  return {
    save: enabled ? (m: ChatMessage) => run(m) : null,
    add: enabled ? (m: ChatMessage) => setPicking(m) : null,
    picking: !!picking,
    dialog,
  };
}
