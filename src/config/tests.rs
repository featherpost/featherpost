//! Tests of the configuration, read through [`Config::from_lookup`].

use std::collections::HashMap;
use std::path::PathBuf;

use super::*;

fn cfg(vars: &[(&str, &str)]) -> anyhow::Result<Config> {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Config::from_lookup(|k| map.get(k).cloned())
}

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

const SPLIT: [(&str, &str); 4] = [
    ("DEPLOY_MODE", "split"),
    ("PUBLIC_HOST", "blog.example.com"),
    ("ADMIN_HOST", "admin.example.com"),
    ("PAGES_HOST", "pages.example.com"),
];

#[test]
fn origins_follow_the_mode() {
    let hosts = [
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", "admin.example.com"),
        ("PAGES_HOST", "pages.example.com"),
        ("SESSION_SECRET", "0123456789abcdef0123456789abcdef"),
    ];
    let with = |mode: &str| {
        let mut vars = vec![("DEPLOY_MODE", mode)];
        vars.extend_from_slice(&hosts);
        if mode != "split" {
            vars.retain(|(k, _)| !matches!(*k, "ADMIN_HOST" | "PAGES_HOST"));
        }
        if mode == "local" {
            vars.retain(|(k, _)| *k == "DEPLOY_MODE");
        }
        cfg(&vars).unwrap()
    };
    let some = |s: &str| Some(s.to_string());
    let split = with("split");
    assert_eq!(split.public_origin(), some("https://blog.example.com"));
    assert_eq!(split.admin_origin(), some("https://admin.example.com"));
    assert_eq!(split.pages_origin(), some("https://pages.example.com"));
    assert_eq!(
        split.separate_public_origin(),
        some("https://blog.example.com")
    );
    let single = with("single");
    assert_eq!(single.public_origin(), some("https://blog.example.com"));
    assert_eq!(single.admin_origin(), some("https://blog.example.com"));
    assert_eq!(single.pages_origin(), None);
    assert_eq!(single.separate_public_origin(), None);
    let local = with("local");
    assert_eq!(local.public_origin(), None);
    assert_eq!(local.admin_origin(), None);
    assert_eq!(local.pages_origin(), None);
}

#[test]
fn heartbeat_is_optional_https_and_never_quoted() {
    assert!(cfg(&[]).unwrap().heartbeat.is_none());
    let heartbeat = cfg(&[("HEARTBEAT_URL", "https://hc-ping.com/5f2c")])
        .unwrap()
        .heartbeat
        .unwrap();
    assert_eq!(heartbeat.url.expose(), b"https://hc-ping.com/5f2c");
    assert_eq!(heartbeat.every, std::time::Duration::from_secs(300));
    let heartbeat = cfg(&[
        ("HEARTBEAT_URL", "http://127.0.0.1:8000/ping/x"),
        ("HEARTBEAT_INTERVAL_MINUTES", "1"),
    ])
    .unwrap()
    .heartbeat
    .unwrap();
    assert_eq!(heartbeat.every, std::time::Duration::from_secs(60));
    assert!(format!("{heartbeat:?}").contains("redacted"));
    for url in [
        "http://hc-ping.com/secret-uuid",
        "https://user:secret-uuid@hc-ping.com/x",
        "https://hc-ping.com/x?k=secret-uuid",
        "ftp://hc-ping.com/secret-uuid",
        "secret-uuid",
    ] {
        let err = cfg(&[("HEARTBEAT_URL", url)]).unwrap_err().to_string();
        assert!(err.contains("invalid HEARTBEAT_URL"), "{url}: {err}");
        assert!(!err.contains("secret-uuid"), "{err}");
    }
    for minutes in ["0", "61", "five"] {
        assert!(
            cfg(&[
                ("HEARTBEAT_URL", "https://hc-ping.com/x"),
                ("HEARTBEAT_INTERVAL_MINUTES", minutes),
            ])
            .is_err(),
            "{minutes}"
        );
    }
    let err = cfg(&[("HEARTBEAT_INTERVAL_MINUTES", "5")]).unwrap_err();
    assert!(err.to_string().contains("needs HEARTBEAT_URL"), "{err}");
}

