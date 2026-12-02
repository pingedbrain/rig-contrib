//! Bad and dead OTLP endpoints are reported, not silent.

use std::net::TcpListener;

use opentelemetry::trace::{Tracer, TracerProvider as _};
use rig_otel::Telemetry;

/// The warnings rig-otel emits, recorded by the global default.
pub(crate) mod warnings {
    use std::sync::Mutex;

    use tracing::field::{Field, Visit};
    use tracing::{Event, Level, Subscriber};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::Context;

    static RECORDED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// The recorded warnings that contain `needle`. Tests run in parallel and
    /// share this buffer, so each one filters by a string unique to it.
    pub(crate) fn containing(needle: &str) -> Vec<String> {
        RECORDED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|message| message.contains(needle))
            .cloned()
            .collect()
    }

    pub(crate) struct Recorder;

    struct Message(String);

    impl Visit for Message {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
    }

    impl<S: Subscriber> Layer<S> for Recorder {
        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            let meta = event.metadata();
            if *meta.level() == Level::WARN && meta.target().starts_with("rig_otel") {
                let mut message = Message(String::new());
                event.record(&mut message);
                RECORDED
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(message.0);
            }
        }
    }
}

/// Set in a child process only. The parent sets `OTEL_EXPORTER_OTLP_ENDPOINT`
/// on the child, so no test in this process changes the environment that the
/// other tests read.
const CHILD: &str = "RIG_OTEL_ENDPOINT_CHILD";

/// Runs the test `case` in a child process with `OTEL_EXPORTER_OTLP_ENDPOINT`
/// set to `endpoint`.
fn run_child(case: &str, endpoint: &str) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", case, "--nocapture"])
        .env(CHILD, "1")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT")
        .env_remove("OTEL_SEMCONV_STABILITY_OPT_IN")
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{case} with {endpoint}: {}",
        output.status
    );
    // Guards against a renamed case passing by running no test at all.
    assert!(stdout.contains("1 passed"), "{case} did not run: {stdout}");
}

#[test]
fn an_invalid_endpoint_is_reported_and_setup_still_succeeds() {
    run_child("endpoint::child_invalid_endpoint", "not-a-url");
}

#[test]
fn child_invalid_endpoint() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    crate::pin_global_default();
    let (_telemetry, _) = Telemetry::builder()
        .logs(false)
        .build()
        .expect("setup succeeds with a bad endpoint");

    let warned = warnings::containing("OTEL_EXPORTER_OTLP_ENDPOINT=not-a-url");
    assert_eq!(warned.len(), 1, "{warned:?}");
}

#[test]
fn an_unreachable_endpoint_warns_once_naming_the_endpoint_and_signal() {
    // A port nothing listens on: bind, note the port, release it.
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free local port")
        .port();
    run_child(
        "endpoint::child_unreachable_endpoint",
        &format!("http://127.0.0.1:{port}"),
    );
}

#[test]
fn child_unreachable_endpoint() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let endpoint = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").expect("set by the parent");
    crate::pin_global_default();
    let (telemetry, _) = Telemetry::builder()
        .logs(false)
        .build()
        .expect("setup succeeds with an unreachable endpoint");

    let tracer = telemetry.tracer_provider().tracer("endpoint-test");
    for _ in 0..3 {
        drop(tracer.start("export me"));
        assert!(telemetry.tracer_provider().force_flush().is_err());
    }

    let warned = warnings::containing(&endpoint);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("OTLP traces export"), "{warned:?}");
}
