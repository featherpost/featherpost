//! Blog › Theme › Store against a local server that stands in for GitHub
//! Pages: signature, hashes, sizes, order, install, and no request when the
//! store is off.

mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use common::*;
use featherpost::app;
use featherpost::services::theme_store::ThemeStore;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const HOST: &str = "localhost";
const STORE: &str = "/admin/themes/store";
const INDEX: &str = "index.signed";

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Files by name, each with its status line.
type Files = HashMap<String, (String, Vec<u8>)>;

/// The files served and the requests made.
#[derive(Clone, Default)]
struct Site {
    files: Arc<Mutex<Files>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Site {
    fn put(&self, name: &str, bytes: &[u8]) {
        self.answer(name, "200 OK", bytes);
    }

    fn answer(&self, name: &str, status: &str, bytes: &[u8]) {
        self.files
            .lock()
            .unwrap()
            .insert(name.into(), (status.into(), bytes.to_vec()));
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }

    /// Publish `index`, signed with the key of `seed`.
    fn publish(&self, index: &Value, seed: u8) {
        let bytes = serde_json::to_vec(index).unwrap();
        self.put(INDEX, &[key(seed).sign(&bytes).as_ref(), &bytes].concat());
    }

    /// Serve on a free port; returns the store's address.
    fn serve(&self) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/", listener.local_addr().unwrap());
        let site = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut head = String::new();
                while reader.read_line(&mut head).unwrap_or(0) > 2 {}
                let path = head.split(' ').nth(1).unwrap_or("/")[1..].to_string();
                site.asked.lock().unwrap().push(path.clone());
                let (status, body) = site
                    .files
                    .lock()
                    .unwrap()
                    .get(&path)
                    .cloned()
                    .unwrap_or(("404 Not Found".into(), Vec::new()));
                let mut out = reader.into_inner();
                let _ = write!(
                    out,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = out.write_all(&body);
            }
        });
        address
    }
}

fn key(seed: u8) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
}

/// The index entry of `zip`, whose picture is [`png`]`(8, 5)`.
fn version(version: &str, zip: &[u8]) -> Value {
    let picture = png(8, 5);
    json!({
        "version": version, "contract": "1", "license": "AGPL-3.0-only",
        "size": zip.len(), "sha256": sha(zip),
        "screenshot_size": picture.len(), "screenshot_sha256": sha(&picture),
    })
}

fn index(sequence: u64, versions: Vec<Value>, yanked: &[&str]) -> Value {
    json!({
        "format": 1, "sequence": sequence,
        "themes": [{
            "name": "paper",
            "title": { "en": "Paper <b>", "vi": "Giấy" },
            "description": { "en": "A plain theme", "vi": "Theme giản dị" },
            "versions": versions, "yanked": yanked,
        }],
    })
}

/// An app whose store is `site`, trusting the key of seed 1, and the cookie
/// of its administrator.
async fn app_of(site: &Site) -> (TestApp, String) {
    let mut app = app_with(&[]).await;
    let public: [u8; 32] = key(1).public_key().as_ref().try_into().unwrap();
    app.state.theme_store = Arc::new(ThemeStore::at(&site.serve(), vec![public]));
    app.router = app::router(app.state.clone());
    let cookie = signed_in(&app).await;
    (app, cookie)
}

/// A site offering paper 1.0.0.
fn site_with_paper() -> (Site, Vec<u8>) {
    let site = Site::default();
    let zip = theme_zip("paper", "1.0.0");
    site.put("paper-1.0.0.zip", &zip);
    site.put("paper-1.0.0.png", &png(8, 5));
    site.publish(&index(5, vec![version("1.0.0", &zip)], &[]), 1);
    (site, zip)
}

async fn page(app: &TestApp, cookie: &str) -> (u16, String) {
    let (status, _, body) = get_with(app, HOST, STORE, &[("cookie", cookie.as_bytes())]).await;
    (status.as_u16(), body)
}

