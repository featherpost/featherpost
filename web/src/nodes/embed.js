import { Node } from "@tiptap/core";

const YOUTUBE_ID = /^[A-Za-z0-9_-]{11}$/;
const VIMEO_ID = /^[0-9]{1,12}$/;

/** Same rules as `render::doc`: returns {provider, id} or null. */
export function parseVideoUrl(input) {
  let url;
  try {
    url = new URL(String(input).trim());
  } catch {
    return null;
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") return null;
  const host = url.hostname.replace(/^www\./, "").replace(/^m\./, "");
  const parts = url.pathname.split("/").filter(Boolean);
  let provider = null;
  let id = null;
  if (host === "youtube.com") {
    provider = "youtube";
    if (parts[0] === "watch") id = url.searchParams.get("v");
    else if (parts[0] === "shorts") id = parts[1];
  } else if (host === "youtu.be") {
    provider = "youtube";
    id = parts[0];
  } else if (host === "vimeo.com") {
    provider = "vimeo";
    id = parts[0];
  }
  if (provider === "youtube" && id && YOUTUBE_ID.test(id)) return { provider, id };
  if (provider === "vimeo" && id && VIMEO_ID.test(id)) return { provider, id };
  return null;
}

export function embedSrc({ provider, id }) {
  if (provider === "youtube" && YOUTUBE_ID.test(id ?? "")) {
    return `https://www.youtube-nocookie.com/embed/${id}`;
  }
  if (provider === "vimeo" && VIMEO_ID.test(id ?? "")) {
    return `https://player.vimeo.com/video/${id}`;
  }
  return null;
}

export const Embed = Node.create({
  name: "embed",
  group: "block",
  atom: true,
  selectable: true,
  draggable: true,

  addAttributes() {
    return {
      provider: { default: null },
      id: { default: null },
    };
  },

  parseHTML() {
    return [
      {
        tag: "div.embed",
        getAttrs: (el) => {
          const src = el.querySelector("iframe")?.getAttribute("src");
          return src ? parseEmbedSrc(src) : false;
        },
      },
    ];
  },

  renderHTML({ node }) {
    const src = embedSrc(node.attrs);
    if (!src) return ["div", { class: "embed" }];
    return [
      "div",
      { class: "embed" },
      ["iframe", { src, title: "Video", allowfullscreen: "", loading: "lazy", referrerpolicy: "strict-origin-when-cross-origin" }],
    ];
  },
});

function parseEmbedSrc(src) {
  const yt = /^https:\/\/www\.youtube-nocookie\.com\/embed\/([A-Za-z0-9_-]{11})$/.exec(src);
  if (yt) return { provider: "youtube", id: yt[1] };
  const vm = /^https:\/\/player\.vimeo\.com\/video\/([0-9]{1,12})$/.exec(src);
  if (vm) return { provider: "vimeo", id: vm[1] };
  return false;
}