#[test]
fn metrics_addr_is_optional_and_apart_from_bind_addr() {
    let with = |extra: &[(&str, &str)]| {
        let mut vars = vec![("BIND_ADDR", "127.0.0.1:3000")];
        vars.extend_from_slice(extra);
        cfg(&vars)
    };
    assert_eq!(with(&[]).unwrap().metrics_addr, None);
    assert_eq!(
        with(&[("METRICS_ADDR", "127.0.0.1:9100")])
            .unwrap()
            .metrics_addr,
        Some("127.0.0.1:9100".parse().unwrap())
    );
    assert!(with(&[("METRICS_ADDR", "127.0.0.1:3000")]).is_err());
    assert!(with(&[("METRICS_ADDR", "nope")]).is_err());
}

#[test]
fn local_mode_on_every_address_is_warned() {
    let warned = |vars: &[(&str, &str)]| cfg(vars).unwrap().exposure_warning().is_some();
    assert!(warned(&[("BIND_ADDR", "0.0.0.0:3000")]));
    assert!(!warned(&[("BIND_ADDR", "127.0.0.1:3000")]));
    let mut split = SPLIT.to_vec();
    split.push(("SESSION_SECRET", SECRET));
    split.push(("BIND_ADDR", "0.0.0.0:3000"));
    assert!(!warned(&split));
}

fn split() -> Config {
    let mut vars = SPLIT.to_vec();
    vars.push(("SESSION_SECRET", SECRET));
    cfg(&vars).unwrap()
}

#[test]
fn defaults_to_local_mode() {
    let c = cfg(&[]).unwrap();
    assert_eq!(c.mode, DeployMode::Local);
    assert_eq!(c.classify(Some("192.168.1.10:3000")), Site::Combined);
    assert_eq!(c.database_path, PathBuf::from("./data/featherpost.db"));
    assert_eq!(c.worker_threads, 2);
    assert_eq!(c.media_decode_budget_mib, 180);
}

#[test]
fn media_decode_budget_is_read_in_range() {
    let budget = |v: &str| cfg(&[("MEDIA_DECODE_BUDGET_MIB", v)]);
    assert_eq!(budget("300").unwrap().media_decode_budget_mib, 300);
    assert_eq!(budget(" 64 ").unwrap().media_decode_budget_mib, 64);
    assert_eq!(budget("4096").unwrap().media_decode_budget_mib, 4096);
    assert_eq!(budget("").unwrap().media_decode_budget_mib, 180);
    for bad in ["63", "4097", "0", "-1", "180MiB", "1.5", "lots"] {
        let err = budget(bad).unwrap_err().to_string();
        assert!(
            err.contains("invalid MEDIA_DECODE_BUDGET_MIB"),
            "{bad}: {err}"
        );
        assert!(err.contains("from 64 to 4096"), "{bad}: {err}");
    }
}

#[test]
fn split_routes_by_host() {
    let c = split();
    assert_eq!(c.classify(Some("blog.example.com")), Site::Public);
    assert_eq!(c.classify(Some("BLOG.example.com:443")), Site::Public);
    assert_eq!(c.classify(Some("admin.example.com")), Site::Admin);
    assert_eq!(c.classify(Some("pages.example.com")), Site::Pages);
    assert_eq!(c.classify(Some("Pages.Example.com:443")), Site::Pages);
    assert_eq!(c.classify(Some("evil.test")), Site::Unknown);
    assert_eq!(c.classify(None), Site::Unknown);
}

#[test]
fn split_requires_three_distinct_hosts() {
    assert!(cfg(&[("DEPLOY_MODE", "split"), ("PUBLIC_HOST", "a.test")]).is_err());
    assert!(
        cfg(&[
            ("DEPLOY_MODE", "split"),
            ("PUBLIC_HOST", "a.test"),
            ("ADMIN_HOST", "a.test"),
            ("PAGES_HOST", "p.test"),
        ])
        .is_err()
    );
}

#[test]
fn single_mode_serves_one_host() {
    let c = cfg(&[
        ("DEPLOY_MODE", "single"),
        ("PUBLIC_HOST", "Example.com"),
        ("SESSION_SECRET", SECRET),
    ])
    .unwrap();
    assert_eq!(c.classify(Some("example.com")), Site::Combined);
    assert_eq!(c.classify(Some("other.com")), Site::Unknown);
    assert!(cfg(&[("DEPLOY_MODE", "single")]).is_err());
}

