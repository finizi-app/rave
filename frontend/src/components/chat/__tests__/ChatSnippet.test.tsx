import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RoomView } from "../RoomView";
import { json } from "@/test/chatServer";
import { clearChatDrafts } from "@/lib/chatDrafts";
import type { ChatMessage, ChatRoom } from "@/types/chat";

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

const T0 = new Date(2026, 5, 1, 12, 0).getTime();
const ROOM: ChatRoom = {
  id: "!team:chat.example.com",
  name: "Team",
  network: null,
  is_group: true,
  direct: false,
  unread: 0,
  notifications: 0,
  ts: T0,
  last: null,
  avatar: null,
};
const enc = encodeURIComponent(ROOM.id);
const msg = (n: number, over: Partial<ChatMessage> = {}): ChatMessage => ({
  event_id: `$e${n}`,
  sender: "@bob:chat.example.com",
  sender_name: "Bob",
  own: false,
  ts: T0 + n * 60_000,
  body: `message ${n}`,
  formatted: null,
  kind: "message",
  msgtype: "m.text",
  ...over,
});
const fileMsg = (n: number, filename: string, mimetype: string | null, size: number | null): ChatMessage =>
  msg(n, {
    kind: "media",
    msgtype: "m.file",
    filename,
    body: null,
    media: { msgtype: "m.file", mimetype, size, width: null, height: null, duration: null, mxc: "mxc://chat.example.com/x", encrypted: false, thumbnail: null },
  });

function setup(messages: ChatMessage[], files: Record<string, BodyInit> = {}, sending?: Promise<void>) {
  const sent: FormData[] = [];
  const deleted: string[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input).replace(/^.*\/api/, "");
    const method = init?.method ?? "GET";
    if (method === "GET" && path === `/chat/rooms/${enc}/timeline?back=50`) return json(200, { messages, utd: 0, prev_available: false });
    if (method === "POST" && path === `/chat/rooms/${enc}/attachments`) {
      sent.push(init?.body as FormData);
      await sending;
      return json(200, { status: "sent" });
    }
    if (method === "POST") return json(200, { status: "ok" });
    if (method === "DELETE") {
      deleted.push(path);
      return json(200, { status: "ok" });
    }
    const media = path.match(/\/media\/([^?]+)$/);
    if (media && files[decodeURIComponent(media[1])] !== undefined) return new Response(files[decodeURIComponent(media[1])], { status: 200 });
    return json(404, { error: "not found" });
  });
  vi.stubGlobal("fetch", fetchMock);
  const { unmount } = render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <RoomView room={ROOM} />
    </QueryClientProvider>,
  );
  return { sent, deleted, fetchMock, unmount };
}

afterEach(() => {
  clearChatDrafts();
  vi.unstubAllGlobals();
});

