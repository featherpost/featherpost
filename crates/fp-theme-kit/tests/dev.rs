//! `fpost-theme dev`: the preview router, in process. Every route, the headers,
//! the kit page and its settings, the host check, reload after an edit,
//! the error page and its escaping, and that nothing is written.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use fp_theme::SiteLanguage;
use fp_theme::csp::{ASSET_CSP, PUBLIC_CSP, SANDBOX_CSP};
use fp_theme_kit::dev::{DevOptions, router};
use http_body_util::BodyExt;
use tower::ServiceExt;

const ERROR_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fp-theme/tests/fixtures/minimal")
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Every file below `dir` with its bytes, sorted.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn visit(dir: &Path, root: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, root, out);
            } else {
                let bytes = fs::read(&path).unwrap();
                out.push((path.strip_prefix(root).unwrap().to_path_buf(), bytes));
            }
        }
    }
    let mut out = Vec::new();
    visit(dir, dir, &mut out);
    out.sort();
    out
}

/// A temp copy of the minimal fixture whose `post.html` also prints the
/// post body (so the HTML post's frame shows), and its router.
struct Kit {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    app: Router,
}

fn kit() -> Kit {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("minimal");
    copy_dir(&fixture(), &dir);
    let post = dir.join("templates/post.html");
    let source = fs::read_to_string(&post).unwrap();
    fs::write(
        &post,
        source.replace(
            "<h1>{{ site.title }}</h1>",
            "<h1>{{ site.title }}</h1>\n{{ post.body_html|safe }}",
        ),
    )
    .unwrap();
    let (app, banner) = router(DevOptions {
        dir: dir.clone(),
        language: SiteLanguage::En,
        poll: Duration::ZERO,
        bound: "127.0.0.1:4000".parse::<SocketAddr>().unwrap(),
    });
    assert_eq!(
        banner.to_string(),
        "Serving minimal 1.0.0 at http://127.0.0.1:4000/"
    );
    Kit {
        _tmp: tmp,
        dir,
        app,
    }
}

struct Got {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: String,
}

impl Got {
    fn header(&self, name: header::HeaderName) -> &str {
        self.headers
            .get(&name)
            .unwrap_or_else(|| panic!("no {name} header"))
            .to_str()
            .unwrap()
    }
}

