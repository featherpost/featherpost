//! In-memory cache of rendered public pages.
//!
//! Public pages change only when the content changes, so their rendered
//! bodies are kept here, keyed by `"{host}:{path}"`, and the whole cache is
//! dropped after every write (admin and API writes, the scheduler). There is
//! no eviction: once the byte cap is reached new pages are simply not
//! stored until the next clear.

use std::collections::HashMap;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use bytes::Bytes;
use sha2::{Digest, Sha256};

/// Upper bound of [`PageCache::bytes`].
pub const PAGE_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Marks a page whose opening counts as a view (`web::public::views`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    /// The post shown, if the page is one post.
    pub post_id: Option<i64>,
}

/// One rendered page, ready to send.
#[derive(Debug)]
pub struct CachedPage {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Bytes,
    /// [`etag`] of `body`, kept so a hit costs no hashing.
    pub etag: String,
    /// The page's own `Content-Security-Policy` when it is not the public
    /// one (a page framing an HTML post), sent again on every hit.
    pub csp: Option<String>,
    /// Set when opening the page counts as a view.
    pub view: Option<View>,
}

/// The strong `ETag` of a response body: the first 16 hex characters of its
/// SHA-256, quoted.
pub fn etag(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

#[derive(Default)]
struct Inner {
    pages: HashMap<String, Arc<CachedPage>>,
    bytes: usize,
    /// Bumped by every clear; see [`PageCache::insert_since`].
    generation: u64,
}

/// Rendered public pages, shared by all requests.
pub struct PageCache {
    max_bytes: usize,
    inner: RwLock<Inner>,
}

/// What one entry counts against the cap.
fn cost(key: &str, page: &CachedPage) -> usize {
    key.len() + page.body.len() + page.etag.len() + page.csp.as_ref().map_or(0, String::len)
}

impl PageCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            inner: RwLock::new(Inner::default()),
        }
    }

    pub fn get(&self, key: &str) -> Option<Arc<CachedPage>> {
        self.read().pages.get(key).cloned()
    }

    /// Store `page` under `key`, replacing an older entry. Does nothing when
    /// the cache would grow past its cap.
    pub fn insert(&self, key: String, page: CachedPage) {
        let mut inner = self.write();
        let generation = inner.generation;
        Self::insert_locked(&mut inner, self.max_bytes, generation, key, page);
    }

    /// Like [`insert`](Self::insert), but only if the cache was not cleared
    /// since [`generation`](Self::generation) returned `generation`: a page
    /// rendered before a write must not outlive that write's clear.
    pub fn insert_since(&self, generation: u64, key: String, page: CachedPage) {
        let mut inner = self.write();
        Self::insert_locked(&mut inner, self.max_bytes, generation, key, page);
    }

    fn insert_locked(
        inner: &mut Inner,
        max_bytes: usize,
        generation: u64,
        key: String,
        page: CachedPage,
    ) {
        if inner.generation != generation {
            return;
        }
        let added = cost(&key, &page);
        let replaced = inner.pages.get(&key).map_or(0, |old| cost(&key, old));
        let total = inner.bytes - replaced + added;
        if total > max_bytes {
            return;
        }
        inner.pages.insert(key, Arc::new(page));
        inner.bytes = total;
    }

    /// Drop every page.
    pub fn clear(&self) {
        let mut inner = self.write();
        inner.pages.clear();
        inner.bytes = 0;
        inner.generation += 1;
    }

    /// Bytes held (keys, bodies, ETags and policies).
    pub fn bytes(&self) -> usize {
        self.read().bytes
    }

    /// The number of clears so far; pass it to [`insert_since`](Self::insert_since).
    pub fn generation(&self) -> u64 {
        self.read().generation
    }

    // The maps hold plain data; a poisoned lock still holds a usable value.
    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(|p| p.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(|p| p.into_inner())
    }
}

impl Default for PageCache {
    fn default() -> Self {
        Self::new(PAGE_CACHE_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(body: &str) -> CachedPage {
        CachedPage {
            view: None,
            status: 200,
            content_type: "text/html; charset=utf-8",
            body: Bytes::from(body.to_string()),
            etag: etag(body.as_bytes()),
            csp: None,
        }
    }

    #[test]
    fn insert_respects_cap() {
        // "k1" + 10 bytes + an 18-byte ETag = 30 per page.
        let cache = PageCache::new(60);
        cache.insert("k1".into(), page("0123456789"));
        cache.insert("k2".into(), page("0123456789"));
        assert_eq!(cache.bytes(), 60);
        cache.insert("k3".into(), page("x"));
        assert!(cache.get("k3").is_none());
        assert_eq!(cache.bytes(), 60);
        // Replacing an entry counts it once.
        cache.insert("k1".into(), page("abcdefghij"));
        assert_eq!(cache.bytes(), 60);
        assert_eq!(&cache.get("k1").unwrap().body[..], b"abcdefghij");
        // A bigger replacement that would pass the cap keeps the old one.
        cache.insert("k1".into(), page("abcdefghijk"));
        assert_eq!(&cache.get("k1").unwrap().body[..], b"abcdefghij");
        assert_eq!(cache.bytes(), 60);
    }

    #[test]
    fn a_page_keeps_its_policy_and_it_counts() {
        let cache = PageCache::new(PAGE_CACHE_BYTES);
        let mut with = page("x");
        with.csp = Some("script-src 'none'".to_string());
        cache.insert("k".into(), with);
        assert_eq!(
            cache.get("k").unwrap().csp.as_deref(),
            Some("script-src 'none'")
        );
        assert_eq!(cache.bytes(), 1 + 1 + 18 + 17);
    }

    #[test]
    fn clear_empties() {
        let cache = PageCache::new(PAGE_CACHE_BYTES);
        cache.insert("a".into(), page("one"));
        cache.insert("b".into(), page("two"));
        assert!(cache.get("a").is_some());
        cache.clear();
        assert!(cache.get("a").is_none());
        assert!(cache.get("b").is_none());
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn insert_after_clear_is_dropped() {
        let cache = PageCache::new(PAGE_CACHE_BYTES);
        let generation = cache.generation();
        cache.clear();
        cache.insert_since(generation, "a".into(), page("stale"));
        assert!(cache.get("a").is_none());
        cache.insert_since(cache.generation(), "a".into(), page("fresh"));
        assert!(cache.get("a").is_some());
    }

    #[test]
    fn etag_is_stable() {
        // SHA-256("") = e3b0c44298fc1c14...
        assert_eq!(etag(b""), "\"e3b0c44298fc1c14\"");
        assert_eq!(etag(b"page"), etag(b"page"));
        assert_ne!(etag(b"page"), etag(b"page2"));
        assert_eq!(page("x").etag.len(), 18);
    }
}
