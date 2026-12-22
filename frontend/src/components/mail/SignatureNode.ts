import { Node, mergeAttributes } from "@tiptap/react";
import { signatureNeedsHtml, sanitizeSignatureHtml } from "@/lib/sanitize";

/** The last signature cleaned, so the editor's HTML on each keystroke does not clean it again. */
let lastClean: { html: string; clean: string } | null = null;

function cleanSignature(html: string): string {
  if (lastClean?.html !== html) lastClean = { html, clean: sanitizeSignatureHtml(html) };
  return lastClean.clean;
}

/** Whether a signature block in the body is an HTML signature (marked so, or a draft's block that is one). */
function isHtmlBlock(el: HTMLElement): boolean {
  return el.getAttribute("data-html") === "true" || signatureNeedsHtml(sanitizeSignatureHtml(el.innerHTML));
}

/**
 * The automatic signature block (see `wrapSignatureHtml`) when it is plain
 * text, links and images: edited in the mail like the rest of the text.
 * Without this node the editor would drop the wrapper div on the first edit,
 * and the old signature could no longer be found to replace or remove when
 * the identity changes or the signature is switched off.
 */
export const SignatureNode = Node.create({
  name: "signature",
  group: "block",
  content: "block+",
  // Pasting or splitting inside the block must not create new signature blocks.
  defining: true,

  parseHTML() {
    return [{ tag: 'div[data-signature="true"]' }];
  },

  renderHTML({ HTMLAttributes }) {
    return ["div", mergeAttributes(HTMLAttributes, { class: "email-signature", "data-signature": "true" }), 0];
  },
});

/**
 * An HTML signature (tables, inline styles: `signatureNeedsHtml`, the rule
 * by which Settings edits it as HTML) as one piece in the editor: its HTML
 * is kept as it is (cleaned by `sanitizeSignatureHtml`) rather than reshaped
 * into the editor's paragraphs, which would lose its layout. It is not edited in place; it is replaced or
 * removed as a whole, and changed in Settings.
 */
export const HtmlSignatureNode = Node.create({
  name: "htmlSignature",
  group: "block",
  atom: true,
  selectable: true,
  draggable: false,
  // Before the plain signature node, which matches the same blocks.
  priority: 110,

  addAttributes() {
    return {
      html: {
        default: "",
        parseHTML: (el: HTMLElement) => el.innerHTML,
        rendered: false,
      },
    };
  },

  parseHTML() {
    return [
      {
        tag: 'div[data-signature="true"]',
        getAttrs: (el) => (isHtmlBlock(el as HTMLElement) ? null : false),
      },
    ];
  },

  renderHTML({ node }) {
    return signatureElement(String(node.attrs.html ?? ""));
  },

  // In the editor: not editable, and its links are not followed (a click
  // would leave the app).
  addNodeView() {
    return ({ node }) => {
      const html = String(node.attrs.html ?? "");
      const dom = signatureElement(html);
      dom.setAttribute("contenteditable", "false");
      dom.addEventListener("click", (e) => {
        if ((e.target as Element | null)?.closest?.("a")) e.preventDefault();
      });
      return {
        dom,
        update: (next) => next.type.name === "htmlSignature" && String(next.attrs.html ?? "") === html,
        ignoreMutation: () => true,
      };
    };
  },
});

function signatureElement(html: string): HTMLDivElement {
  const div = document.createElement("div");
  div.className = "email-signature";
  div.setAttribute("data-signature", "true");
  div.setAttribute("data-html", "true");
  div.innerHTML = cleanSignature(html);
  return div;
}
