import { act, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { describe, expect, it, vi } from "vitest";

// The visual editor stands in as a stub that shows its content and hands
// over the paste handler.
const editor = vi.hoisted(() => ({ onPasteHtml: null as ((html: string) => boolean) | null }));
vi.mock("next/dynamic", () => ({
  default: () =>
    function Stub(props: { content: string; onPasteHtml?: (html: string) => boolean }) {
      editor.onPasteHtml = props.onPasteHtml ?? null;
      return <div data-testid="rich-text-editor">{props.content}</div>;
    },
}));

import { SignatureEditor } from "../SignatureEditor";

const TABLE = '<table><tbody><tr><td style="padding: 4px; position: fixed">Alex</td></tr></tbody></table>';

/** A paste into the visual editor; true when the signature editor took it. */
function paste(html: string): boolean {
  let taken = false;
  act(() => {
    taken = editor.onPasteHtml?.(html) ?? false;
  });
  return taken;
}

function renderEditor(initial: string) {
  const state = { value: initial };
  function Harness() {
    const [value, setValue] = useState(initial);
    state.value = value;
    return <SignatureEditor value={value} onChange={setValue} />;
  }
  render(<Harness />);
  return state;
}

describe("SignatureEditor", () => {
  it("shows the HTML source with Edit HTML and cleans it when switching back", () => {
    const state = renderEditor("<p>Alex</p>");
    expect(screen.getByTestId("rich-text-editor")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Edit HTML" }));
    const source = screen.getByLabelText("Signature HTML") as HTMLTextAreaElement;
    expect(source.value).toBe("<p>Alex</p>");

    fireEvent.change(source, { target: { value: `${TABLE}<script>alert(1)</script><p onclick="x()">Hi</p>` } });
    fireEvent.click(screen.getByRole("button", { name: "Visual editor" }));

    expect(state.value).toBe(
      '<table><tbody><tr><td style="padding: 4px">Alex</td></tr></tbody></table><p>Hi</p>',
    );
    // A table is beyond the visual editor: kept as HTML, with a note instead.
    expect(screen.queryByTestId("rich-text-editor")).toBeNull();
    expect(screen.getByTestId("signature-html-only")).toBeTruthy();
  });

  it("takes pasted HTML with a layout as it is, cleaned", () => {
    const state = renderEditor("");
    expect(paste(`${TABLE}<img src="x" onerror="alert(1)">`)).toBe(true);
    expect(state.value).toBe('<table><tbody><tr><td style="padding: 4px">Alex</td></tr></tbody></table>');
    expect(screen.getByTestId("signature-html-only")).toBeTruthy();
  });

  it("leaves simple pasted text to the visual editor", () => {
    renderEditor("");
    expect(paste("<p><b>Alex</b></p>")).toBe(false);
  });

  it("leaves styled text from a web page to the visual editor", () => {
    renderEditor("");
    expect(paste('<span style="color: #333; font-family: Arial">+46 8 123 45 67</span>')).toBe(false);
  });

  it("appends pasted HTML to a signature already written", () => {
    const state = renderEditor("<p>Best,</p>");
    expect(paste(TABLE)).toBe(true);
    expect(state.value).toBe('<p>Best,</p><table><tbody><tr><td style="padding: 4px">Alex</td></tr></tbody></table>');
  });

  it("clears an HTML-only signature", () => {
    const state = renderEditor(TABLE);
    fireEvent.click(screen.getByRole("button", { name: "Clear signature" }));
    expect(state.value).toBe("");
    expect(screen.getByTestId("rich-text-editor")).toBeTruthy();
  });
});
