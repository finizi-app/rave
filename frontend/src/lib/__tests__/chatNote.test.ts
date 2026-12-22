import { describe, expect, it } from "vitest";
import { chatHtmlToMd, chatNoteHeader, chatNoteTitle, escapeMd, fence, messageMd, plainToMd } from "../chatNote";

describe("chat messages as Notes Markdown", () => {
  it("escapes Markdown's marks in text", () => {
    expect(escapeMd("a *b* _c_ [d] `e`")).toBe("a \\*b\\* \\_c\\_ \\[d\\] \\`e\\`");
    expect(escapeMd("# not a heading\n- not a list\n1. nor this\n> nor a quote")).toBe(
      "\\# not a heading\n\\- not a list\n1\\. nor this\n\\> nor a quote",
    );
  });

  it("escapes lists, setext underlines, entities and indented code", () => {
    expect(escapeMd("2) second\n10. tenth")).toBe("2\\) second\n10\\. tenth");
    expect(escapeMd("Title\n---\nOther\n===")).toBe("Title\n\\---\nOther\n\\===");
    expect(escapeMd("a &amp; b &#42;")).toBe("a \\&amp; b \\&#42;");
    expect(escapeMd("    not code\n\tnor this\n  kept")).toBe("\u00a0\u00a0\u00a0\u00a0not code\n\u00a0\u00a0\u00a0\u00a0nor this\n  kept");
    // Text that only looks like a mark stays as it is.
    expect(escapeMd("1.5 litres\n-5 degrees")).toBe("1.5 litres\n-5 degrees");
  });

  it("keeps a plain message's lines and paragraphs", () => {
    expect(plainToMd("one\ntwo\n\nthree")).toBe("one\\\ntwo\n\nthree");
  });

  it("fences code with more backticks than it holds", () => {
    expect(fence("let a = 1;\n", "rust")).toBe("```rust\nlet a = 1;\n```");
    expect(fence("a ``` b", null)).toBe("````\na ``` b\n````");
  });

  it("turns a message's HTML into Markdown", () => {
    expect(chatHtmlToMd("<b>Bold</b> and <em>it</em>, <del>no</del> <code>x()</code>")).toBe("**Bold** and *it*, ~~no~~ `x()`");
    expect(chatHtmlToMd('see <a href="https://example.com/a">the page</a>')).toBe("see [the page](https://example.com/a)");
    expect(chatHtmlToMd('<pre><code class="language-rust">fn main() {}\n</code></pre>')).toBe("```rust\nfn main() {}\n```");
    expect(chatHtmlToMd("<ul><li>one</li><li>two</li></ul>")).toBe("- one\n- two");
    expect(chatHtmlToMd("<ol><li>a</li><li>b</li></ol>")).toBe("1. a\n2. b");
    expect(chatHtmlToMd("<blockquote>quoted</blockquote>after")).toBe("> quoted\n\nafter");
    expect(chatHtmlToMd("line one<br>line two")).toBe("line one\\\nline two");
    expect(chatHtmlToMd("<mx-reply><blockquote>old</blockquote></mx-reply>new")).toBe("new");
    expect(chatHtmlToMd('<a href="javascript:alert(1)">x</a>')).toBe("x");
  });

  it("uses the HTML when there is some, else the plain body", () => {
    expect(messageMd("*plain*", null)).toBe("\\*plain\\*");
    expect(messageMd("plain", "<b>rich</b>")).toBe("**rich**");
  });

  it("heads a message with who, where, when and a link back", () => {
    const h = chatNoteHeader("Alex", "#general", "10:42", "https://rave.example.com/mail#/chat/r/e", { from: "From", date: "Date", open: "Open in chat" });
    expect(h).toBe("**From:** Alex · #general\\\n**Date:** 10:42\\\n[Open in chat](https://rave.example.com/mail#/chat/r/e)");
    // A direct chat is named after the person: no repeat.
    expect(chatNoteHeader("Alex", "Alex", "10:42", "l", { from: "From", date: "Date", open: "Open" })).toContain("**From:** Alex\\\n");
  });

  it("titles a note by the message's first line", () => {
    expect(chatNoteTitle("\n  Lunch   at noon\nmore", "Chat message")).toBe("Lunch at noon");
    expect(chatNoteTitle("", "Chat message")).toBe("Chat message");
  });
});
