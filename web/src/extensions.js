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
import { imageFiles, pastedImages } from "./media_upload.js";

/** Uploads in progress: widget decorations (never document content),
 * each with the `id` of its upload, moved along with the text. A
 * transaction's meta `{remove, add}` changes them: `remove` an id or ids,
 * then `add` one `{id, pos}` or several. */
export const uploadKey = new PluginKey("imageUpload");

const list = (x) => (x == null ? [] : Array.isArray(x) ? x : [x]);

/** The plugin state alone; `render()` builds a placeholder's element. */
export function uploadPlugin({ render, props = {} }) {
  return new Plugin({
    key: uploadKey,
    state: {
      init: () => DecorationSet.empty,
      apply(tr, set) {
        let next = set.map(tr.mapping, tr.doc);
        const meta = tr.getMeta(uploadKey);
        if (!meta) return next;
        const gone = new Set(list(meta.remove));
        if (gone.size) next = next.remove(next.find(undefined, undefined, (spec) => gone.has(spec.id)));
        const added = list(meta.add).map(({ id, pos }) => Decoration.widget(pos, render, { id, key: `upload-${id}` }));
        if (added.length) next = next.add(tr.doc, added);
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

/** How many uploads are showing a placeholder. */
export function uploadCount(state) {
  return uploadKey.getState(state)?.find().length ?? 0;
}

/**
 * The transaction that puts the image of upload `id` where its placeholder
 * is (at the caret when the placeholder was deleted meanwhile) and moves
 * the placeholders of the `later` uploads of the same batch right after
 * it, so a batch comes out in order and none is lost with the paragraph
 * an image replaces.
 */
export function finishUpload(state, id, { src, alt }, later = []) {
  const pos = uploadPos(state, id) ?? state.selection.from;
  const image = state.schema.nodes.image.create({ src, alt: alt ?? "" });
  const tr = state.tr.replaceRangeWith(pos, pos, image);
  let end = tr.mapping.map(pos, 1);
  tr.mapping.maps.at(-1)?.forEach((_from, _to, _newFrom, newTo) => {
    end = newTo;
  });
  return tr.setMeta(uploadKey, { remove: [id, ...later], add: later.map((l) => ({ id: l, pos: end })) });
}

/** The transaction that removes the placeholder of failed upload `id`. */
export function failUpload(state, id) {
  return state.tr.setMeta(uploadKey, { remove: id });
}

/**
 * The uploads of one paste, drop or choice, `ids` in the order they
 * started. `settle(id, outcome)` returns the results that can be shown
 * now, in that order: `{id, outcome, later}`, `later` the ids after it
 * still waiting. A result waits for the ones before it.
 */
export function uploadBatch(ids) {
  const waiting = [...ids];
  const results = new Map();
  return {
    settle(id, outcome) {
      results.set(id, outcome);
      const ready = [];
      while (waiting.length && results.has(waiting[0])) {
        const first = waiting.shift();
        ready.push({ id: first, outcome: results.get(first), later: [...waiting] });
      }
      return ready;
    },
  };
}

let uploadSeq = 0;

/** Upload `files` one by one, a placeholder for each at `pos`. */
function startUploads(view, files, pos, options) {
  const at = pos ?? view.state.selection.from;
  const ids = files.map(() => ++uploadSeq);
  view.dispatch(view.state.tr.setMeta(uploadKey, { add: ids.map((id) => ({ id, pos: at })) }));
  const batch = uploadBatch(ids);
  const settle = (id, outcome) => {
    if (view.isDestroyed) return;
    for (const ready of batch.settle(id, outcome)) {
      if (ready.outcome.item) {
        const { url, alt } = ready.outcome.item;
        view.dispatch(finishUpload(view.state, ready.id, { src: url, alt }, ready.later));
      } else {
        view.dispatch(failUpload(view.state, ready.id));
        options.failed(ready.outcome.error);
      }
    }
  };
  files.forEach((file, i) => {
    options.upload(file).then(
      (item) => settle(ids[i], { item }),
      (error) => settle(ids[i], { error }),
    );
  });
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
    const take = (view, event, files, pos) => {
      if (!options.upload || !view.editable) return false;
      if (!files.length) return false;
      event.preventDefault();
      startUploads(view, files, pos, options);
      return true;
    };
    return [
      uploadPlugin({
        render,
        props: {
          handlePaste: (view, event) => take(view, event, pastedImages(event.clipboardData), null),
          handleDrop: (view, event, _slice, moved) => {
            if (moved) return false;
            const at = view.posAtCoords({ left: event.clientX, top: event.clientY });
            return take(view, event, imageFiles(event.dataTransfer), at ? at.pos : null);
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
