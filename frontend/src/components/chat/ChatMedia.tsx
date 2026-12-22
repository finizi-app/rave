"use client";

import { useEffect, useMemo, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { Check, Copy, Download, ExternalLink, File, Film, Image as ImageIcon, Music, Pencil, WrapText, FileCode } from "lucide-react";
import { dragOutHandler } from "@/lib/dragOut";
import { chatDownloadName, chatMediaPath, chatMediaUrl, chatVideoUrl, fitBox, isInlineImage, previewSiteLabel, videoBox, videoRatio } from "@/lib/chatMedia";
import { networkName } from "@/lib/chat";
import { apiBytes } from "@/lib/api";
import { decodeSnippet, guessSnippetLanguage, isSnippetFile, snippetGuessOf, SNIPPET_PREVIEW_LINES, SNIPPET_TYPES, SNIPPET_VIEW_AS, snippetLanguage, snippetTypeOfLanguage } from "@/lib/chatSnippet";
import { cn } from "@/lib/utils";
import { highlighter, highlightTokens, knownLanguage, languageOfFile, loadHighlighter, maybeCode, tokenLines, type Token } from "@/lib/syntax";
import { CHAT_ROOMS_KEY, useSendChatFile } from "@/hooks/useChat";
import { useDeleteChatMessage } from "@/hooks/useChatActions";
import { canDelete } from "@/lib/chatActions";
import { errorMessage } from "@/lib/apiErrors";
import { SnippetDialog, type SnippetDraft } from "./SnippetDialog";
import { useToolbarSlot } from "./MessageToolbar";
import { ImageViewer } from "@/components/shared/ImageViewer";
import { SaveToFilesDialog } from "@/components/files/SaveToFilesDialog";
import { useFilesEnabled } from "@/hooks/useFiles";
import { useServerCapability } from "@/hooks/usePgp";
import { usePlayableVideo, useVideoAspect } from "@/hooks/usePlayableVideo";
import { formatFileSize } from "@/lib/i18n/format";
import { useTranslations } from "@/lib/i18n";
import type { ChatLinkPreview, ChatMedia as Media, ChatMessage, ChatRoomsResponse } from "@/types/chat";

/** Coloured lines of snippets by media path, language and preview/whole: the latest few, for this visit. */
const SNIPPET_TOKENS = new Map<string, Token[][] | null>();
const SNIPPET_TOKENS_MAX = 40;

function snippetTokens(path: string, lang: string, whole: boolean, make: () => Token[][] | null): Token[][] | null {
  const key = `${whole ? "all" : "preview"}\u0000${lang}\u0000${path}`;
  if (SNIPPET_TOKENS.has(key)) {
    const hit = SNIPPET_TOKENS.get(key) ?? null;
    // Most recently used last, so the oldest goes first.
    SNIPPET_TOKENS.delete(key);
    SNIPPET_TOKENS.set(key, hit);
    return hit;
  }
  const made = make();
  SNIPPET_TOKENS.set(key, made);
  if (SNIPPET_TOKENS.size > SNIPPET_TOKENS_MAX) SNIPPET_TOKENS.delete(SNIPPET_TOKENS.keys().next().value!);
  return made;
}

const ICONS: Record<string, typeof File> = { "m.image": ImageIcon, "m.video": Film, "m.audio": Music };

/**
 * A link preview the bridge sent: the picture (through this server, loaded when scrolled near, a GIF
 * as it is so it moves), the site, title and description; the card opens the link in a new tab.
 * Nothing is fetched from the link itself.
 */
export function LinkPreviewCard({ room, eventId, preview }: { room: string; eventId: string; preview: ChatLinkPreview }) {
  const [broken, setBroken] = useState(false);
  let host = "";
  try {
    const u = new URL(preview.url);
    if (u.protocol !== "https:" && u.protocol !== "http:") return null;
    host = u.hostname;
  } catch {
    return null;
  }
  const img = preview.image;
  const box = img ? fitBox(img.width, img.height, 360) : null;
  const text = preview.title || preview.description;
  const site = previewSiteLabel(preview.site, host);
  return (
    <a
      href={preview.url}
      target="_blank"
      rel="noopener noreferrer"
      className="mt-1.5 block max-w-[360px] overflow-hidden rounded-lg border border-border bg-background/60 text-left no-underline hover:bg-accent/40"
      data-testid="chat-link-preview"
    >
      {img && !broken && (
        // eslint-disable-next-line @next/next/no-img-element -- served by the API, not a static asset
        <img
          src={chatMediaUrl(room, eventId, { preview: preview.index })}
          alt=""
          loading="lazy"
          decoding="async"
          referrerPolicy="no-referrer"
          onError={() => setBroken(true)}
          className={box ? "block w-full bg-black/5 object-cover dark:bg-white/10" : "block max-h-64 w-full object-cover"}
          style={box ? { aspectRatio: `${box.width} / ${box.height}` } : undefined}
          data-testid="chat-link-preview-image"
        />
      )}
      <span className="block px-2.5 py-1.5">
        <span className="flex items-center gap-1 text-[11px] text-muted-foreground">
          <ExternalLink className="size-3 shrink-0" aria-hidden />
          {/* The address it opens, always: the site name is the sender's word. */}
          <span className="shrink-0 font-medium" data-testid="chat-link-preview-host">
            {host}
          </span>
          {site && <span className="truncate">· {site}</span>}
        </span>
        {preview.title && <span className="line-clamp-2 block text-sm font-medium text-foreground">{preview.title}</span>}
        {preview.description && <span className="line-clamp-3 block text-xs text-muted-foreground">{preview.description}</span>}
        {!text && <span className="block truncate text-xs text-muted-foreground">{preview.url}</span>}
      </span>
    </a>
  );
}


/** A file to download: its kind, name and size. Dragged out of the browser, it is saved there (#123; `path`: its download). */
function FileCard({ media, name, href, path }: { media: Media; name: string; href: string; path: string }) {
  const tc = useTranslations("common");
  const Icon = ICONS[media.msgtype] ?? File;
  return (
    <a
      href={href}
      download={name}
      onDragStart={dragOutHandler({ mime: media.mimetype, name, path })}
      className="flex min-w-0 max-w-xs items-center gap-2.5 rounded-md bg-black/5 px-2.5 py-2 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
      data-testid="chat-file"
      title={tc("download")}
    >
      <Icon className="size-5 shrink-0 opacity-70" aria-hidden />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-medium">{name}</span>
        {media.size != null && <span className="block text-xs opacity-70">{formatFileSize(media.size)}</span>}
      </span>
      <Download className="size-4 shrink-0 opacity-70" aria-hidden />
    </a>
  );
}

/**
 * A text file in the room (a snippet from Slack, a log, some code): shown in
 * place as a block of code, the first lines until "Show all", with wrap,
 * copy and download. Fetched through this server like any file; one that is
 * not UTF-8 text after all is the file card (onFail).
 */
function SnippetView({
  media,
  name,
  path,
  href,
  onFail,
  onEdit,
}: {
  media: Media;
  name: string;
  path: string;
  href: string;
  onFail: () => void;
  /** Edit it (the user's own, where it can be replaced): its text and the type it is viewed as. */
  onEdit?: ((draft: SnippetDraft) => void) | null;
}) {
  const t = useTranslations("chat");
  const tc = useTranslations("common");
  // The message's toolbar (react, answer, ⋮) sits in the header beside the snippet's own buttons.
  const toolbar = useToolbarSlot();
  const [all, setAll] = useState(false);
  const [wrap, setWrap] = useState(false);
  const [copied, setCopied] = useState(false);
  const text = useQuery({
    queryKey: ["chat-snippet", path],
    queryFn: async () => {
      const { bytes } = await apiBytes(path);
      const decoded = decodeSnippet(bytes);
      if (decoded === null) throw new Error("not text");
      return decoded;
    },
    staleTime: Infinity,
    gcTime: 10 * 60_000,
    retry: false,
  });
  // Not text after all, or not fetched: the parent shows the file card.
  const failed = text.isError;
  useEffect(() => {
    if (failed) onFail();
  }, [failed, onFail]);
  const lines = useMemo(() => text.data?.replace(/\n$/, "").split("\n") ?? [], [text.data]);
  // Syntax colours: as picked under "View as", else by the file's extension (main.rs, deploy.sh),
  // else, for a file named as plain text (snippet.txt) or not at all, highlight.js's guess.
  const ext = languageOfFile(name);
  const guessable = ext === "txt" || ext === "text" || !name.includes(".");
  const [viewAs, setViewAsState] = useState<string | null>(() => SNIPPET_VIEW_AS.get(path) ?? null);
  const setViewAs = (id: string | null) => {
    if (id) SNIPPET_VIEW_AS.set(path, id);
    else SNIPPET_VIEW_AS.delete(path);
    setViewAsState(id);
  };
  const picked = viewAs ? (SNIPPET_TYPES.find((s) => s.id === viewAs) ?? null) : null;
  const [hl, setHl] = useState(highlighter);
  useEffect(() => {
    if (hl || !(picked?.hljs || maybeCode(ext) || guessable)) return;
    let live = true;
    loadHighlighter().then(
      (loaded) => live && setHl(() => loaded),
      () => {
        // Not loaded (offline, a stale page): the text stays plain.
      },
    );
    return () => {
      live = false;
    };
  }, [hl, picked, ext, guessable]);
  // The guess (highlight.js tries a list of languages) is made once per snippet and after the
  // text is shown, not while rendering: the timeline is not held up by it, and a re-render or a
  // snippet scrolled back into view does not guess again.
  const [guessed, setGuessed] = useState(() => snippetGuessOf(path));
  const wantGuess = !!hl && guessable && !knownLanguage(hl, ext) && text.data !== undefined && guessed === undefined;
  useEffect(() => {
    if (!wantGuess || !hl || text.data === undefined) return;
    const data = text.data;
    const id = setTimeout(() => setGuessed(guessSnippetLanguage(hl, path, data)), 0);
    return () => clearTimeout(id);
  }, [wantGuess, hl, path, text.data]);
  const autoLang = !hl ? null : knownLanguage(hl, ext) ? ext : guessable ? (guessed ?? null) : null;
  const lang = picked ? picked.hljs : autoLang;
  // Only the lines shown are coloured (the preview's until "Show all"), each once per snippet.
  const whole = all || lines.length <= SNIPPET_PREVIEW_LINES;
  const coloured = useMemo(() => {
    if (!hl || !lang || text.data === undefined) return null;
    return snippetTokens(path, lang, whole, () => {
      const tokens = highlightTokens(hl, lang, whole ? text.data.replace(/\n$/, "") : lines.slice(0, SNIPPET_PREVIEW_LINES).join("\n"));
      return tokens ? tokenLines(tokens) : null;
    });
  }, [hl, lang, path, whole, lines, text.data]);
  if (failed) return null;
  const shown = all ? lines : lines.slice(0, SNIPPET_PREVIEW_LINES);
  const more = lines.length - shown.length;
  const autoLabel = snippetLanguage(name) ?? snippetTypeOfLanguage(autoLang)?.label ?? null;
  const shownType = (guessable ? null : SNIPPET_TYPES.find((s) => s.ext === ext)) ?? snippetTypeOfLanguage(autoLang);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text.data ?? "");
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      toast.error(t("snippetCopyFailed"));
    }
  };
  const tool = "flex size-7 items-center justify-center rounded hover:bg-black/10 dark:hover:bg-white/15";
  return (
    <div className="w-full overflow-hidden rounded-md border border-border bg-muted/40" data-testid="chat-snippet">
      <div className="flex items-center gap-2 border-b border-border px-2.5 py-1.5">
        <FileCode className="size-4 shrink-0 opacity-70" aria-hidden />
        <span className="min-w-0 flex-1 truncate text-sm font-medium">{name}</span>
        <span className="shrink-0 text-xs opacity-70">
          {[text.data !== undefined ? t("snippetLines", { count: lines.length }) : null, media.size != null ? formatFileSize(media.size) : null]
            .filter(Boolean)
            .join(" · ")}
        </span>
        {toolbar}
        <select
          value={viewAs ?? "auto"}
          onChange={(e) => setViewAs(e.target.value === "auto" ? null : e.target.value)}
          aria-label={t("snippetViewAs")}
          title={t("snippetViewAs")}
          data-testid="chat-snippet-view-as"
          className="h-7 shrink-0 rounded border-0 bg-transparent px-1 text-xs opacity-80 hover:bg-black/10 dark:hover:bg-white/15"
        >
          <option value="auto">{autoLabel ?? t("snippetPlainText")}</option>
          {SNIPPET_TYPES.map((s) => (
            <option key={s.id} value={s.id}>
              {s.label ?? t("snippetPlainText")}
            </option>
          ))}
        </select>
        <button type="button" className={cn(tool, wrap && "bg-black/10 dark:bg-white/15")} onClick={() => setWrap((w) => !w)} aria-pressed={wrap} aria-label={t("snippetWrap")} title={t("snippetWrap")} data-testid="chat-snippet-wrap-toggle">
          <WrapText className="size-4" aria-hidden />
        </button>
        <button type="button" className={tool} onClick={() => void copy()} disabled={text.data === undefined} aria-label={t("snippetCopy")} title={t("snippetCopy")} data-testid="chat-snippet-copy">
          {copied ? <Check className="size-4" aria-hidden /> : <Copy className="size-4" aria-hidden />}
        </button>
        {onEdit && (
          <button
            type="button"
            className={tool}
            // The type it is shown as: picked under View as, else its extension's, else the guess.
            onClick={() => onEdit({ name, content: text.data ?? "", type: viewAs ?? shownType?.id ?? null })}
            disabled={text.data === undefined}
            aria-label={t("snippetEdit")}
            title={t("snippetEdit")}
            data-testid="chat-snippet-edit"
          >
            <Pencil className="size-4" aria-hidden />
          </button>
        )}
        <a href={href} download={name} className={tool} aria-label={tc("download")} title={tc("download")} >
          <Download className="size-4" aria-hidden />
        </a>
      </div>
      {text.data === undefined ? (
        <div className="h-16 animate-pulse bg-black/5 dark:bg-white/5" aria-busy="true" />
      ) : (
        <pre
          className={cn("max-h-[32rem] overflow-auto p-2.5 font-mono text-xs leading-relaxed [tab-size:4]", wrap ? "whitespace-pre-wrap break-words" : "whitespace-pre")}
          data-testid="chat-snippet-text"
        >
          {shown.map((line, i) => (
            <div key={i} className="flex">
              <span className="w-8 shrink-0 select-none pr-3 text-right opacity-40" aria-hidden>
                {i + 1}
              </span>
              <code className="min-w-0 flex-1">
                {coloured?.[i]
                  ? coloured[i].length
                    ? coloured[i].map((tok, j) => (tok.cls ? <span key={j} className={tok.cls}>{tok.text}</span> : tok.text))
                    : "\u200b"
                  : line || "\u200b"}
              </code>
            </div>
          ))}
        </pre>
      )}
      {(more > 0 || (all && lines.length > SNIPPET_PREVIEW_LINES)) && (
        <button type="button" onClick={() => setAll((a) => !a)} className="w-full border-t border-border px-2.5 py-1.5 text-left text-xs font-medium hover:bg-black/5 dark:hover:bg-white/10" data-testid="chat-snippet-more">
          {more > 0 ? t("snippetShowAll", { count: lines.length }) : t("snippetShowLess")}
        </button>
      )}
    </div>
  );
}

