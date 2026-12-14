//! The log output: text or JSON lines, with a cap no `RUST_LOG` can lift.

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Filter, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, filter::FilterExt, filter::filter_fn};

/// `LOG_FORMAT=json` for machine-readable logs (default in Docker), otherwise human-readable.
/// `default` is the filter when `RUST_LOG` is not set.
pub(crate) fn init_tracing(default: &str) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    let json = std::env::var("LOG_FORMAT").is_ok_and(|v| v.eq_ignore_ascii_case("json"));
    tracing_subscriber::registry()
        .with(log_layer(json, std::io::stdout).with_filter(log_filter(filter)))
        .init();
}

/// The log output, as text or JSON lines, written to `writer`.
fn log_layer<S, W>(json: bool, writer: W) -> Box<dyn Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let layer = tracing_subscriber::fmt::layer().with_writer(writer);
    if json {
        layer.json().boxed()
    } else {
        layer.boxed()
    }
}

/// `RUST_LOG`'s filter, then a cap that no `RUST_LOG` can lift: the HTTP
/// client used for Telegram logs the request URL (`…/bot<token>/…`) and
/// the raw bytes it sends at debug and trace level, so its targets
/// (`ureq`, `ureq_proto`) only ever log at info and above. Without the
/// cap, `RUST_LOG=trace` would print the bot token.
fn log_filter<S>(filter: EnvFilter) -> impl Filter<S> + Send + Sync + 'static
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    filter.and(filter_fn(|meta| {
        let target = meta.target();
        let sender = ["ureq", "ureq_proto"].iter().any(|crate_name| {
            target == *crate_name || target.starts_with(&format!("{crate_name}::"))
        });
        !sender || *meta.level() <= tracing::Level::INFO
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn trace_logging_never_shows_the_telegram_request() {
        for json in [false, true] {
            let out = Captured::default();
            let writer = out.clone();
            let filter = EnvFilter::new("trace,ureq=trace,ureq::run=trace,ureq_proto=trace");
            let subscriber = tracing_subscriber::registry()
                .with(log_layer(json, move || writer.clone()).with_filter(log_filter(filter)));
            tracing::subscriber::with_default(subscriber, || {
                tracing::debug!(target: "ureq::run", "POST https://api.telegram.org/bot123:ABC/x");
                tracing::trace!(target: "ureq_proto::util", "bot123:ABC");
                tracing::trace!(target: "ureq", "bot123:ABC");
                tracing::info!(target: "ureq::run", "kept-info");
                tracing::trace!(target: "featherpost::jobs", "kept-trace");
                tracing::trace!(target: "ureqx", "kept-other");
            });
            let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
            assert!(!text.contains("123:ABC"), "{text}");
            for kept in ["kept-info", "kept-trace", "kept-other"] {
                assert!(text.contains(kept), "{kept}: {text}");
            }
        }
    }
}