#[test]
fn split_requires_session_secret() {
    let err = cfg(&SPLIT).unwrap_err().to_string();
    assert!(
        err.contains("SESSION_SECRET must be at least 32 bytes"),
        "{err}"
    );
    assert!(cfg(&[]).unwrap().session_secret.is_none());
}

#[test]
fn short_secret_rejected() {
    let mut vars = SPLIT.to_vec();
    vars.push(("SESSION_SECRET", "too-short"));
    assert!(cfg(&vars).is_err());
}

#[test]
fn secret_file_read() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut file, format!("{SECRET}\n").as_bytes()).unwrap();
    let path = file.path().to_string_lossy().into_owned();
    let mut vars = SPLIT.to_vec();
    vars.push(("SESSION_SECRET_FILE", &path));
    let c = cfg(&vars).unwrap();
    assert_eq!(c.session_secret.unwrap().expose(), SECRET.as_bytes());
    let mut vars = SPLIT.to_vec();
    vars.push(("SESSION_SECRET_FILE", "/nonexistent/secret"));
    assert!(cfg(&vars).is_err());
}

#[test]
fn every_secret_reads_from_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    };
    // Spaces are kept (a passphrase is used exactly), the newline goes.
    let pp = write("pp", " twelve chars or more \n");
    let s3 = write("s3", "s3-secret\r\n");
    let google = write("google", "google-secret\n");
    let smtp = write("smtp", "smtps://u:p@mail.example.com:465\n");
    let telegram = write("telegram", "123:abc\n");
    let mut vars: Vec<(&str, &str)> = Vec::new();
    vars.extend([
        ("BACKUP_PASSPHRASE", "ignored: the file wins"),
        ("BACKUP_PASSPHRASE_FILE", pp.as_str()),
        ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
        ("BACKUP_S3_BUCKET", "b"),
        ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
        ("BACKUP_S3_SECRET_KEY_FILE", s3.as_str()),
        ("GOOGLE_CLIENT_ID", "id"),
        ("GOOGLE_CLIENT_SECRET_FILE", google.as_str()),
        ("SMTP_URL_FILE", smtp.as_str()),
        ("TELEGRAM_BOT_TOKEN_FILE", telegram.as_str()),
    ]);
    let c = cfg(&vars).unwrap();
    assert_eq!(
        c.backup.passphrase.unwrap().expose(),
        b" twelve chars or more "
    );
    assert_eq!(c.backup.s3.unwrap().secret_key.expose(), b"s3-secret");
    assert_eq!(c.google.unwrap().client_secret.expose(), b"google-secret");
    assert_eq!(
        c.smtp_url.unwrap().expose(),
        b"smtps://u:p@mail.example.com:465"
    );
    assert_eq!(c.telegram_bot_token.unwrap().expose(), b"123:abc");

    let err = format!(
        "{:#}",
        cfg(&[("BACKUP_PASSPHRASE_FILE", "/nonexistent/pp")]).unwrap_err()
    );
    assert!(err.contains("cannot read BACKUP_PASSPHRASE_FILE"), "{err}");
}

#[test]
fn partial_s3_settings_stop_startup() {
    let mut vars: Vec<(&str, &str)> = Vec::new();
    vars.extend([
        ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
        ("BACKUP_S3_BUCKET", "b"),
        ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
        ("BACKUP_S3_SECRET", "typo: not the right name"),
    ]);
    let err = cfg(&vars).unwrap_err().to_string();
    assert!(err.contains("missing: BACKUP_S3_SECRET_KEY"), "{err}");
    assert!(!err.contains("typo"), "{err}");
}

#[test]
fn debug_redacts_secret() {
    let text = format!("{:?}", split());
    assert!(!text.contains(SECRET));
    assert!(text.contains("Secret(**redacted**)"));
}