async fn post(app: &TestApp, cookie: &str, path: &str) -> Reply {
    let path = format!("{STORE}/{path}");
    post_form_from(
        app,
        HOST,
        &path,
        cookie,
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await
}

async fn installed(app: &TestApp) -> Vec<String> {
    let list = featherpost::services::themes::list(&app.state.theme_parts())
        .await
        .unwrap();
    list.into_iter().map(|t| t.key).collect()
}

const UNREACHABLE: &str = "The theme store cannot be reached.";
const UNTRUSTED: &str = "did not pass the security check";

#[tokio::test]
async fn a_theme_is_listed_installed_and_left_inactive() {
    let (site, _) = site_with_paper();
    let (app, cookie) = app_of(&site).await;
    // Nothing is asked before the store is opened, the Theme section included.
    let theme_section = [("cookie", cookie.as_bytes())];
    let (_, _, body) = get_with(&app, HOST, "/admin/blog/theme", &theme_section).await;
    assert!(body.contains("href=\"/admin/themes/store\""));
    assert!(site.asked().is_empty());

    let (status, body) = page(&app, &cookie).await;
    assert_eq!(status, 200);
    assert!(body.contains("Paper &lt;b&gt;") && !body.contains("Paper <b>"));
    assert!(body.contains("action=\"/admin/themes/store/paper/install\""));
    assert_eq!(site.asked(), [INDEX]);

    // The picture passes through the blog, checked.
    let path = format!("{STORE}/paper/screenshot.png?v={}", &sha(&png(8, 5))[..16]);
    let (status, headers, bytes) =
        get_raw_with(&app, HOST, &path, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, 200);
    assert_eq!(bytes, png(8, 5));
    assert!(headers["cache-control"].contains("immutable"));

    let (status, headers, _) = post(&app, &cookie, "paper/install").await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        "/admin/blog/theme?saved=installed&theme=paper@1.0.0"
    );
    // The index was read once: it is kept for an hour.
    assert_eq!(site.asked(), ["paper-1.0.0.png", "paper-1.0.0.zip"]);
    assert_eq!(installed(&app).await, ["default", "paper@1.0.0"]);
    assert_eq!(app.state.theme().key(), "default");
    let details: String =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'theme.install'")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert!(details.contains("\"source\":\"store\""), "{details}");

    let (_, body) = page(&app, &cookie).await;
    assert!(body.contains("Preview or activate") && !body.contains("/paper/install"));
    // A second press downloads nothing.
    let (status, _, body) = post(&app, &cookie, "paper/install").await;
    assert_eq!(status, 422);
    assert!(body.contains("paper 1.0.0 is already installed."));
    assert!(site.asked().is_empty());
}

#[tokio::test]
async fn an_unsigned_or_foreign_index_shows_no_theme() {
    let (site, zip) = site_with_paper();
    let (app, cookie) = app_of(&site).await;
    let good = index(5, vec![version("1.0.0", &zip)], &[]);

    site.publish(&good, 2); // a stranger's key
    let (status, body) = page(&app, &cookie).await;
    assert_eq!(status, 200);
    assert!(body.contains(UNTRUSTED) && !body.contains("data-store-theme"));
    let (status, _, _) = post(&app, &cookie, "paper/install").await;
    assert_eq!(status, 422);

    site.put(INDEX, &serde_json::to_vec(&good).unwrap()); // no signature
    assert!(page(&app, &cookie).await.1.contains(UNTRUSTED));
    assert_eq!(installed(&app).await, ["default"]);
}

#[tokio::test]
async fn a_replaced_file_is_not_installed() {
    let (site, zip) = site_with_paper();
    let (app, cookie) = app_of(&site).await;
    let mut same_size = zip.clone();
    *same_size.last_mut().unwrap() ^= 1;
    let mut longer = zip.clone();
    longer.push(0);
    for bytes in [same_size, longer, zip[..zip.len() - 1].to_vec()] {
        site.put("paper-1.0.0.zip", &bytes);
        let (status, _, body) = post(&app, &cookie, "paper/install").await;
        assert_eq!(status, 422);
        assert!(body.contains(UNTRUSTED));
    }
    site.put("paper-1.0.0.png", &png(5, 8));
    let path = format!("{STORE}/paper/screenshot.png");
    let (status, _, _) = get_with(&app, HOST, &path, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, 404);

    // A signed index that names another theme's zip.
    let other = theme_zip("other", "1.0.0");
    site.put("paper-1.0.0.zip", &other);
    site.publish(&index(6, vec![version("1.0.0", &other)], &[]), 1);
    assert_eq!(post(&app, &cookie, "refresh").await.0, 303);
    let (status, _, body) = post(&app, &cookie, "paper/install").await;
    assert_eq!(status, 422);
    assert!(body.contains("another theme than the one chosen"));
    assert_eq!(installed(&app).await, ["default"]);
}

