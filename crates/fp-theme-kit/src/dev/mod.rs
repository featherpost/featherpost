//! `fpost-theme dev`: a local preview of a theme folder. Every sample page of the
//! check is served at the path it stands for, with the public site's
//! headers, and the theme reloads when its files change.
//!
//! - **Sample data only.** No database and no `DATA_DIR`: the pages are
//!   exactly what `check` renders, and nothing is ever written.
//! - **Reload by polling.** Before a request, when the last look is older
//!   than [`DevOptions::poll`], the folder's fingerprint (path, size and
//!   modification time of every file) is taken again; on a change the
//!   theme is checked again with [`check_path`], the same function as
//!   `fpost-theme check`. Walks and checks run in `spawn_blocking`.
//! - **Errors in the browser.** While the theme does not load, every theme
//!   page answers `500` with a kit-built page naming the file and line.
//! - **Host check.** Only `localhost`, `127.0.0.1`, `[::1]` (any port) or
//!   the bound address are answered, against DNS rebinding; any other
//!   `Host` gets `421`.
//! - **Assets from memory.** `/assets/…` is served only from the loaded
//!   theme ([`Theme::asset`]), never from the disk by path.

//!
//! The server, its shared state and the host check are in `server`; loading
//! and reloading the folder in `reload`; the theme pages, assets and frame
//! in `serve`; the kit page and its settings in `kit`; the HTML the kit
//! builds itself (error page, kit page, frame) in `pages`.

mod kit;
mod pages;
mod reload;
mod serve;
mod server;

pub use kit::Settings;
pub use pages::escape_html;
pub use server::{Banner, DevOptions, router, say};
