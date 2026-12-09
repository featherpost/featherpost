import { Node, mergeAttributes } from "@tiptap/core";

export const CALLOUT_KINDS = ["note", "tip", "warning"];

export const Callout = Node.create({
  name: "callout",
  group: "block",
  content: "block+",
  defining: true,

  addAttributes() {
    return {
      kind: {
        default: "note",
        parseHTML: (el) => {
          const kind = el.getAttribute("data-kind");
          return CALLOUT_KINDS.includes(kind) ? kind : "note";
        },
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