async fn get_with_host(app: &Router, uri: &str, host: &str) -> Got {
    let request = Request::builder()
        .uri(uri)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Got {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

async fn get(app: &Router, uri: &str) -> Got {
    get_with_host(app, uri, "127.0.0.1:4000").await
}

fn assert_page_headers(got: &Got) {
    assert_eq!(got.header(header::CACHE_CONTROL), "no-store");
    assert_eq!(got.header(header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    assert_eq!(
        got.header(header::REFERRER_POLICY),
        "strict-origin-when-cross-origin"
    );
}

#[tokio::test]
async fn the_home_page_is_the_theme_with_the_public_headers() {
    let kit = kit();
    let got = get(&kit.app, "/").await;
    assert_eq!(got.status, StatusCode::OK);
    assert!(
        got.body.contains("<!-- minimal:index.html -->"),
        "{}",
        got.body
    );
    assert_eq!(got.header(header::CONTENT_SECURITY_POLICY), PUBLIC_CSP);
    assert!(got.header(header::CONTENT_TYPE).starts_with("text/html"));
    assert_page_headers(&got);
}

#[tokio::test]
async fn every_route_reaches_its_sample() {
    let kit = kit();
    let routes = [
        ("/", "index.html"),
        ("/page/2", "index.html"),
        ("/page/7", "index.html"),
        ("/posts", "index.html"),
        ("/posts/kitchen-sink", "post.html"),
        ("/posts/trang-html", "post.html"),
        ("/posts/bai-viet-3", "post.html"),
        ("/posts/mot-ngay", "post.html"),
        ("/posts/anything", "post.html"),
        ("/preview/42", "post.html"),
        ("/tags", "tags.html"),
        ("/tags/ha-noi", "tag.html"),
        ("/tags/ha-noi/page/2", "tag.html"),
        ("/search?q=ha+noi", "search.html"),
        ("/search", "search.html"),
        ("/search?q=", "search.html"),
    ];
    for (uri, template) in routes {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::OK, "{uri}");
        assert!(
            got.body.contains(&format!("<!-- minimal:{template} -->")),
            "{uri}: {}",
            got.body
        );
        assert_page_headers(&got);
    }
    for uri in ["/missing", "/posts/a/b", "/tags/x/page", "/feed.xml"] {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::NOT_FOUND, "{uri}");
        assert!(got.body.contains("<!-- minimal:404.html -->"), "{uri}");
        assert_eq!(got.header(header::CONTENT_SECURITY_POLICY), PUBLIC_CSP);
        assert_page_headers(&got);
    }
}

#[tokio::test]
async fn the_kitchen_sink_and_the_html_post_are_their_own_samples() {
    let kit = kit();
    // Only the kitchen-sink sample has a table in its body; only the HTML
    // post has the frame.
    let sink = get(&kit.app, "/posts/kitchen-sink").await;
    assert!(sink.body.contains("<table"));
    assert!(!sink.body.contains("fp-html-frame"));
    let post = get(&kit.app, "/posts/mot-ngay").await;
    assert!(!post.body.contains("<table"));
    assert!(!post.body.contains("fp-html-frame"));
    assert_eq!(post.header(header::CONTENT_SECURITY_POLICY), PUBLIC_CSP);
}

#[tokio::test]
async fn the_html_post_frames_the_kit_placeholder() {
    let kit = kit();
    for uri in ["/posts/trang-html", "/posts/bai-viet-3"] {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::OK);
        let csp = got.header(header::CONTENT_SECURITY_POLICY);
        let frame = csp
            .split("; ")
            .find(|d| d.starts_with("frame-src "))
            .unwrap();
        assert!(frame.split(' ').any(|s| s == "'self'"), "{csp}");
        assert_eq!(csp, fp_theme::csp::extend_csp(PUBLIC_CSP, "'self'", None));
        assert!(
            got.body.contains("/_kit/pages/7/v2/index.html"),
            "{}",
            got.body
        );
    }
    let frame = get(&kit.app, "/_kit/pages/7/v2/index.html").await;
    assert_eq!(frame.status, StatusCode::OK);
    assert_eq!(frame.header(header::CONTENT_SECURITY_POLICY), SANDBOX_CSP);
    assert!(frame.header(header::CONTENT_TYPE).starts_with("text/html"));
}

#[tokio::test]
async fn the_about_samples_show_when_the_theme_has_the_template() {
    // The fixture has no `about.html`: the address is a missing page.
    let kit = kit();
    for uri in ["/about", "/about-html"] {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::NOT_FOUND, "{uri}");
        assert!(got.body.contains("<!-- minimal:404.html -->"), "{uri}");
    }
    fs::write(
        kit.dir.join("templates/about.html"),
        "<!-- about {{ about.button.kind }} -->{{ post.body_html|safe }}",
    )
    .unwrap();
    let text = get(&kit.app, "/about").await;
    assert_eq!(text.status, StatusCode::OK);
    assert!(text.body.contains("<!-- about pdf -->"), "{}", text.body);
    assert_eq!(text.header(header::CONTENT_SECURITY_POLICY), PUBLIC_CSP);
    let html = get(&kit.app, "/about-html").await;
    assert_eq!(html.status, StatusCode::OK);
    assert!(html.body.contains("<!-- about print -->"), "{}", html.body);
    assert!(html.body.contains("/_kit/pages/7/v2/index.html"));
    assert_eq!(
        html.header(header::CONTENT_SECURITY_POLICY),
        fp_theme::csp::extend_csp(PUBLIC_CSP, "'self'", None)
    );
}

/// The first `/assets/…` URL in `html`.
fn asset_url(html: &str) -> String {
    let start = html.find("/assets/").expect("an asset URL");
    let end = html[start..].find('"').unwrap();
    html[start..start + end].to_string()
}

