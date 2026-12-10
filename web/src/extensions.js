import { Extension } from "@tiptap/core";
import { Plugin, PluginKey } from "@tiptap/pm/state";
import { Decoration, DecorationSet } from "@tiptap/pm/view";
import StarterKit from "@tiptap/starter-kit";
import { TextStyle, Color, FontFamily } from "@tiptap/extension-text-style";
import Highlight from "@tiptap/extension-highlight";
import TextAlign from "@tiptap/extension-text-align";
import { Table, TableRow, TableHeader, TableCell } from "@tiptap/extension-table";
import Image from "@tiptap/extension-image";
import { Placeholder } from "@tiptap/extensions";
import { Callout } from "./nodes/callout.js";
import { Embed } from "./nodes/embed.js";
import { imageFiles } from "./media_upload.js";

/** Uploads in progress: widget decorations (never document content),
 * each with the `id` of its upload, moved along with the text. A
 * transaction's meta `{add: {id, pos}}` or `{remove: id}` changes them. */
export const uploadKey = new PluginKey("imageUpload");

/** The plugin state alone; `render()` builds a placeholder's element. */
export function uploadPlugin({ render, props = {} }) {
  return new Plugin({
    key: uploadKey,
    state: {
      init: () => DecorationSet.empty,
      apply(tr, set) {
        let next = set.map(tr.mapping, tr.doc);
        const meta = tr.getMeta(uploadKey);
        if (meta?.add) {
          const { id, pos } = meta.add;
          next = next.add(tr.doc, [Decoration.widget(pos, render, { id, key: `upload-${id}` })]);
        }
        if (meta?.remove != null) next = next.remove(next.find(undefined, undefined, (spec) => spec.id === meta.remove));
        return next;
      },
    },
    props: {
      decorations: (state) => uploadKey.getState(state),
      ...props,
    },
  });
}

/** Where the placeholder of upload `id` is now, or null once it is gone. */
export function uploadPos(state, id) {
  const found = uploadKey.getState(state)?.find(undefined, undefined, (spec) => spec.id === id) ?? [];
  return found.length ? found[0].from : null;
}

/** The transaction that replaces placeholder `id` with an image, or null
 * when the placeholder is gone (its text was deleted meanwhile). */
export function finishUpload(state, id, { src, alt }) {
  const pos = uploadPos(state, id);
  if (pos == null) return null;
  const image = state.schema.nodes.image.create({ src, alt: alt ?? "" });
  return state.tr.setMeta(uploadKey, { remove: id }).replaceRangeWith(pos, pos, image);
}

let uploadSeq = 0;

/** Upload `files` one by one, a placeholder for each at `pos`. */
function startUploads(view, files, pos, options) {
  const at = pos ?? view.state.selection.from;
  for (const file of files) {
    const id = ++uploadSeq;
    view.dispatch(view.state.tr.setMeta(uploadKey, { add: { id, pos: at } }));
    options.upload(file).then(
      (item) => {
        if (view.isDestroyed) return;
        const tr = finishUpload(view.state, id, { src: item.url, alt: item.alt });
        if (tr) view.dispatch(tr);
      },
      (err) => {
        if (view.isDestroyed) return;
        view.dispatch(view.state.tr.setMeta(uploadKey, { remove: id }));
        options.failed(err);
      },
    );
  }
}

/**
 * Pasted and dropped images are uploaded and put in the text. Options:
 * `upload(file)` → Promise of a media item (null turns this off),
 * `uploading` the placeholder text, `failed(err)` says why one failed.
 * `editor.commands.uploadImages(files)` uploads at the caret.
 */
export const ImageUpload = Extension.create({
  name: "imageUpload",
  addOptions: () => ({ upload: null, uploading: "", failed: () => {} }),
  addCommands() {
    return {
      uploadImages: (files) => () => {
        if (!this.options.upload || !files.length) return false;
        startUploads(this.editor.view, files, null, this.options);
        return true;
      },
    };
  },
  addProseMirrorPlugins() {
    const options = this.options;
    const render = () => {
      const node = document.createElement("span");
      node.className = "image-uploading";
      node.setAttribute("role", "status");
      node.contentEditable = "false";
      node.textContent = options.uploading;
      return node;
    };
    const take = (view, event, transfer, pos) => {
      if (!options.upload || !view.editable) return false;
      const files = imageFiles(transfer);
      if (!files.length) return false;
      event.preventDefault();
      startUploads(view, files, pos, options);
      return true;
    };
    return [
      uploadPlugin({
        render,
        props: {
          handlePaste: (view, event) => take(view, event, event.clipboardData, null),
          handleDrop: (view, event, _slice, moved) => {
            if (moved) return false;
            const at = view.posAtCoords({ left: event.clientX, top: event.clientY });
            return take(view, event, event.dataTransfer, at ? at.pos : null);
          },
        },
      }),
    ];
  },
});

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
    ImageUpload.configure(options.upload ?? {}),
  ];
}