#[test]
fn smtp_settings_are_checked_without_quoting_them() {
    for (key, bad) in [
        ("SMTP_URL", "ftp://x"),
        ("SMTP_URL", "not a url hunter2"),
        ("SMTP_URL", "smtps:///nohost"),
        // A password without a user would be ignored.
        ("SMTP_URL", "smtps://:hunter2@mail.example.com:465"),
        ("SMTP_FROM", "nobody hunter2"),
    ] {
        let err = format!("{:#}", cfg(&[(key, bad)]).unwrap_err());
        assert!(err.contains(key), "{key}: {err}");
        assert!(!err.contains(bad), "{key}: {err}");
    }
    let c = cfg(&[
        ("SMTP_URL", "smtps://me%40x.org:p%2Bss@mail.example.com:465"),
        ("SMTP_FROM", "Blog <alerts@example.com>"),
        ("TELEGRAM_BOT_TOKEN", "123:ABCsecret"),
    ])
    .unwrap();
    let text = format!("{c:?}");
    assert!(
        !text.contains("p%2Bss") && !text.contains("123:ABCsecret"),
        "{text}"
    );
    let url = std::str::from_utf8(c.smtp_url.as_ref().unwrap().expose()).unwrap();
    let url = SmtpUrl::parse(url).unwrap();
    assert_eq!(url.security, SmtpSecurity::Tls);
    assert_eq!(url.host, "mail.example.com");
    assert_eq!(url.port, Some(465));
    assert_eq!(url.user.as_deref(), Some("me@x.org"));
    assert_eq!(url.password.as_deref(), Some("p+ss"));
    assert_eq!(url.secrets(), ["p+ss", "p%2Bss"]);
    let plain = SmtpUrl::parse("smtp://mail.example.com").unwrap();
    assert_eq!(plain.security, SmtpSecurity::StartTls);
    assert_eq!((plain.port, plain.user, plain.password), (None, None, None));
}

const S3_VARS: [(&str, &str); 4] = [
    ("BACKUP_S3_ENDPOINT", "https://x.r2.cloudflarestorage.com"),
    ("BACKUP_S3_BUCKET", "blog-backups"),
    ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
    ("BACKUP_S3_SECRET_KEY", "s3-secret-value"),
];

#[test]
fn s3_config_needs_all_four() {
    let c = cfg(&S3_VARS).unwrap();
    let s3 = c.backup.s3.expect("all four set");
    assert_eq!(s3.bucket, "blog-backups");
    assert_eq!(s3.access_key, "AKIAEXAMPLE");
    assert_eq!(s3.secret_key.expose(), b"s3-secret-value");
    // Three of four is a mistake, not "no S3": startup stops and names
    // the missing variable.
    for (name, _) in S3_VARS {
        let vars: Vec<_> = S3_VARS.into_iter().filter(|(k, _)| *k != name).collect();
        let err = cfg(&vars).unwrap_err().to_string();
        assert!(err.ends_with(&format!("missing: {name}")), "{err}");
    }
    assert!(cfg(&[]).unwrap().backup.s3.is_none());
}

#[test]
fn s3_defaults() {
    let s3 = cfg(&S3_VARS).unwrap().backup.s3.unwrap();
    assert_eq!(s3.region, "us-east-1");
    assert_eq!(s3.prefix, "featherpost/");
    let mut vars = S3_VARS.to_vec();
    vars.extend([
        ("BACKUP_S3_PREFIX", "blog/main"),
        ("BACKUP_S3_REGION", "auto"),
    ]);
    let s3 = cfg(&vars).unwrap().backup.s3.unwrap();
    assert_eq!(s3.prefix, "blog/main/");
    assert_eq!(s3.region, "auto");
    let mut vars = S3_VARS.to_vec();
    vars.push(("BACKUP_S3_PREFIX", "blog/"));
    assert_eq!(cfg(&vars).unwrap().backup.s3.unwrap().prefix, "blog/");
}

#[test]
fn s3_endpoint_https_or_loopback_http() {
    let with = |endpoint: &'static str| {
        let mut vars = S3_VARS.to_vec();
        vars[0] = ("BACKUP_S3_ENDPOINT", endpoint);
        cfg(&vars)
    };
    assert!(with("https://x.r2.cloudflarestorage.com").is_ok());
    assert!(with("http://127.0.0.1:9000").is_ok());
    assert!(with("http://localhost:9000").is_ok());
    assert!(with("http://[::1]:9000").is_ok());
    for bad in [
        "http://example.com",
        "ftp://x",
        "not a url",
        "https://user:hunter2pw@host.example.com",
        "https://justuser@host.example.com",
    ] {
        let err = format!("{:#}", with(bad).unwrap_err());
        assert!(err.contains("BACKUP_S3_ENDPOINT"), "{bad}: {err}");
        assert!(!err.contains("hunter2pw"), "{bad}: {err}");
    }
}