#[tokio::test]
async fn assets_come_from_the_loaded_theme() {
    let kit = kit();
    let page = get(&kit.app, "/").await;
    let url = asset_url(&page.body);
    assert!(url.starts_with("/assets/minimal/"), "{url}");
    assert!(url.ends_with("/style.css"), "{url}");
    let got = get(&kit.app, &url).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.header(header::CONTENT_SECURITY_POLICY), ASSET_CSP);
    assert_eq!(got.header(header::CACHE_CONTROL), "no-cache");
    assert_eq!(got.header(header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    assert!(got.header(header::CONTENT_TYPE).starts_with("text/css"));
    assert_eq!(
        got.body,
        fs::read_to_string(kit.dir.join("assets/style.css")).unwrap()
    );

    // `/assets/minimal/<hash>/style.css`
    let segments: Vec<&str> = url.split('/').collect();
    let bad = format!("/assets/minimal/00000000/{}", segments[4..].join("/"));
    assert_ne!(bad, url);
    let longer = url.replace(segments[3], &format!("{}0", segments[3]));
    for uri in [
        bad.as_str(),
        longer.as_str(),
        "/assets/other/00000000/style.css",
        &url.replace("style.css", "../theme.toml"),
        &url.replace("style.css", "%2e%2e/theme.toml"),
        &url.replace("/assets/minimal/", "/assets/minimal/../../"),
    ] {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::NOT_FOUND, "{uri}");
        assert!(!got.body.contains("featherpost = "), "{uri}");
    }
}

#[tokio::test]
async fn the_site_logo_icon_and_cover_are_placeholders() {
    let kit = kit();
    for (uri, kind) in [
        ("/site/logo-1a2b3c4d.png", "image/png"),
        ("/site/icon-5e6f7a8b.png", "image/png"),
        ("/site/cover-9c0d1e2f.jpg", "image/jpeg"),
    ] {
        let response = kit
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::HOST, "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], kind);
        assert_eq!(
            response.headers()[header::CONTENT_SECURITY_POLICY],
            ASSET_CSP
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        if kind == "image/png" {
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{uri}");
            assert!(bytes.len() < 2048, "{uri}");
        } else {
            assert!(bytes.starts_with(b"\xff\xd8\xff"), "{uri}");
        }
    }
    for uri in [
        "/site/banner-1.png",
        "/site/cover-1.png",
        "/site/cover-.jpg",
    ] {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::NOT_FOUND, "{uri}");
    }
    let got = get(&kit.app, "/site/banner-1.png").await;
    assert_eq!(got.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_kit_page_lists_every_sample_and_the_settings() {
    let kit = kit();
    let got = get(&kit.app, "/_kit").await;
    assert_eq!(got.status, StatusCode::OK);
    for id in [
        "home",
        "page-2",
        "post",
        "post-all-blocks",
        "post-html",
        "post-preview",
        "tag",
        "tags",
        "search",
        "search-empty",
        "not-found",
    ] {
        assert!(got.body.contains(id), "{id}");
    }
    assert!(got.body.contains("href=\"/posts/kitchen-sink\""));
    assert!(got.body.contains("action=\"/_kit/set\""));
    assert!(got.body.contains("name=\"opt.flag\""));
    assert!(got.body.contains("name=\"lang\""));
    assert!(got.body.contains("name=\"branding\""));
    assert!(got.body.contains("minimal 1.0.0"));
    assert_page_headers(&got);
}

#[tokio::test]
async fn settings_change_the_pages_and_survive_a_reload() {
    let kit = kit();
    assert!(get(&kit.app, "/").await.body.contains("lang=\"en\""));

    let set = get(&kit.app, "/_kit/set?lang=vi").await;
    assert_eq!(set.status, StatusCode::SEE_OTHER);
    assert_eq!(set.header(header::LOCATION), "/_kit");
    let home = get(&kit.app, "/").await;
    assert!(home.body.contains("lang=\"vi\""), "{}", home.body);
    assert!(!home.body.contains("class=\"flag\""));

    let set = get(&kit.app, "/_kit/set?opt.flag=true").await;
    assert_eq!(set.status, StatusCode::SEE_OTHER);
    let home = get(&kit.app, "/").await;
    assert!(home.body.contains("class=\"flag\""));
    // A form that only names the language keeps the option.
    get(&kit.app, "/_kit/set?lang=vi").await;
    assert!(get(&kit.app, "/").await.body.contains("class=\"flag\""));

    // An edit reloads the theme; the settings stay.
    let index = kit.dir.join("templates/index.html");
    let source = fs::read_to_string(&index).unwrap();
    fs::write(&index, source.replace("<h1>", "<h1 id=\"edited\">")).unwrap();
    let home = get(&kit.app, "/").await;
    assert!(home.body.contains("id=\"edited\""));
    assert!(home.body.contains("lang=\"vi\""));
    assert!(home.body.contains("class=\"flag\""));

    // Branding off: no logo in the sample site. Then back on.
    assert_eq!(
        get(&kit.app, "/_kit/set?branding=off").await.status,
        StatusCode::SEE_OTHER
    );
    let kit_page = get(&kit.app, "/_kit").await;
    assert!(kit_page.body.contains("vi"));
}

/// The theme's light/dark button works as on the blog, and the kit page can
/// take the choice back.
#[tokio::test]
async fn the_light_dark_button_changes_the_pages() {
    let kit = kit();
    let index = kit.dir.join("templates/index.html");
    let source = fs::read_to_string(&index).unwrap();
    fs::write(
        &index,
        source.replace(
            "<h1>",
            "<h1 class=\"is-{{ color_scheme.current or 'unset' }}\">",
        ),
    )
    .unwrap();
    assert!(get(&kit.app, "/").await.body.contains("is-unset"));

    let request = Request::builder()
        .method("POST")
        .uri("/color-scheme")
        .header(header::HOST, "127.0.0.1:4000")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("back=%2Ftags&scheme=dark"))
        .unwrap();
    let response = kit.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/tags");
    assert!(get(&kit.app, "/").await.body.contains("is-dark"));

    get(&kit.app, "/_kit/set?scheme=auto").await;
    assert!(get(&kit.app, "/").await.body.contains("is-unset"));
}

#[tokio::test]
async fn invalid_settings_get_a_400_naming_the_field() {
    let kit = kit();
    for (uri, named) in [
        ("/_kit/set?opt.flag=maybe", "flag"),
        ("/_kit/set?opt.nope=1", "nope"),
        ("/_kit/set?lang=fr", "lang"),
        ("/_kit/set?branding=sometimes", "branding"),
        ("/_kit/set?scheme=blue", "scheme"),
    ] {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::BAD_REQUEST, "{uri}");
        assert!(got.body.contains(named), "{uri}: {}", got.body);
        assert!(got.body.contains("action=\"/_kit/set\""), "{uri}");
    }
    // Nothing was applied: a bad field refuses the whole form.
    let got = get(&kit.app, "/_kit/set?lang=vi&opt.flag=maybe").await;
    assert_eq!(got.status, StatusCode::BAD_REQUEST);
    assert!(get(&kit.app, "/").await.body.contains("lang=\"en\""));
}

