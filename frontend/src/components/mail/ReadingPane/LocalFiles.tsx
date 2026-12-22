"use client";

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { FileText, File, FileImage, Mail } from "lucide-react";
import { toBase64, type MimeFile } from "@/lib/mime";
import { AttachmentPreviewer } from "./AttachmentPreviewer";
import { formatFileSize } from "./utils";

function iconOf(contentType: string) {
  if (contentType === "message/rfc822") return Mail;
  if (contentType.startsWith("image/")) return FileImage;
  if (contentType === "application/pdf" || contentType.startsWith("text/")) return FileText;
  return File;
}

/**
 * A file's URL. A blob: URL has this app's origin, so a type that runs script
 * when opened as a page (HTML, XML, SVG) never gets its own type there: it is
 * a download. An SVG is shown from a data: URL, which no browser opens as a
 * page.
 */
function urlOf(f: MimeFile): string {
  const type = f.contentType.split(";")[0].trim().toLowerCase();
  if (type === "image/svg+xml") return `data:image/svg+xml;base64,${toBase64(f.data)}`;
  return URL.createObjectURL(new Blob([f.data as BlobPart], { type: localBlobType(f.contentType) }));
}

/**
 * The type a decrypted file's blob gets. The sender names the type, and a
 * blob: URL lives in Rave's origin, so only types a browser shows passively
 * keep theirs (images other than SVG, PDF, plain text, audio, video);
 * everything else, HTML and XML included, is a download
 * (application/octet-stream). The previewer goes by the file's own type, so
 * it still shows an attached message or a text file.
 */
export function localBlobType(contentType: string): string {
  const type = contentType.split(";")[0].trim().toLowerCase();
  if (type === "text/plain") return contentType.trim();
  if (type === "application/pdf") return type;
  if (type.startsWith("image/") && type !== "image/svg+xml" && !type.endsWith("+xml")) return type;
  if (type.startsWith("audio/") || type.startsWith("video/")) return type;
  return "application/octet-stream";
}

/**
 * Files only this browser has (a decrypted message's, an attached message's):
 * a bar of them, each opening the attachment preview, paged through like a
 * message's attachments. Their blob: URLs are freed when the bar goes.
 */
export function LocalFiles({ files, testId, badge }: {
  files: MimeFile[];
  testId?: string;
  /** Something shown on a file's chip (a decrypted file's own signature status). */
  badge?: (index: number) => ReactNode;
}) {
  const [previewIndex, setPreviewIndex] = useState<number | null>(null);
  const urls = useMemo(() => files.map(urlOf), [files]);
  useEffect(() => () => urls.forEach((u) => URL.revokeObjectURL(u)), [urls]);
  // As the previewer lists a message's attachments: the id is the position.
  const metas = useMemo(
    () =>
      files.map((f, i) => ({
        id: String(i),
        filename: f.filename,
        content_type: f.contentType,
        size: f.data.length,
        content_id: null,
        inline: false,
      })),
    [files],
  );
  return (
    <>
      <div className="flex shrink-0 flex-wrap gap-2 border-b border-border px-4 py-2" data-testid={testId}>
        {files.map((f, i) => {
          const Icon = iconOf(f.contentType);
          return (
            <button
              key={urls[i]}
              type="button"
              onClick={() => setPreviewIndex(i)}
              className="inline-flex shrink-0 items-center gap-1.5 rounded-md border border-border bg-muted/50 px-2.5 py-1 text-xs text-foreground transition-colors hover:bg-accent active:bg-accent/70"
            >
              <Icon className="size-3.5 shrink-0 text-muted-foreground" />
              <span className="max-w-[200px] truncate">{f.filename}</span>
              <span className="text-muted-foreground">({formatFileSize(f.data.length)})</span>
              {badge?.(i)}
            </button>
          );
        })}
      </div>
      {previewIndex !== null && (
        <AttachmentPreviewer
          attachments={metas}
          baseUrl=""
          accountId={null}
          initialIndex={previewIndex}
          onClose={() => setPreviewIndex(null)}
          urlOf={(a) => urls[Number(a.id)]}
        />
      )}
    </>
  );
}
