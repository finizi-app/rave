import { act, render } from "@testing-library/react";
import { useState } from "react";
import { beforeAll, describe, expect, it } from "vitest";
import type { Editor } from "@tiptap/react";

import { RichTextEditor } from "../RichTextEditor";
import {
  injectSignature,
  removeSignatureFromBody,
  replaceSignatureInBody,
} from "@/stores/useComposeStore";

const ALPHA = "<p>Signature Alpha</p>";
const BRAVO = "<p>Signature Bravo</p>";

// jsdom has no layout; ProseMirror asks for rects when scrolling the cursor into view.
beforeAll(() => {
  const noRects = () => [] as unknown as DOMRectList;
  const emptyRect = () => new DOMRect();
  Range.prototype.getClientRects = noRects;
  Range.prototype.getBoundingClientRect = emptyRect;
  Element.prototype.getClientRects = noRects;
});

/** Holds the body like ComposeDialog does: editor changes flow back into it. */
function renderCompose(initialBody: string) {
  const state: { body: string; setBody: (body: string) => void } = {
    body: initialBody,
    setBody: () => {},
  };
  function Harness() {
    const [body, setBody] = useState(initialBody);
    state.body = body;
    state.setBody = setBody;
    return <RichTextEditor content={body} onChange={setBody} />;
  }
  render(<Harness />);
  const editor = () =>
    (document.querySelector(".ProseMirror") as unknown as { editor: Editor }).editor;
  return {
    get body() {
      return state.body;
    },
    async type(text: string) {
      await act(async () => {
        editor().chain().focus("start").insertContent(text).run();
      });
    },
    async update(change: (body: string) => string) {
      await act(async () => state.setBody(change(state.body)));
    },
    html: () => editor().getHTML(),
  };
}

const count = (haystack: string, needle: string) => haystack.split(needle).length - 1;

