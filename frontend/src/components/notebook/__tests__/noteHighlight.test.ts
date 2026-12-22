import { Editor } from "@tiptap/core";
import StarterKit from "@tiptap/starter-kit";
import { afterEach, describe, expect, it } from "vitest";
import { waitFor } from "@testing-library/react";
import { MermaidCodeBlock } from "../noteEditorExtras";

let editor: Editor | null = null;
afterEach(() => {
  editor?.destroy();
  editor = null;
});

const make = (content: object) => {
  editor = new Editor({ element: document.createElement("div"), extensions: [StarterKit.configure({ codeBlock: false }), MermaidCodeBlock], content });
  return editor;
};
const code = (language: string | null, text: string) => ({ type: "codeBlock", attrs: { language }, content: [{ type: "text", text }] });

describe("Notes → syntax colours in the editor", () => {
  it("colours a block of a known language as it is edited, and never changes the text", async () => {
    const e = make({ type: "doc", content: [code("python", "def f():\n    return 1"), code(null, "def plain"), code("mermaid", "graph TD; A-->B")] });
    const before = JSON.stringify(e.getJSON());
    await waitFor(() => expect(e.view.dom.querySelector(".hl-keyword")?.textContent).toBe("def"));
    const blocks = e.view.dom.querySelectorAll("pre");
    expect(blocks[1].querySelector("[class^='hl-']")).toBeNull();
    // Colours are decorations only: the document (what is saved) is as it was.
    expect(JSON.stringify(e.getJSON())).toBe(before);
    // Typing in the block colours the new text too.
    e.commands.insertContentAt(e.state.doc.child(0).nodeSize - 1, "\nimport os");
    await waitFor(() => expect(Array.from(e.view.dom.querySelectorAll("pre")[0].querySelectorAll(".hl-keyword")).map((k) => k.textContent)).toContain("import"));
  });
});