describe("chat text snippets", () => {
  it("writes a snippet in a dialog from + and sends it as a text file with the message", async () => {
    const { sent } = setup([msg(1)]);
    await screen.findByText("message 1");
    fireEvent.click(screen.getByTestId("chat-add"));
    fireEvent.click(screen.getByTestId("chat-add-snippet"));
    const dialog = await screen.findByTestId("chat-snippet-dialog");
    const add = within(dialog).getByTestId("chat-snippet-add") as HTMLButtonElement;
    expect(add.disabled).toBe(true);
    fireEvent.change(within(dialog).getByTestId("chat-snippet-content"), { target: { value: '{"build": "green"}' } });
    // Detected as JSON until another type is picked.
    expect((within(dialog).getByTestId("chat-snippet-type") as HTMLSelectElement).selectedOptions[0].textContent).toBe("Auto-detect (JSON)");
    fireEvent.change(within(dialog).getByTestId("chat-snippet-name"), { target: { value: "status" } });
    fireEvent.click(add);
    expect(screen.queryByTestId("chat-snippet-dialog")).toBeNull();
    // Staged like any file: nothing sent until Send.
    await waitFor(() => expect(screen.getByTestId("chat-staged").textContent).toContain("status.json"));
    expect(sent).toHaveLength(0);
    fireEvent.click(screen.getByTestId("chat-send"));
    await waitFor(() => expect(sent).toHaveLength(1));
    const file = sent[0].get("file") as File;
    expect(file.name).toBe("status.json");
    expect(file.type).toBe("text/plain");
    expect(await file.text()).toBe('{"build": "green"}');
  });

  it("opens the snippet dialog with Ctrl+Shift+Enter in the composer", async () => {
    setup([msg(1)]);
    await screen.findByText("message 1");
    const field = screen.getByTestId("chat-composer").querySelector("textarea") as HTMLTextAreaElement;
    fireEvent.keyDown(field, { key: "Enter", ctrlKey: true, shiftKey: true });
    expect(await screen.findByTestId("chat-snippet-dialog")).toBeTruthy();
  });

  it("shows a text file in place, the first lines until Show all, and other files as cards", async () => {
    const long = Array.from({ length: 30 }, (_, i) => `line ${i + 1}`).join("\n");
    setup(
      [fileMsg(1, "build.log", "text/plain", long.length), fileMsg(2, "report.pdf", "application/pdf", 2048), fileMsg(3, "data.txt", "text/plain", 4)],
      { $e1: long, $e3: new Uint8Array([0xff, 0xfe, 0x00, 0x41]) },
    );
    const snippet = await screen.findByTestId("chat-snippet");
    await waitFor(() => expect(within(snippet).getByTestId("chat-snippet-text").textContent).toContain("line 12"));
    expect(snippet.textContent).toContain("build.log");
    expect(snippet.textContent).toContain("30 lines");
    expect(within(snippet).getByTestId("chat-snippet-text").textContent).not.toContain("line 13");
    fireEvent.click(within(snippet).getByTestId("chat-snippet-more"));
    expect(within(snippet).getByTestId("chat-snippet-text").textContent).toContain("line 30");
    expect(within(snippet).getByTestId("chat-snippet-more").textContent).toBe("Show less");
    // The PDF is a card, and a ".txt" that is not text falls back to one.
    await waitFor(() => expect(screen.getAllByTestId("chat-file").map((c) => c.textContent)).toEqual([expect.stringContaining("report.pdf"), expect.stringContaining("data.txt")]));
    expect(screen.getAllByTestId("chat-snippet")).toHaveLength(1);
  });

  it("guesses the language of a snippet named as plain text, and View as picks another", async () => {
    const ts = 'import { describe, expect, it } from "vitest";\n\ninterface Box { x: number; y: number }\nconst area = (b: Box): number => b.x * b.y;\nexport function check(): void {\n  expect(area({ x: 2, y: 3 })).toBe(6);\n}\n';
    setup([fileMsg(7, "snippet.txt", "text/plain", ts.length)], { $e7: ts });
    const snippet = await screen.findByTestId("chat-snippet");
    await waitFor(() => expect(snippet.querySelector(".hl-keyword")).not.toBeNull());
    const viewAs = within(snippet).getByTestId("chat-snippet-view-as") as HTMLSelectElement;
    expect(viewAs.selectedOptions[0].textContent).toBe("TypeScript");
    fireEvent.change(viewAs, { target: { value: "text" } });
    expect(snippet.querySelector("[class^='hl-']")).toBeNull();
  });

  it("detects the language when writing a snippet", async () => {
    const { sent } = setup([msg(1)]);
    await screen.findByText("message 1");
    fireEvent.click(screen.getByTestId("chat-add"));
    fireEvent.click(screen.getByTestId("chat-add-snippet"));
    const dialog = await screen.findByTestId("chat-snippet-dialog");
    fireEvent.change(within(dialog).getByTestId("chat-snippet-content"), {
      target: { value: "use std::collections::HashMap;\n\nfn main() {\n    let mut m: HashMap<&str, i32> = HashMap::new();\n    m.insert(\"a\", 1);\n    println!(\"{:?}\", m);\n}\n" },
    });
    await waitFor(() => expect((within(dialog).getByTestId("chat-snippet-type") as HTMLSelectElement).selectedOptions[0].textContent).toBe("Auto-detect (Rust)"));
    fireEvent.click(within(dialog).getByTestId("chat-snippet-add"));
    await waitFor(() => expect(screen.getByTestId("chat-staged").textContent).toContain("snippet.rs"));
    fireEvent.click(screen.getByTestId("chat-send"));
    await waitFor(() => expect(sent).toHaveLength(1));
  });

  it("colours a snippet by its file's extension, and leaves a log plain", async () => {
    setup([fileMsg(1, "main.rs", "text/plain", 30), fileMsg(2, "app.log", "text/plain", 20)], { $e1: 'fn main() {\n    let x = "a";\n}', $e2: "fn not code here" });
    await waitFor(() => expect(screen.getAllByTestId("chat-snippet")).toHaveLength(2));
    const [rust, log] = screen.getAllByTestId("chat-snippet");
    await waitFor(() => expect(rust.querySelector(".hl-keyword")?.textContent).toBe("fn"));
    expect(within(rust).getByTestId("chat-snippet-text").textContent).toContain('let x = "a";');
    expect(rust.textContent).toContain("Rust");
    await waitFor(() => expect(within(log).getByTestId("chat-snippet-text").textContent).toContain("fn not code here"));
    expect(log.querySelector("[class^='hl-']")).toBeNull();
  });

  it("edits one's own snippet: a new one is sent in its place and the old one deleted", async () => {
    const ts = "const a = 1;\n";
    const own = { ...fileMsg(8, "snippet.txt", "text/plain", ts.length), own: true, redactable: true, sender: "@me:chat.example.com" };
    const theirs = fileMsg(9, "notes.txt", "text/plain", 5);
    const { sent, deleted } = setup([own, theirs], { $e8: ts, $e9: "hello" });
    await waitFor(() => expect(screen.getAllByTestId("chat-snippet")).toHaveLength(2));
    const [mine, other] = screen.getAllByTestId("chat-snippet");
    expect(within(other).queryByTestId("chat-snippet-edit")).toBeNull();
    await waitFor(() => expect((within(mine).getByTestId("chat-snippet-edit") as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(within(mine).getByTestId("chat-snippet-edit"));
    const dialog = await screen.findByTestId("chat-snippet-dialog");
    expect(dialog.textContent).toContain("Edit snippet");
    // The name without its plain-text extension, so the type names it again.
    expect((within(dialog).getByTestId("chat-snippet-name") as HTMLInputElement).value).toBe("snippet");
    expect((within(dialog).getByTestId("chat-snippet-content") as HTMLTextAreaElement).value).toBe(ts);
    const save = within(dialog).getByTestId("chat-snippet-add") as HTMLButtonElement;
    expect(save.textContent).toBe("Save");
    expect(save.disabled).toBe(true);
    fireEvent.change(within(dialog).getByTestId("chat-snippet-content"), { target: { value: "const a = 2;\n" } });
    fireEvent.change(within(dialog).getByTestId("chat-snippet-type"), { target: { value: "typescript" } });
    fireEvent.click(save);
    await waitFor(() => expect(sent).toHaveLength(1));
    const file = sent[0].get("file") as File;
    expect(file.name).toBe("snippet.ts");
    expect(await file.text()).toBe("const a = 2;\n");
    await waitFor(() => expect(deleted).toEqual([expect.stringContaining(encodeURIComponent("$e8"))]));
  });

  it("puts the message's toolbar in the snippet's header, and over other messages' corner", async () => {
    setup([msg(1), fileMsg(2, "build.log", "text/plain", 5)], { $e2: "hello" });
    const snippet = await screen.findByTestId("chat-snippet");
    await waitFor(() => expect(within(snippet).getByTestId("chat-message-toolbar")).toBeTruthy());
    const toolbars = screen.getAllByTestId("chat-message-toolbar");
    expect(toolbars).toHaveLength(2);
    expect(toolbars.filter((tb) => snippet.contains(tb))).toHaveLength(1);
    expect(toolbars.find((tb) => !snippet.contains(tb))?.className).toContain("absolute");
  });

  it("opens a snippet for editing as the type it is shown as", async () => {
    const rs = "let total = items.len();\n";
    const own = { ...fileMsg(10, "count.rs", "text/plain", rs.length), own: true, redactable: true, sender: "@me:chat.example.com" };
    setup([own], { $e10: rs });
    const snippet = await screen.findByTestId("chat-snippet");
    await waitFor(() => expect((within(snippet).getByTestId("chat-snippet-edit") as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(within(snippet).getByTestId("chat-snippet-edit"));
    const dialog = await screen.findByTestId("chat-snippet-dialog");
    expect((within(dialog).getByTestId("chat-snippet-type") as HTMLSelectElement).value).toBe("rust");
    expect((within(dialog).getByTestId("chat-snippet-name") as HTMLInputElement).value).toBe("count");
  });

  it("keeps an edited snippet's answer, and deletes the old one also when the room was left while sending", async () => {
    const ts = "const a = 1;\n";
    const own: ChatMessage = {
      ...fileMsg(11, "snippet.ts", "text/plain", ts.length),
      own: true,
      redactable: true,
      sender: "@me:chat.example.com",
      in_reply_to: { event_id: "$e1", sender: "@bob:chat.example.com", sender_name: "Bob", body: "message 1" },
    };
    let sendDone = () => {};
    const sending = new Promise<void>((resolve) => (sendDone = resolve));
    const { sent, deleted, unmount } = setup([msg(1), own], { $e11: ts }, sending);
    const snippet = await screen.findByTestId("chat-snippet");
    await waitFor(() => expect((within(snippet).getByTestId("chat-snippet-edit") as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(within(snippet).getByTestId("chat-snippet-edit"));
    const dialog = await screen.findByTestId("chat-snippet-dialog");
    fireEvent.change(within(dialog).getByTestId("chat-snippet-content"), { target: { value: "const a = 2;\n" } });
    fireEvent.click(within(dialog).getByTestId("chat-snippet-add"));
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(sent[0].get("reply_to")).toBe("$e1");
    // Another room opened while the new file was still uploading.
    unmount();
    sendDone();
    await waitFor(() => expect(deleted).toEqual([expect.stringContaining(encodeURIComponent("$e11"))]));
  });

  it("offers no Edit on a snippet with a caption or answers in a thread", async () => {
    const mine = (n: number, over: Partial<ChatMessage>): ChatMessage => ({
      ...fileMsg(n, "snippet.ts", "text/plain", 12),
      own: true,
      redactable: true,
      sender: "@me:chat.example.com",
      ...over,
    });
    setup([mine(12, { body: "the fix" }), mine(13, { thread_replies: 2 }), mine(14, {})], { $e12: "let a = 1;\n", $e13: "let b = 1;\n", $e14: "let c = 1;\n" });
    await waitFor(() => expect(screen.getAllByTestId("chat-snippet")).toHaveLength(3));
    const [captioned, root, plain] = screen.getAllByTestId("chat-snippet");
    await waitFor(() => expect(within(plain).getByTestId("chat-snippet-edit")).toBeTruthy());
    expect(within(captioned).queryByTestId("chat-snippet-edit")).toBeNull();
    expect(within(root).queryByTestId("chat-snippet-edit")).toBeNull();
  });

  it("adds a snippet once when Add is pressed twice while its type is guessed", async () => {
    setup([msg(1)]);
    await screen.findByText("message 1");
    fireEvent.click(screen.getByTestId("chat-add"));
    fireEvent.click(screen.getByTestId("chat-add-snippet"));
    const dialog = await screen.findByTestId("chat-snippet-dialog");
    fireEvent.change(within(dialog).getByTestId("chat-snippet-content"), { target: { value: "fn main() {\n    let x = vec![1, 2, 3];\n    println!(\"{:?}\", x);\n}\n" } });
    const add = within(dialog).getByTestId("chat-snippet-add");
    fireEvent.click(add);
    fireEvent.click(add);
    await waitFor(() => expect(screen.getByTestId("chat-staged").children).toHaveLength(1));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("chat-staged").children).toHaveLength(1);
  });

  it("colours the preview's lines, and the rest after Show all", async () => {
    const rs = Array.from({ length: 30 }, (_, i) => `fn f${i + 1}() {}`).join("\n");
    setup([fileMsg(15, "many.rs", "text/plain", rs.length)], { $e15: rs });
    const snippet = await screen.findByTestId("chat-snippet");
    await waitFor(() => expect(snippet.querySelectorAll(".hl-keyword")).toHaveLength(12));
    fireEvent.click(within(snippet).getByTestId("chat-snippet-more"));
    await waitFor(() => expect(snippet.querySelectorAll(".hl-keyword")).toHaveLength(30));
  });
});