#[tokio::test]
async fn a_foreign_host_is_misdirected() {
    let kit = kit();
    let got = get_with_host(&kit.app, "/", "evil.example").await;
    assert_eq!(got.status, StatusCode::MISDIRECTED_REQUEST);
    assert!(got.header(header::CONTENT_TYPE).starts_with("text/plain"));
    for host in [
        "evil.example:4000",
        "localhost.evil.example",
        "127.0.0.1.evil.example",
        "[::2]:4000",
    ] {
        let got = get_with_host(&kit.app, "/", host).await;
        assert_eq!(got.status, StatusCode::MISDIRECTED_REQUEST, "{host}");
    }
    for uri in ["/_kit", "/_kit/set?lang=vi", "/site/logo-1.png"] {
        let got = get_with_host(&kit.app, uri, "evil.example").await;
        assert_eq!(got.status, StatusCode::MISDIRECTED_REQUEST, "{uri}");
    }
    for host in [
        "localhost:4000",
        "localhost",
        "LOCALHOST:9",
        "127.0.0.1",
        "127.0.0.1:1234",
        "[::1]:4000",
        "[::1]",
    ] {
        let got = get_with_host(&kit.app, "/", host).await;
        assert_eq!(got.status, StatusCode::OK, "{host}");
    }
    // The settings were not changed by the refused request.
    assert!(get(&kit.app, "/").await.body.contains("lang=\"en\""));
}