/**
 * A video this browser cannot play: its picture (when the sender gave one),
 * why it does not play, and the file to download or save to Files.
 */
function UnplayableVideo({
  media,
  name,
  poster,
  ratio,
  href,
  onSaveToFiles,
}: {
  media: Media;
  name: string;
  poster: string | null;
  /** The picture's shape when the message does not say (the poster's or the video's). */
  ratio: number | null;
  href: string;
  onSaveToFiles: (() => void) | null;
}) {
  const t = useTranslations("chat");
  const tf = useTranslations("files");
  const box = videoBox(media, ratio);
  return (
    <div className="flex max-w-[360px] flex-col overflow-hidden rounded-lg bg-black/5 dark:bg-white/10" data-testid="chat-video-unplayable">
      {poster && (
        // eslint-disable-next-line @next/next/no-img-element -- served by the API, not a static asset
        <img
          src={poster}
          alt={name}
          loading="lazy"
          decoding="async"
          className="block w-full bg-black object-cover"
          style={box ? { aspectRatio: `${box.width} / ${box.height}` } : undefined}
        />
      )}
      <div className="flex flex-col gap-1.5 px-2.5 py-2">
        <p className="flex items-start gap-1.5 text-xs text-muted-foreground">
          <Film className="mt-0.5 size-3.5 shrink-0" aria-hidden />
          {t("videoUnplayable")}
        </p>
        <div className="flex items-center gap-3 text-sm">
          <a href={href} download={name} className="flex min-w-0 items-center gap-1 font-medium underline-offset-2 hover:underline">
            <Download className="size-4 shrink-0" aria-hidden />
            <span className="truncate">{name}</span>
            {media.size != null && <span className="shrink-0 text-xs font-normal opacity-70">{formatFileSize(media.size)}</span>}
          </a>
          {onSaveToFiles && (
            <button type="button" onClick={onSaveToFiles} className="shrink-0 text-xs underline-offset-2 hover:underline">
              {tf("saveToFiles")}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

/**
 * A media message's file in the timeline: a picture (its thumbnail, loaded
 * when scrolled near; click opens it large), a video or audio player (nothing
 * loads until played), else a file card to download. The bytes come through
 * this server (GET /chat/rooms/{room}/media/{event}), decrypted there.
 */
export function ChatMediaView({ room, m }: { room: string; m: ChatMessage }) {
  const t = useTranslations("chat");
  const [open, setOpen] = useState(false);
  const [broken, setBroken] = useState(false);
  const [saving, setSaving] = useState(false);
  const transcode = useServerCapability("video_transcode", false);
  const video = usePlayableVideo(transcode && m.event_id && m.media?.msgtype === "m.video" ? chatVideoUrl(room, m.event_id) : null);
  // The picture before Play: the sender's thumbnail, else a frame the server takes.
  const videoThumbs = useServerCapability("video_thumbs", false);
  const isVideo = m.media?.msgtype === "m.video" && !!m.event_id;
  const poster =
    !isVideo || !m.event_id || !m.media ? null
    : m.media.thumbnail ? chatMediaUrl(room, m.event_id, { thumbnail: true })
    : videoThumbs ? chatMediaUrl(room, m.event_id, { frame: true })
    : null;
  const aspect = useVideoAspect(isVideo && m.media ? videoRatio(m.media) : null, poster);
  const filesOn = useFilesEnabled();
  const qc = useQueryClient();
  const [editing, setEditing] = useState<SnippetDraft | null>(null);
  const send = useSendChatFile(room);
  const del = useDeleteChatMessage(room);
  const media = m.media;
  if (!media || !m.event_id) return null;
  const roomInfo = qc.getQueryData<ChatRoomsResponse>(CHAT_ROOMS_KEY)?.rooms.find((r) => r.id === room);
  const network = roomInfo?.network ?? null;
  const saveAs = chatDownloadName(m.filename, media.msgtype, media.mimetype, m.ts, network ? networkName(network) : null);
  const name = (media.msgtype === "m.sticker" ? m.body : null) || saveAs;
  const url = chatMediaUrl(room, m.event_id);
  const download = chatMediaUrl(room, m.event_id, { download: true, name: saveAs });
  const picture = (media.msgtype === "m.image" || media.msgtype === "m.sticker") && isInlineImage(media.mimetype ?? "image/");

  if (picture && !broken) {
    const sticker = media.msgtype === "m.sticker";
    const box = fitBox(media.width ?? media.thumbnail?.width, media.height ?? media.thumbnail?.height, sticker ? 160 : 320);
    const src = media.thumbnail ? chatMediaUrl(room, m.event_id, { thumbnail: true }) : url;
    return (
      <>
        <button
          type="button"
          onClick={() => setOpen(true)}
          className="block max-w-full overflow-hidden rounded-lg bg-black/5 dark:bg-white/10"
          style={box ? { width: box.width, aspectRatio: `${box.width} / ${box.height}` } : undefined}
          aria-label={t("openPicture", { name })}
          data-testid="chat-image"
        >
          {/* eslint-disable-next-line @next/next/no-img-element -- served by the API, not a static asset */}
          <img
            src={src}
            alt={name}
            loading="lazy"
            decoding="async"
            onError={() => setBroken(true)}
            className={box ? "size-full object-cover" : "max-h-80 max-w-full"}
          />
        </button>
        {open && (
          <ImageViewer
            src={url}
            download={download}
            name={name}
            onSaveToFiles={filesOn ? () => setSaving(true) : null}
            onClose={() => setOpen(false)}
          />
        )}
        {saving && <SaveToFilesDialog chatFile={{ roomId: room, eventId: m.event_id, filename: saveAs }} onClose={() => setSaving(false)} />}
      </>
    );
  }

  if (media.msgtype === "m.video" && video.stage === "unplayable") {
    return (
      <>
        <UnplayableVideo
          media={media}
          name={name}
          poster={poster}
          ratio={aspect.ratio}
          href={download}
          onSaveToFiles={filesOn ? () => setSaving(true) : null}
        />
        {saving && <SaveToFilesDialog chatFile={{ roomId: room, eventId: m.event_id, filename: saveAs }} onClose={() => setSaving(false)} />}
      </>
    );
  }

  if (media.msgtype === "m.video" && video.stage !== "broken") {
    // Sized before it plays (the poster alone would be its size until then), and kept through
    // Play and the switch to the conversion.
    const box = videoBox(media, aspect.ratio);
    return (
      <div className="relative max-w-full" style={box ? { width: box.width } : undefined}>
        <video
          // A new element for the conversion: it plays at once (the original failed on Play).
          key={video.isConverted ? "converted" : "original"}
          controls
          preload={video.preload}
          autoPlay={video.autoPlay}
          onPlay={video.onPlay}
          poster={poster ?? undefined}
          src={video.isConverted ? chatVideoUrl(room, m.event_id) : url}
          // A format the browser cannot decode (an iPhone's or Samsung's HEVC, often 10-bit HDR,
          // in Chrome or Firefox on Linux) plays as the server's H.264 of it where the server
          // converts; else, or when that fails too, it says so with the download beside it. Any
          // other failure is the plain file card.
          onError={video.onError}
          onLoadedMetadata={(e) => {
            aspect.onLoadedMetadata(e);
            video.onLoadedMetadata(e);
          }}
          onLoadedData={video.onReady}
          className="block max-h-96 max-w-full rounded-lg bg-black"
          style={box ? { width: box.width, aspectRatio: `${box.width} / ${box.height}` } : undefined}
          data-testid="chat-video"
          data-converted={video.isConverted ? "1" : undefined}
          aria-label={name}
          aria-busy={video.converting || undefined}
        />
        {video.converting && (
          <p className="pointer-events-none absolute inset-x-0 top-0 rounded-t-lg bg-black/60 px-2 py-1 text-xs text-white" role="status" data-testid="chat-video-converting">
            {t("videoConverting")}
          </p>
        )}
      </div>
    );
  }

  if (media.msgtype === "m.audio" && !broken) {
    return (
      <div className="flex max-w-xs flex-col gap-1" data-testid="chat-audio">
        <audio controls preload="none" src={url} onError={() => setBroken(true)} className="w-72 max-w-full" aria-label={name} />
        <a href={download} download={name} className="truncate text-xs underline-offset-2 opacity-70 hover:underline">
          {name}
        </a>
      </div>
    );
  }

  if (media.msgtype === "m.file" && !broken && isSnippetFile(media.mimetype, m.filename ?? name, media.size)) {
    return (
      <>
        <SnippetView
          media={media}
          name={name}
          path={chatMediaPath(room, m.event_id)}
          href={download}
          onFail={() => setBroken(true)}
          // Not a thread's first message (its answers would lose their root) nor one with a
          // caption (the new file would be sent without it).
          onEdit={m.own && canDelete(m, roomInfo?.features) && !m.thread_replies && !m.body ? setEditing : null}
        />
        {editing && (
          <SnippetDialog
            initial={editing}
            onClose={() => setEditing(null)}
            onAdd={(file) => {
              // A file cannot be changed in place over the bridges: the new one is sent (in the same
              // thread, answering the same message), then the old one deleted; when sending fails the
              // old one stays. A promise chain, not mutate()'s callbacks: those are dropped when this
              // message leaves the timeline (the new one arriving), and the old one would stay.
              send
                .mutateAsync({ file, options: { thread: m.thread_root ?? null, replyTo: m.in_reply_to?.event_id ?? null } })
                .then(
                  () => del.mutateAsync(m.event_id).catch((e: unknown) => toast.error(t("deleteFailed", { error: errorMessage(e) }))),
                  (e: unknown) => toast.error(errorMessage(e)),
                );
            }}
          />
        )}
      </>
    );
  }

  return <FileCard media={media} name={name} href={download} path={chatMediaPath(room, m.event_id, { download: true, name: saveAs })} />;
}
