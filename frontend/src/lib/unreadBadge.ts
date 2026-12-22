import type { Folder } from "@/types/folder";

const SKIP_ATTRIBUTES = ["\\junk", "\\trash", "\\drafts", "\\sent"];
const SKIP_NAMES = ["spam", "junk", "trash"];

/**
 * Unread messages to show in the tab and on the Mail icon: every subscribed folder
 * except spam and trash (by special-use attribute, or by name for servers without
 * one), drafts and sent (by special-use attribute), and shared mailboxes' folders.
 */
export function totalUnread(folders: Folder[]): number {
  return folders
    .filter((f) => f.is_subscribed && !f.shared)
    .filter((f) => !f.attributes.some((a) => SKIP_ATTRIBUTES.includes(a.toLowerCase())))
    .filter((f) => {
      const leaf = f.name.split(f.delimiter ?? "/").pop()?.toLowerCase() ?? "";
      return !SKIP_NAMES.includes(f.name.toLowerCase()) && !SKIP_NAMES.includes(leaf);
    })
    .reduce((sum, f) => sum + Math.max(0, f.unread_count), 0);
}

export function badgeText(count: number): string {
  return count > 99 ? "99+" : String(count);
}

let baseIcon: HTMLImageElement | null = null;
let baseHref: string | null = null;

function iconLink(): HTMLLinkElement {
  let link = document.querySelector<HTMLLinkElement>("link[rel~='icon']");
  if (!link) {
    link = document.createElement("link");
    link.rel = "icon";
    document.head.appendChild(link);
  }
  return link;
}

/** Draw the unread count onto the favicon (or restore the plain icon at 0). */
export function setFaviconBadge(count: number): void {
  const link = iconLink();
  if (baseHref === null) baseHref = link.href || "/favicon.ico";
  if (count <= 0) {
    link.href = baseHref;
    return;
  }
  const draw = (img: HTMLImageElement) => {
    const size = 64;
    const canvas = document.createElement("canvas");
    canvas.width = size;
    canvas.height = size;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.drawImage(img, 0, 0, size, size);
    const text = badgeText(count);
    const r = text.length > 2 ? 22 : 18;
    const cx = size - r;
    const cy = r;
    ctx.fillStyle = "#dc2626";
    ctx.beginPath();
    ctx.arc(cx, cy, r, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = "#ffffff";
    ctx.font = `bold ${text.length > 2 ? 20 : 26}px sans-serif`;
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(text, cx, cy + 1);
    link.href = canvas.toDataURL("image/png");
  };
  if (baseIcon?.complete) {
    draw(baseIcon);
    return;
  }
  const img = new Image();
  img.onload = () => {
    baseIcon = img;
    draw(img);
  };
  img.src = baseHref;
}
