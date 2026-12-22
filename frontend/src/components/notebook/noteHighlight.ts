import type { Node as PMNode } from "@tiptap/pm/model";
import { Plugin, PluginKey } from "@tiptap/pm/state";
import { Decoration, DecorationSet } from "@tiptap/pm/view";
import { highlighter, highlightTokens, loadHighlighter, maybeCode, type Token } from "@/lib/syntax";

/*
 * Syntax colours in a note's code blocks: inline decorations over the code's
 * text, so what is saved (the Markdown) never changes. Only a block whose
 * language is known is coloured (```rust, ```py); plain blocks and Mermaid
 * stay as they are, with no guessing. The highlighter is loaded the first
 * time a note has such a block. A block's runs are kept by its text, so a
 * key press re-colours only the block it is in.
 */

const KEY = new PluginKey("noteHighlight");
const CACHE_MAX = 200;

function blocks(doc: PMNode, name: string): { pos: number; node: PMNode }[] {
  const out: { pos: number; node: PMNode }[] = [];
  doc.descendants((node, pos) => {
    if (node.type.name === name) {
      out.push({ pos, node });
      return false;
    }
    return true;
  });
  return out;
}

export function codeHighlightPlugin(name: string): Plugin<DecorationSet> {
  const cache = new Map<string, Token[] | null>();
  const tokensFor = (language: string, text: string): Token[] | null => {
    const hl = highlighter();
    if (!hl) return null;
    const key = `${language}\u0000${text}`;
    if (cache.has(key)) return cache.get(key) ?? null;
    const tokens = highlightTokens(hl, language, text);
    if (cache.size >= CACHE_MAX) cache.delete(cache.keys().next().value as string);
    cache.set(key, tokens);
    return tokens;
  };
  const decorate = (doc: PMNode): DecorationSet => {
    if (!highlighter()) return DecorationSet.empty;
    const decorations: Decoration[] = [];
    for (const { pos, node } of blocks(doc, name)) {
      const tokens = tokensFor(String(node.attrs.language ?? ""), node.textContent);
      if (!tokens) continue;
      let from = pos + 1;
      for (const tok of tokens) {
        const to = from + tok.text.length;
        if (tok.cls) decorations.push(Decoration.inline(from, to, { class: tok.cls }));
        from = to;
      }
    }
    return DecorationSet.create(doc, decorations);
  };
  const wantsHighlighter = (doc: PMNode) => blocks(doc, name).some(({ node }) => maybeCode(String(node.attrs.language ?? "")));

  // The decorations of the last document drawn (and whether the highlighter was there then).
  let last: { doc: PMNode; ready: boolean; set: DecorationSet } | null = null;

  return new Plugin<DecorationSet>({
    key: KEY,
    props: {
      decorations: (state) => {
        const ready = !!highlighter();
        if (last?.doc !== state.doc || last.ready !== ready) last = { doc: state.doc, ready, set: decorate(state.doc) };
        return last.set;
      },
    },
    view: (view) => {
      let gone = false;
      const ensure = () => {
        if (highlighter() || !wantsHighlighter(view.state.doc)) return;
        // Drawn again without a transaction once loaded: the note is not touched (no update, no save).
        loadHighlighter().then(
          () => {
            if (!gone) view.updateState(view.state);
          },
          () => {
            // Not loaded: the code stays plain (tried again on the next change).
          },
        );
      };
      ensure();
      return {
        update: () => ensure(),
        destroy: () => {
          gone = true;
        },
      };
    },
  });
}