describe("signature in the editor", () => {
  it("keeps the signature block after typing", async () => {
    const compose = renderCompose(injectSignature("", ALPHA));
    await compose.type("Hello");

    expect(compose.body).toContain('data-signature="true"');
    expect(compose.body).toContain("Signature Alpha");
  });

  it("starts a new message above the signature, not inside it", async () => {
    const compose = renderCompose(injectSignature("", ALPHA));
    await compose.type("Hello");

    const doc = new DOMParser().parseFromString(compose.body, "text/html");
    expect(doc.body.firstElementChild?.outerHTML).toBe("<p>Hello</p>");
    expect(doc.querySelector('[data-signature="true"]')?.textContent).not.toContain("Hello");
  });

  it("replaces the signature when switching identity after typing", async () => {
    const compose = renderCompose(injectSignature("", ALPHA));
    await compose.type("Hello");
    await compose.update((body) => replaceSignatureInBody(body, BRAVO));

    const html = compose.html();
    expect(html).not.toContain("Signature Alpha");
    expect(count(html, "Signature Bravo")).toBe(1);
    expect(count(html, "Hello")).toBe(1);
  });

  it("removes the signature when it is turned off after typing", async () => {
    const compose = renderCompose(injectSignature("", ALPHA));
    await compose.type("Hello");
    await compose.update(removeSignatureFromBody);

    const html = compose.html();
    expect(html).not.toContain("Signature Alpha");
    expect(html).not.toContain("data-signature");
    expect(html).toContain("Hello");
  });

  it("does not stack signatures when toggling off and on again", async () => {
    const compose = renderCompose(injectSignature("", ALPHA));
    await compose.type("Hello");
    await compose.update(removeSignatureFromBody);
    await compose.update((body) => injectSignature(removeSignatureFromBody(body), ALPHA));
    await compose.update(removeSignatureFromBody);
    await compose.update((body) => injectSignature(removeSignatureFromBody(body), ALPHA));

    expect(count(compose.html(), "Signature Alpha")).toBe(1);
  });

  it("keeps an HTML signature's table and inline styles after typing", async () => {
    const html =
      '<table cellpadding="0" style="border-collapse: collapse"><tbody><tr>' +
      '<td style="padding-right: 12px; border-right: 2px solid #0a66c2"><img src="https://example.com/logo.png" width="64"></td>' +
      '<td style="color: #333333; font-size: 13px"><b>Alex Morgan</b></td></tr></tbody></table>';
    const compose = renderCompose(injectSignature("", html));
    await compose.type("Hello");

    const doc = new DOMParser().parseFromString(compose.body, "text/html");
    const sig = doc.querySelector('[data-signature="true"]')!;
    expect(sig.querySelector("table")?.getAttribute("style")).toBe("border-collapse: collapse");
    expect(sig.querySelector("td")?.getAttribute("style")).toBe("padding-right: 12px; border-right: 2px solid #0a66c2");
    expect(sig.querySelectorAll("td")[1]?.getAttribute("style")).toBe("color: #333333; font-size: 13px");
    expect(sig.querySelector("img")?.getAttribute("width")).toBe("64");
    expect(sig.textContent).not.toContain("Hello");
    expect(doc.body.firstElementChild?.outerHTML).toBe("<p>Hello</p>");
  });

  it("replaces an HTML signature as a whole when switching identity", async () => {
    const compose = renderCompose(injectSignature("", '<table><tbody><tr><td>Old table sig</td></tr></tbody></table>'));
    await compose.type("Hello");
    await compose.update((body) => replaceSignatureInBody(body, BRAVO));

    const html = compose.html();
    expect(html).not.toContain("Old table sig");
    expect(html).not.toContain("<table");
    expect(count(html, "Signature Bravo")).toBe(1);
  });

  it("cleans a signature block that came in with the body (an opened draft)", async () => {
    const compose = renderCompose(
      '<p>Hi</p><div class="email-signature" data-signature="true"><p onclick="alert(1)">Sig</p><img src="x" onerror="alert(2)"><script>alert(3)</script></div>',
    );
    await compose.type("Hello");

    const html = compose.html();
    expect(html).toContain("Sig");
    expect(html).not.toMatch(/onclick|onerror|<script/);
    expect(document.querySelector(".ProseMirror")?.innerHTML).not.toMatch(/onclick|onerror|<script/);
  });

  it("shows an HTML signature as one block that is not edited in place and whose links are not followed", async () => {
    renderCompose(injectSignature("", '<table><tbody><tr><td><a href="https://example.com">example.com</a></td></tr></tbody></table>'));
    const block = document.querySelector('.ProseMirror [data-signature="true"]') as HTMLElement;
    expect(block.getAttribute("data-html")).toBe("true");
    expect(block.getAttribute("contenteditable")).toBe("false");
    const click = new MouseEvent("click", { bubbles: true, cancelable: true });
    block.querySelector("a")!.dispatchEvent(click);
    expect(click.defaultPrevented).toBe(true);
  });

  it("lets a plain signature with a link be edited in the mail", async () => {
    const compose = renderCompose(injectSignature("", '<p>Alex <strong>Morgan</strong><br><a href="https://example.com">example.com</a></p>'));
    const block = document.querySelector('.ProseMirror [data-signature="true"]') as HTMLElement;
    expect(block.getAttribute("data-html")).toBeNull();
    expect(block.getAttribute("contenteditable")).not.toBe("false");
    expect(compose.html()).toContain('href="https://example.com"');
  });

  it("keeps a reopened draft's HTML signature locked even without the mark", async () => {
    renderCompose('<p>Hi</p><div class="email-signature" data-signature="true"><table><tbody><tr><td style="color: #333333">Sig</td></tr></tbody></table></div>');
    const block = document.querySelector('.ProseMirror [data-signature="true"]') as HTMLElement;
    expect(block.getAttribute("contenteditable")).toBe("false");
    expect(block.querySelector("td")?.getAttribute("style")).toBe("color: #333333");
  });
});

describe("content set while the editor starts", () => {
  it("is shown once the editor is ready (a signature put in right after compose opens)", async () => {
    const state: { setBody: (body: string) => void } = { setBody: () => {} };
    function Harness() {
      const [body, setBody] = useState("");
      state.setBody = setBody;
      return <RichTextEditor content={body} onChange={setBody} />;
    }
    render(<Harness />);
    // Before the editor's create event: as ComposeDialog does when the editor's code is already loaded.
    act(() => state.setBody(injectSignature("", ALPHA)));
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
    const editor = (document.querySelector(".ProseMirror") as unknown as { editor: Editor }).editor;
    expect(editor.getHTML()).toContain("Signature Alpha");
  });
});