#[tokio::test]
async fn an_older_index_is_refused_even_after_a_restart() {
    let (site, zip) = site_with_paper();
    let (app, cookie) = app_of(&site).await;
    assert_eq!(page(&app, &cookie).await.0, 200);
    site.publish(&index(4, vec![version("1.0.0", &zip)], &[]), 1);
    let (status, _, body) = post(&app, &cookie, "refresh").await;
    assert_eq!(status, 200);
    // The list read before stays, with the reason.
    assert!(body.contains(UNTRUSTED) && body.contains("the list read earlier"));
    assert!(body.contains("data-store-theme=\"paper\""));

    let mut app = restart(app).await;
    let public: [u8; 32] = key(1).public_key().as_ref().try_into().unwrap();
    app.state.theme_store = Arc::new(ThemeStore::at(&site.serve(), vec![public]));
    app.router = app::router(app.state.clone());
    let (_, body) = page(&app, &cookie).await;
    assert!(body.contains(UNTRUSTED) && !body.contains("data-store-theme"));
}

#[tokio::test]
async fn errors_and_redirects_are_no_answer() {
    let (site, _) = site_with_paper();
    let (app, cookie) = app_of(&site).await;
    for status in [
        "404 Not Found",
        "500 Oops",
        "302 Found\r\nLocation: /elsewhere",
    ] {
        site.answer(INDEX, status, b"");
        let (code, body) = page(&app, &cookie).await;
        assert_eq!(code, 200);
        assert!(body.contains(UNREACHABLE), "{status}");
    }
    assert!(!site.asked().contains(&"elsewhere".to_string()));
    // Larger than an index may be.
    site.put(INDEX, &vec![b' '; 1024 * 1024 + 1]);
    assert!(page(&app, &cookie).await.1.contains(UNTRUSTED));
    // The public blog does not notice.
    assert_eq!(get(&app, HOST, "/").await.0, 200);
}

#[tokio::test]
async fn updates_withdrawn_versions_and_newer_contracts() {
    let (site, old) = site_with_paper();
    let (app, cookie) = app_of(&site).await;
    assert_eq!(post(&app, &cookie, "paper/install").await.0, 303);

    // 1.0.0 is withdrawn, 1.1.0 replaces it, 2.0.0 needs a newer server.
    let new = theme_zip("paper", "1.1.0");
    site.put("paper-1.1.0.zip", &new);
    let mut future = version("2.0.0", &old);
    future["contract"] = json!("2");
    site.publish(
        &index(6, vec![future.clone(), version("1.1.0", &new)], &["1.0.0"]),
        1,
    );
    assert_eq!(post(&app, &cookie, "refresh").await.0, 303);
    let (_, body) = page(&app, &cookie).await;
    assert!(body.contains("Update to 1.1.0") && body.contains("was withdrawn from the store"));
    assert_eq!(post(&app, &cookie, "paper/install").await.0, 303);
    assert_eq!(
        installed(&app).await,
        ["default", "paper@1.1.0", "paper@1.0.0"]
    );

    site.publish(&index(7, vec![future], &[]), 1);
    assert_eq!(post(&app, &cookie, "refresh").await.0, 303);
    let (_, body) = page(&app, &cookie).await;
    assert!(body.contains("Needs a newer Featherpost") && !body.contains("/paper/install"));
    assert_eq!(post(&app, &cookie, "paper/install").await.0, 404);
}

#[tokio::test]
async fn the_forms_need_the_csrf_token() {
    let (site, _) = site_with_paper();
    let (app, cookie) = app_of(&site).await;
    for path in ["refresh", "paper/install"] {
        let path = format!("{STORE}/{path}");
        let (status, _, _) =
            post_form_from(&app, HOST, &path, &cookie, "_csrf=wrong", &[], None).await;
        assert_eq!(status, 403, "{path}");
    }
    assert!(site.asked().is_empty());
}

#[tokio::test]
async fn the_store_can_be_switched_off() {
    let app = app_with(&[("THEME_STORE", "off")]).await;
    let cookie = signed_in(&app).await;
    assert_eq!(page(&app, &cookie).await.0, 404);
    assert_eq!(post(&app, &cookie, "paper/install").await.0, 404);
    let headers = [("cookie", cookie.as_bytes())];
    let (status, _, body) = get_with(&app, HOST, "/admin/blog/theme", &headers).await;
    assert_eq!(status, 200);
    assert!(!body.contains(STORE));
}
