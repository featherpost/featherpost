import StarterKit from "@tiptap/starter-kit";
import { TextStyle, Color, FontFamily } from "@tiptap/extension-text-style";
import Highlight from "@tiptap/extension-highlight";
import TextAlign from "@tiptap/extension-text-align";
import { Table, TableRow, TableHeader, TableCell } from "@tiptap/extension-table";
import Image from "@tiptap/extension-image";
import { Placeholder } from "@tiptap/extensions";
import { Callout } from "./nodes/callout.js";
import { Embed } from "./nodes/embed.js";

/** The editor's extensions. Node and mark names must match web/schema.json. */
export function extensions(options = {}) {
  return [
    StarterKit.configure({
      heading: { levels: [2, 3, 4] },
      link: { openOnClick: false, autolink: true, protocols: ["http", "https", "mailto"] },
    }),
    TextStyle,
    Color,
    FontFamily,
    Highlight.configure({ multicolor: true }),
    TextAlign.configure({ types: ["heading", "paragraph"] }),
    Table,
    TableRow,
    TableHeader,
    TableCell,
    Image.configure({ inline: false }),
    Placeholder.configure({ placeholder: options.placeholder ?? "" }),
    Callout,
    Embed,
  ];
}
