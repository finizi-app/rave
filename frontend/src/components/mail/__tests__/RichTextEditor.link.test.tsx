import { act, fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useState } from "react";
import { beforeAll, describe, expect, it, vi } from "vitest";

import { RichTextEditor } from "../RichTextEditor";

vi.mock("@/lib/api", () => ({ apiGet: vi.fn(async () => []), apiPost: vi.fn(), apiPut: vi.fn(), apiDelete: vi.fn() }));

// jsdom has no layout; ProseMirror asks for rects when scrolling the cursor into view.
beforeAll(() => {
  const noRects = () => [] as unknown as DOMRectList;
  Range.prototype.getClientRects = noRects;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
  Element.prototype.getClientRects = noRects;
});

function renderEditor(body: string) {
  const state = { body };
  function Harness() {
    const [b, setB] = useState(body);
    state.body = b;
    return <RichTextEditor content={b} onChange={setB} />;
  }
  render(
    <QueryClientProvider client={new QueryClient()}>
      <Harness />
    </QueryClientProvider>,
  );
  return state;
}

async function openLinkDialog() {
  await act(async () => {
    fireEvent.mouseDown(screen.getByTitle("Link"));
  });
  return screen.getByRole("dialog", { name: "Link" });
}

describe("the link dialog in the editor", () => {
  it("asks for the address in Rave's dialog; with nothing selected the address becomes the link", async () => {
    const prompt = vi.spyOn(window, "prompt");
    const editor = renderEditor("<p></p>");
    await openLinkDialog();
    expect(prompt).not.toHaveBeenCalled();
    const url = screen.getByLabelText("URL") as HTMLInputElement;
    expect(url.value).toBe("");
    expect(screen.queryByRole("button", { name: "Remove link" })).toBeNull();
    expect((screen.getByRole("button", { name: "OK" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.change(url, { target: { value: "https://example.com" } });
    await act(async () => {
      fireEvent.keyDown(url, { key: "Enter" });
    });
    expect(screen.queryByRole("dialog", { name: "Link" })).toBeNull();
    expect(editor.body).toMatch(/<a [^>]*href="https:\/\/example\.com"[^>]*>https:\/\/example\.com<\/a>/);
    prompt.mockRestore();
  });

  it("fills in the link the cursor is on and changes it", async () => {
    const editor = renderEditor('<p><a href="https://old.example">old</a></p>');
    await openLinkDialog();
    const url = screen.getByLabelText("URL") as HTMLInputElement;
    expect(url.value).toBe("https://old.example");
    fireEvent.change(url, { target: { value: "https://new.example" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "OK" }));
    });
    expect(editor.body).toMatch(/<a [^>]*href="https:\/\/new\.example"[^>]*>old<\/a>/);
  });

  it("takes the link off with Remove link", async () => {
    const editor = renderEditor('<p><a href="https://old.example">old</a></p>');
    await openLinkDialog();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Remove link" }));
    });
    expect(editor.body).not.toContain("<a");
    expect(editor.body).toContain("old");
  });

  it("changes nothing on Escape", async () => {
    const editor = renderEditor('<p><a href="https://old.example">old</a></p>');
    const before = editor.body;
    await openLinkDialog();
    const outside = vi.fn();
    window.addEventListener("keydown", outside);
    await act(async () => {
      fireEvent.keyDown(screen.getByLabelText("URL"), { key: "Escape" });
    });
    window.removeEventListener("keydown", outside);
    expect(screen.queryByRole("dialog", { name: "Link" })).toBeNull();
    // Stopped before it reaches the compose dialog (which would close).
    expect(outside).not.toHaveBeenCalled();
    expect(editor.body).toBe(before);
  });
});