#[test]
fn passphrase_min_12() {
    let err = cfg(&[("BACKUP_PASSPHRASE", "elevenchars")])
        .unwrap_err()
        .to_string();
    assert_eq!(err, "BACKUP_PASSPHRASE needs at least 12 characters");
    assert!(!err.contains("elevenchars"));
    let c = cfg(&[("BACKUP_PASSPHRASE", "twelve-chars")]).unwrap();
    assert_eq!(c.backup.passphrase.unwrap().expose(), b"twelve-chars");
    assert!(cfg(&[]).unwrap().backup.passphrase.is_none());
}

#[test]
fn passphrase_is_not_trimmed() {
    let c = cfg(&[("BACKUP_PASSPHRASE", "  pass phrase 12  ")]).unwrap();
    assert_eq!(c.backup.passphrase.unwrap().expose(), b"  pass phrase 12  ");
    // 12 characters only counting the spaces still passes: no trimming.
    assert!(cfg(&[("BACKUP_PASSPHRASE", "    ab    ")]).is_err());
    assert!(
        cfg(&[("BACKUP_PASSPHRASE", "")])
            .unwrap()
            .backup
            .passphrase
            .is_none()
    );
}

#[test]
fn google_needs_both() {
    let err = cfg(&[("GOOGLE_CLIENT_ID", "id")]).unwrap_err().to_string();
    assert!(err.contains("GOOGLE_CLIENT_SECRET"), "{err}");
    let err = cfg(&[("GOOGLE_CLIENT_SECRET", "g-secret-xyz987")])
        .unwrap_err()
        .to_string();
    assert!(err.contains("GOOGLE_CLIENT_ID"), "{err}");
    assert!(!err.contains("g-secret-xyz987"), "{err}");
    let c = cfg(&[("GOOGLE_CLIENT_ID", "id"), ("GOOGLE_CLIENT_SECRET", "sec")]).unwrap();
    let g = c.google.unwrap();
    assert_eq!(g.client_id, "id");
    assert_eq!(g.client_secret.expose(), b"sec");
    assert!(cfg(&[]).unwrap().google.is_none());
}

#[test]
fn secrets_debug_redacted() {
    let mut vars = S3_VARS.to_vec();
    vars.extend([
        ("GOOGLE_CLIENT_ID", "client-id"),
        ("GOOGLE_CLIENT_SECRET", "google-secret-value"),
        ("BACKUP_PASSPHRASE", "passphrase-value-123"),
    ]);
    let c = cfg(&vars).unwrap();
    let text = format!("{:?} {:?}", c.google, c.backup);
    for secret in [
        "s3-secret-value",
        "google-secret-value",
        "passphrase-value-123",
    ] {
        assert!(!text.contains(secret), "{text}");
    }
    assert!(text.contains("Secret(**redacted**)"));
}

#[test]
fn backup_dirs() {
    let c = cfg(&[("DATA_DIR", "/d")]).unwrap();
    assert_eq!(c.secrets_dir(), PathBuf::from("/d/secrets"));
    assert_eq!(c.backup_tmp_dir(), PathBuf::from("/d/tmp/backup"));
    assert_eq!(c.export_tmp_dir(), PathBuf::from("/d/tmp/export"));
}

#[test]
fn rejects_unknown_mode() {
    assert!(cfg(&[("DEPLOY_MODE", "cluster")]).is_err());
}

#[test]
fn normalizes_hosts() {
    assert_eq!(normalize_host("Example.COM:8080"), "example.com");
    assert_eq!(normalize_host("example.com."), "example.com");
    assert_eq!(normalize_host("[::1]:3000"), "::1");
    assert_eq!(normalize_host("localhost"), "localhost");
}

#[test]
fn trusted_proxies_are_read_and_checked() {
    assert_eq!(cfg(&[]).unwrap().trusted_proxies, TrustedProxies::Private);
    let t = cfg(&[("TRUSTED_PROXIES", "10.0.0.2, 100.64.0.0/10")])
        .unwrap()
        .trusted_proxies;
    assert!(t.trusts("10.0.0.2".parse().unwrap()));
    assert!(!t.trusts("10.0.0.3".parse().unwrap()));
    let err = cfg(&[("TRUSTED_PROXIES", "proxy.lan")]).unwrap_err();
    assert!(
        format!("{err:#}").contains("invalid TRUSTED_PROXIES"),
        "{err:#}"
    );
}