async fn get_with_hosts(app: &Router, hosts: &[HeaderValue]) -> StatusCode {
    let mut request = Request::builder().uri("/");
    for host in hosts {
        request = request.header(header::HOST, host.clone());
    }
    let request = request.body(Body::empty()).unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn a_host_header_that_is_not_text_or_repeated_is_misdirected() {
    let kit = kit();
    let ok = HeaderValue::from_static("localhost:4000");
    assert_eq!(
        get_with_hosts(&kit.app, std::slice::from_ref(&ok)).await,
        StatusCode::OK
    );
    let binary = HeaderValue::from_bytes(b"localhost\xff").unwrap();
    assert_eq!(
        get_with_hosts(&kit.app, &[binary]).await,
        StatusCode::MISDIRECTED_REQUEST
    );
    // Even with an allowed authority in the URI, a bad header is refused.
    let request = Request::builder()
        .uri("http://localhost:4000/")
        .header(header::HOST, HeaderValue::from_bytes(b"\x80").unwrap())
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        kit.app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::MISDIRECTED_REQUEST
    );
    assert_eq!(
        get_with_hosts(&kit.app, &[ok.clone(), ok.clone()]).await,
        StatusCode::MISDIRECTED_REQUEST
    );
    assert_eq!(
        get_with_hosts(&kit.app, &[ok, HeaderValue::from_static("evil.example")]).await,
        StatusCode::MISDIRECTED_REQUEST
    );
    // No header at all: the URI's authority decides (HTTP/2).
    let request = Request::builder()
        .uri("http://localhost:4000/")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        kit.app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn the_bound_address_is_an_allowed_host() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("minimal");
    copy_dir(&fixture(), &dir);
    let (app, _) = router(DevOptions {
        dir,
        language: SiteLanguage::En,
        poll: Duration::ZERO,
        bound: "192.168.1.20:4000".parse().unwrap(),
    });
    assert_eq!(
        get_with_host(&app, "/", "192.168.1.20:4000").await.status,
        StatusCode::OK
    );
    assert_eq!(
        get_with_host(&app, "/", "192.168.1.21:4000").await.status,
        StatusCode::MISDIRECTED_REQUEST
    );
}

#[tokio::test]
async fn an_edit_reloads_and_a_broken_template_shows_the_error_page() {
    let kit = kit();
    let index = kit.dir.join("templates/index.html");
    let source = fs::read_to_string(&index).unwrap();

    fs::write(&index, source.replace("<h1>", "<h1 class=\"edited-once\">")).unwrap();
    assert!(get(&kit.app, "/").await.body.contains("edited-once"));

    let broken = source.replace("<h1>", "{% if %}<h1>");
    fs::write(&index, &broken).unwrap();
    for uri in ["/", "/posts/mot-ngay", "/tags"] {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::INTERNAL_SERVER_ERROR, "{uri}");
        assert_eq!(got.header(header::CONTENT_SECURITY_POLICY), ERROR_CSP);
        assert!(got.body.contains("http-equiv=\"refresh\""));
        assert!(got.body.contains("templates/index.html:2"), "{}", got.body);
        // The source line, escaped.
        assert!(
            got.body
                .contains("{% if %}&lt;h1&gt;{{ site.title }}&lt;/h1&gt;"),
            "{}",
            got.body
        );
        assert!(!got.body.contains("<!-- minimal:"));
    }
    // The kit page still answers, and says the theme failed.
    let kit_page = get(&kit.app, "/_kit").await;
    assert_eq!(kit_page.status, StatusCode::OK);
    assert!(kit_page.body.contains("templates/index.html:2"));

    fs::write(&index, &source).unwrap();
    let got = get(&kit.app, "/").await;
    assert_eq!(got.status, StatusCode::OK);
    assert!(got.body.contains("<!-- minimal:index.html -->"));
}

#[tokio::test]
async fn the_error_page_escapes_the_source() {
    let kit = kit();
    let index = kit.dir.join("templates/index.html");
    fs::write(
        &index,
        "{% extends \"base.html\" %}{% block content %}\n<b onclick=\"x\">{{ nope( }}</b>\n{% endblock %}\n",
    )
    .unwrap();
    let got = get(&kit.app, "/").await;
    assert_eq!(got.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        got.body.contains("&lt;b onclick=&quot;x&quot;&gt;"),
        "{}",
        got.body
    );
    assert!(!got.body.contains("<b onclick"));
}

