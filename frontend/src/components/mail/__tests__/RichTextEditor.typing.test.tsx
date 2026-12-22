import { act, render } from "@testing-library/react";
import { useState } from "react";
import { beforeAll, describe, expect, it } from "vitest";
import type { EditorView } from "@tiptap/pm/view";
import type { Editor } from "@tiptap/react";

import { RichTextEditor } from "../RichTextEditor";

// jsdom has no layout; ProseMirror asks for rects when scrolling the cursor into view.
beforeAll(() => {
  const noRects = () => [] as unknown as DOMRectList;
  const emptyRect = () => new DOMRect();
  Range.prototype.getClientRects = noRects;
  Range.prototype.getBoundingClientRect = emptyRect;
  Element.prototype.getClientRects = noRects;
});

const editorOf = () =>
  (document.querySelector(".ProseMirror") as unknown as { editor: Editor }).editor;

describe("RichTextEditor typing (#104)", () => {
  it("does not write its own edits back when they come back late, so text is not typed backwards", async () => {
    // The parent applies each change one step late, as a slow re-render (or an
    // Android keyboard's composing text) can make it: the editor already has
    // the next keystroke when the previous value comes back as `content`.
    let push: (html: string) => void = () => {};
    function Harness() {
      const [body, setBody] = useState("<p></p>");
      push = setBody;
      return <RichTextEditor content={body} onChange={() => {}} />;
    }
    render(<Harness />);
    await act(async () => {});
    const emittedValues: string[] = [];
    const editor = editorOf();
    editor.on("update", () => emittedValues.push(editor.getHTML()));

    for (const ch of ["h", "e", "j"]) {
      await act(async () => {
        editor.commands.insertContent(ch);
      });
      // The previous value arrives only now.
      const late = emittedValues[emittedValues.length - 2];
      if (late) await act(async () => push(late));
    }
    expect(editor.getText()).toBe("hej");
    expect(editor.state.selection.from).toBe(editor.state.doc.content.size - 1);
  });

  it("still takes content that comes from outside, such as an opened draft", async () => {
    let push: (html: string) => void = () => {};
    function Harness() {
      const [body, setBody] = useState("<p>first</p>");
      push = setBody;
      return <RichTextEditor content={body} onChange={setBody} />;
    }
    render(<Harness />);
    await act(async () => {});
    await act(async () => push("<p>an opened draft</p>"));
    expect(editorOf().getText()).toBe("an opened draft");
  });

  it("keeps the keyboard's caret when the page re-renders before the editor has read the keyboard's text", async () => {
    // An Android keyboard writes its text into the page first; the editor
    // reads it a moment later (ProseMirror waits ~20 ms on Android). The
    // previous keystroke's change re-renders compose in between. That
    // re-render must not move the caret back to where the editor last had
    // it, or the next letter goes in before this one and the text comes out
    // backwards (#104).
    let rerender: () => void = () => {};
    function Harness() {
      const [body, setBody] = useState("<p></p>");
      const [, setTick] = useState(0);
      rerender = () => setTick((n) => n + 1);
      return <RichTextEditor content={body} onChange={setBody} />;
    }
    render(<Harness />);
    await act(async () => {});
    const editor = editorOf();
    const view = editor.view as EditorView & {
      domObserver: { flushSoon: () => void };
    };
    // Focusable in jsdom (a contenteditable alone is not).
    view.dom.setAttribute("tabindex", "0");
    await act(async () => {
      editor.commands.focus("end");
    });

    const keyboardTypes = async (ch: string) => {
      view.domObserver.flushSoon();
      const p = view.dom.querySelector("p")!;
      let text = p.firstChild;
      if (!text || text.nodeType !== Node.TEXT_NODE) {
        p.textContent = "";
        text = p.appendChild(document.createTextNode(""));
      }
      const at = document.getSelection()!.focusOffset;
      const node = text as Text;
      const before = node.data.slice(0, node === document.getSelection()!.focusNode ? at : node.data.length);
      const after = node.data.slice(before.length);
      node.data = before + ch + after;
      document.getSelection()!.collapse(node, before.length + 1);
      document.dispatchEvent(new Event("selectionchange"));
      // Compose re-renders (the previous letter's change) before the read.
      await act(async () => rerender());
      // The editor reads the keyboard's text.
      await act(async () => {
        await new Promise((r) => setTimeout(r, 40));
      });
    };

    for (const ch of ["h", "e", "j"]) await keyboardTypes(ch);
    expect(editor.getText()).toBe("hej");
    expect(editor.state.selection.from).toBe(editor.state.doc.content.size - 1);
  });
});