#[test]
fn theme_store_is_on_unless_off() {
    assert!(cfg(&[]).unwrap().theme_store);
    assert!(cfg(&[("THEME_STORE", "on")]).unwrap().theme_store);
    assert!(!cfg(&[("THEME_STORE", "off")]).unwrap().theme_store);
    assert!(cfg(&[("THEME_STORE", "no")]).is_err());
}

/// `mode` with a portfolio domain.
fn with_portfolio(mode: &str, host: &str) -> anyhow::Result<Config> {
    cfg(&[
        ("DEPLOY_MODE", mode),
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", "admin.example.com"),
        ("PAGES_HOST", "pages.example.com"),
        ("PORTFOLIO_HOST", host),
        ("SESSION_SECRET", SECRET),
    ])
}

#[test]
fn the_portfolio_has_its_own_host() {
    for mode in ["split", "single"] {
        let c = with_portfolio(mode, "Me.Example.com").unwrap();
        assert_eq!(c.portfolio_host.as_deref(), Some("me.example.com"));
        assert_eq!(
            c.portfolio_origin().as_deref(),
            Some("https://me.example.com")
        );
        assert_eq!(c.classify(Some("ME.example.com:443")), Site::Portfolio);
        assert_eq!(c.classify(Some("evil.test")), Site::Unknown);
        let none = with_portfolio(mode, "").unwrap();
        assert_eq!(none.portfolio_host, None);
        assert_eq!(none.classify(Some("me.example.com")), Site::Unknown);
        assert_eq!(none.classify(None), Site::Unknown);
    }
    let local = with_portfolio("local", "me.example.com").unwrap();
    assert_eq!(local.portfolio_host, None);
}

/// Its own domain first, else the blog's `/portfolio`, except in split mode.
#[test]
fn where_readers_open_the_portfolio() {
    for (mode, host, on_blog, url, address) in [
        ("split", "", false, None, None),
        (
            "split",
            "me.example.com",
            false,
            Some("https://me.example.com/"),
            Some("me.example.com"),
        ),
        (
            "single",
            "",
            true,
            Some("/portfolio"),
            Some("blog.example.com/portfolio"),
        ),
        (
            "single",
            "me.example.com",
            false,
            Some("https://me.example.com/"),
            Some("me.example.com"),
        ),
        ("local", "", true, Some("/portfolio"), Some("/portfolio")),
        (
            "local",
            "me.example.com",
            true,
            Some("/portfolio"),
            Some("/portfolio"),
        ),
    ] {
        let c = with_portfolio(mode, host).unwrap();
        assert_eq!(c.portfolio_on_blog(), on_blog, "{mode} {host}");
        assert_eq!(c.portfolio_url().as_deref(), url, "{mode} {host}");
        assert_eq!(c.portfolio_address().as_deref(), address, "{mode} {host}");
    }
}

#[test]
fn a_bad_portfolio_host_stops_the_start() {
    for bad in [
        "me",
        "https://me.example.com",
        "me.example.com/cv",
        "me.example.com:8443",
        "me.example.com.",
        "203.0.113.7",
        "[::1]",
        "-me.example.com",
        "me..example.com",
        "me example.com",
        "me.example.com;x",
        "hồsơ.example.com",
    ] {
        let err = with_portfolio("split", bad).unwrap_err().to_string();
        assert!(err.contains("invalid PORTFOLIO_HOST"), "{bad}: {err}");
    }
    let long = format!("{}.example.com", "a".repeat(64));
    assert!(with_portfolio("split", &long).is_err());
    for taken in ["blog.example.com", "Admin.example.com", "pages.example.com"] {
        let err = with_portfolio("split", taken).unwrap_err().to_string();
        assert!(err.contains("must differ"), "{taken}: {err}");
    }
    // Single mode ignores the other two hosts, so they are free there.
    assert!(with_portfolio("single", "blog.example.com").is_err());
    assert!(with_portfolio("single", "pages.example.com").is_ok());
}