#[tokio::test]
async fn a_symlink_is_an_error_page_not_a_crash() {
    #[cfg(unix)]
    {
        let kit = kit();
        std::os::unix::fs::symlink(
            kit.dir.join("assets/style.css"),
            kit.dir.join("assets/linked.css"),
        )
        .unwrap();
        let got = get(&kit.app, "/").await;
        assert_eq!(got.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(got.body.contains("assets/linked.css"), "{}", got.body);
        fs::remove_file(kit.dir.join("assets/linked.css")).unwrap();
        assert_eq!(get(&kit.app, "/").await.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn a_theme_that_does_not_load_names_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("broken");
    copy_dir(&fixture(), &dir);
    fs::write(dir.join("notes.md"), "stray").unwrap();
    let (app, banner) = router(DevOptions {
        dir: dir.clone(),
        language: SiteLanguage::Vi,
        poll: Duration::ZERO,
        bound: "127.0.0.1:4000".parse().unwrap(),
    });
    assert_eq!(
        banner.to_string(),
        format!("Serving {} at http://127.0.0.1:4000/", dir.display())
    );
    let got = get(&app, "/").await;
    assert_eq!(got.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(got.body.contains("notes.md"));
    fs::remove_file(dir.join("notes.md")).unwrap();
    let got = get(&app, "/").await;
    assert_eq!(got.status, StatusCode::OK);
    assert!(got.body.contains("lang=\"vi\""));
}

#[tokio::test]
async fn nothing_is_written() {
    let cwd = std::env::current_dir().unwrap();
    let had_data = cwd.join("data").exists();
    let kit = kit();
    let before = snapshot(&kit.dir);
    let page = get(&kit.app, "/").await;
    let url = asset_url(&page.body);
    for uri in [
        "/",
        "/posts/trang-html",
        "/_kit",
        "/_kit/set?lang=vi&opt.flag=true",
        "/_kit/set?opt.flag=maybe",
        "/_kit/pages/7/v2/index.html",
        "/site/logo-1a2b3c4d.png",
        url.as_str(),
        "/missing",
    ] {
        get(&kit.app, uri).await;
    }
    assert_eq!(snapshot(&kit.dir), before);
    assert_eq!(cwd.join("data").exists(), had_data);
}

#[tokio::test]
async fn the_sample_cover_is_served_and_nothing_else_under_media() {
    let kit = kit();
    for (uri, content_type, magic, max) in [
        (
            fp_theme::SAMPLE_COVER_URL,
            "image/jpeg",
            &b"\xff\xd8\xff"[..],
            20 * 1024,
        ),
        (
            fp_theme::SAMPLE_COVER_640_URL,
            "image/webp",
            &b"RIFF"[..],
            8 * 1024,
        ),
    ] {
        let response = kit
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::HOST, "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], content_type);
        assert_eq!(
            response.headers()[header::CONTENT_SECURITY_POLICY],
            ASSET_CSP
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(bytes.starts_with(magic), "{uri}");
        assert!(bytes.len() < max, "{uri}: {} bytes", bytes.len());
    }
    for uri in ["/media/fe/x.jpg", "/media/", "/media/../theme.toml"] {
        let got = get(&kit.app, uri).await;
        assert_eq!(got.status, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn the_starter_shows_the_sample_cover() {
    let (app, _) = router(DevOptions {
        dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("starter"),
        language: SiteLanguage::En,
        poll: Duration::ZERO,
        bound: "127.0.0.1:4000".parse::<SocketAddr>().unwrap(),
    });
    let post = get(&app, "/posts/mot-ngay").await;
    assert_eq!(post.status, StatusCode::OK, "{}", post.body);
    let esc = |url: &str| url.replace('/', "&#x2f;");
    assert!(
        post.body.contains(&format!(
            r#"<img class="post-cover" src="{}""#,
            esc(fp_theme::SAMPLE_COVER_URL)
        )),
        "{}",
        post.body
    );
    assert!(post.body.contains("og:image"), "{}", post.body);
    let home = get(&app, "/").await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(
        home.body.contains(&format!(
            r#"<img class="lead-cover" src="{}""#,
            esc(fp_theme::SAMPLE_COVER_URL)
        )),
        "{}",
        home.body
    );
    let page_2 = get(&app, "/page/2").await;
    assert!(
        page_2.body.contains(r#"class="entry-cover""#),
        "{}",
        page_2.body
    );
}
