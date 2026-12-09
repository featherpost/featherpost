import { Node, mergeAttributes } from "@tiptap/core";

export const CALLOUT_KINDS = ["note", "tip", "warning"];

/**
 * The kind of a pasted or loaded `<aside class="callout callout-{kind}">`
 * (what `render::doc` writes), else its `data-kind`, else "note".
 */
export function calloutKindOf(el) {
  const classes = String(el.getAttribute("class") ?? "").split(/\s+/);
  for (const name of classes) {
    const kind = name.startsWith("callout-") ? name.slice("callout-".length) : null;
    if (kind && CALLOUT_KINDS.includes(kind)) return kind;
  }
  const kind = el.getAttribute("data-kind");
  return CALLOUT_KINDS.includes(kind) ? kind : "note";
}

export const Callout = Node.create({
  name: "callout",
  group: "block",
  content: "block+",
  defining: true,

  addAttributes() {
    return {
      kind: {
        default: "note",
        parseHTML: calloutKindOf,
        renderHTML: (attrs) => ({ "data-kind": attrs.kind }),
      },
    };
  },

  parseHTML() {
    return [{ tag: "aside.callout" }];
  },

  renderHTML({ node, HTMLAttributes }) {
    const kind = CALLOUT_KINDS.includes(node.attrs.kind) ? node.attrs.kind : "note";
    return ["aside", mergeAttributes(HTMLAttributes, { class: `callout callout-${kind}` }), 0];
  },
});
