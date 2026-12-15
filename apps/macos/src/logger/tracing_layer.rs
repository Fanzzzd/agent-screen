//! Structured `tracing` subscriber layer backed by `logger::AsyncWriter`.
//!
//! Spans (`mcp.tool`, `control.connection`, `control.request`, `control.dispatch`)
//! carry correlation IDs across async boundaries without changing the non-blocking
//! writer, debug file rotation, panic direct mode, or `displays.log` routing.
//! Remaining `log::*` callers (such as GPUI and `phone/`) bridge into this layer
//! through `tracing_log::LogTracer`.

use std::fmt::Write as _;
use tracing::field::{Field, Visit};
use tracing::{Event, Id, Level, Metadata, Subscriber};
use tracing_log::NormalizeEvent as _;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

#[derive(Clone, Copy, Debug)]
struct Config {
    debug: bool,
    diagnostics: bool,
    all: bool,
}

type ConfigFn = Box<dyn Fn() -> Config + Send + Sync>;
type SinkFn = Box<dyn Fn(&str, log::Level, &str) + Send + Sync>;

/// Formats `tracing` events with their active span stack and hands them to the
/// app's non-blocking log writer under the same filter rules as `Logger`.
pub(crate) struct TracingLayer {
    config: ConfigFn,
    sink: SinkFn,
}

impl TracingLayer {
    pub(crate) fn live() -> Self {
        Self {
            config: Box::new(|| Config {
                debug: cfg!(debug_assertions) || super::debug_switch(),
                diagnostics: crate::mac::click_diagnostics::enabled(),
                all: super::log_all(),
            }),
            sink: Box::new(super::write_formatted),
        }
    }

    #[cfg(test)]
    fn with_sink(
        config: Config,
        sink: impl Fn(&str, log::Level, &str) + Send + Sync + 'static,
    ) -> Self {
        Self {
            config: Box::new(move || config),
            sink: Box::new(sink),
        }
    }
}

/// Install the structured tracing registry and bridge `log::*` records into it.
pub(crate) fn install() {
    use tracing_subscriber::layer::SubscriberExt as _;

    // Use `set_global_default` rather than `SubscriberInitExt::try_init`:
    // feature unification enables `tracing-subscriber/tracing-log`, which would
    // otherwise install a default `LogTracer` first and cause our explicit
    // `LevelFilter::Debug` builder below to fail.
    let subscriber = tracing_subscriber::registry().with(TracingLayer::live());
    if tracing::subscriber::set_global_default(subscriber).is_ok()
        && let Err(err) = tracing_log::LogTracer::builder()
            .with_max_level(log::LevelFilter::Debug)
            .init()
    {
        tracing::warn!("log bridge init failed: {err}");
    }
}

struct SpanFields(String);

#[derive(Default)]
struct FieldVisitor {
    message: Option<String>,
    fields: String,
}

fn is_log_bridge_field(name: &str) -> bool {
    matches!(
        name,
        "log.target" | "log.module_path" | "log.file" | "log.line"
    )
}

impl FieldVisitor {
    fn push_kv(&mut self, name: &str, value: std::fmt::Arguments<'_>) {
        if !self.fields.is_empty() {
            self.fields.push(' ');
        }
        write!(self.fields, "{name}={value}").ok();
    }
}

impl Visit for FieldVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if is_log_bridge_field(field.name()) {
            return;
        }
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.push_kv(field.name(), format_args!("{value:?}"));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if is_log_bridge_field(field.name()) {
            return;
        }
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.push_kv(field.name(), format_args!("{value:?}"));
        }
    }
}

fn to_log_level(level: Level) -> log::Level {
    match level {
        Level::ERROR => log::Level::Error,
        Level::WARN => log::Level::Warn,
        Level::INFO => log::Level::Info,
        Level::DEBUG => log::Level::Debug,
        Level::TRACE => log::Level::Trace,
    }
}

fn is_own_target(target: &str) -> bool {
    target.starts_with("AgentScreen")
        || target.starts_with("agent_screen_mcp")
        || target.starts_with("agent_screen_store")
}

fn allows_target(level: log::Level, target: &str, config: Config) -> bool {
    // Never emit `rmcp` tracing or bridged log events even under
    // `AGENTSCREEN_LOG_ALL=1`: rmcp logs full JSON-RPC requests and responses
    // at debug level, which can carry typed text, window titles, and base64
    // screenshots.
    if target == "rmcp" || target.starts_with("rmcp::") {
        return false;
    }
    if is_own_target(target) {
        return super::Logger::allows(level, target, config.debug, config.diagnostics);
    }
    // Third-party libraries (such as GPUI) surface only warnings and errors
    // when `AGENTSCREEN_LOG_ALL=1` is set, never debug/info payloads.
    config.all && level <= log::Level::Warn
}

impl<S> Layer<S> for TracingLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn enabled(&self, metadata: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        if metadata.is_span() {
            return is_own_target(metadata.target());
        }
        // Bridged `log::*` events arrive at tracing-log's static callsite with
        // `target == "log"`; their normalized target is checked in `on_event`.
        if metadata.target() == "log" {
            return true;
        }
        allows_target(
            to_log_level(*metadata.level()),
            metadata.target(),
            (self.config)(),
        )
    }

    fn on_new_span(&self, attrs: &tracing::span::Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        let mut visitor = FieldVisitor::default();
        attrs.record(&mut visitor);
        span.extensions_mut().insert(SpanFields(visitor.fields));
    }

    fn on_record(&self, id: &Id, values: &tracing::span::Record<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        let mut visitor = FieldVisitor::default();
        values.record(&mut visitor);
        if visitor.fields.is_empty() {
            return;
        }
        let mut exts = span.extensions_mut();
        if let Some(existing) = exts.get_mut::<SpanFields>() {
            if !existing.0.is_empty() {
                existing.0.push(' ');
            }
            existing.0.push_str(&visitor.fields);
        } else {
            exts.insert(SpanFields(visitor.fields));
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let normalized = event.normalized_metadata();
        let meta = normalized.as_ref().unwrap_or_else(|| event.metadata());
        let level = to_log_level(*meta.level());
        let target = meta.target();
        if !allows_target(level, target, (self.config)()) {
            return;
        }
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);

        // Machine-parsed targets (`displays.log` and `viewer_click` JSON) keep
        // their raw line shape even when emitted inside an active span.
        let raw_line =
            target == crate::lifecycle::TARGET || target == crate::mac::click_diagnostics::TARGET;
        let mut scope = String::new();
        if !raw_line && let Some(iter) = ctx.event_scope(event) {
            for span in iter.from_root() {
                if !scope.is_empty() {
                    scope.push_str(" > ");
                }
                scope.push_str(span.name());
                let exts = span.extensions();
                if let Some(fields) = exts.get::<SpanFields>()
                    && !fields.0.is_empty()
                {
                    write!(scope, "{{{}}}", fields.0).ok();
                }
            }
        }

        let mut body = String::new();
        if !scope.is_empty() {
            write!(body, "[{scope}]").ok();
        }
        if let Some(message) = visitor.message.as_deref()
            && !message.is_empty()
        {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(message);
        }
        if !visitor.fields.is_empty() {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(&visitor.fields);
        }
        (self.sink)(target, level, &body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Log as _;
    use parking_lot::Mutex;
    use std::sync::Arc;
    use tracing::Instrument as _;
    use tracing_subscriber::layer::SubscriberExt as _;

    #[test]
    fn layer_formats_nested_spans_recorded_fields_and_filters_targets() {
        let lines: Arc<Mutex<Vec<(log::Level, String)>>> = Arc::default();
        let sink_lines = Arc::clone(&lines);
        let subscriber = tracing_subscriber::registry().with(TracingLayer::with_sink(
            Config {
                debug: true,
                diagnostics: false,
                all: false,
            },
            move |_target, level, body| {
                sink_lines.lock().push((level, body.to_string()));
            },
        ));

        tracing::subscriber::with_default(subscriber, || {
            let outer = tracing::info_span!(
                target: "AgentScreen::control",
                "control.connection",
                connection = 7_u64
            );
            let _outer_guard = outer.enter();
            let inner = tracing::debug_span!(
                target: "agent_screen_mcp::host",
                "mcp.tool",
                tool = "computer",
                display_id = tracing::field::Empty
            );
            inner.record("display_id", 42_i64);
            let _inner_guard = inner.enter();
            tracing::debug!(target: "agent_screen_mcp::host", ok = true, "tool done");
            tracing::warn!(target: "agent_screen_store::part", "store warn");
            // Third-party target is suppressed when `all == false`.
            tracing::warn!(target: "other_crate::net", "ignored third-party warn");
        });

        let captured = lines.lock().clone();
        assert_eq!(
            captured,
            vec![
                (
                    log::Level::Debug,
                    "[control.connection{connection=7} > mcp.tool{tool=\"computer\" display_id=42}] tool done ok=true"
                        .to_string()
                ),
                (
                    log::Level::Warn,
                    "[control.connection{connection=7} > mcp.tool{tool=\"computer\" display_id=42}] store warn"
                        .to_string()
                ),
            ]
        );
    }

    #[test]
    fn release_mode_suppresses_debug_but_keeps_warn_and_async_spans() {
        let lines: Arc<Mutex<Vec<(log::Level, String)>>> = Arc::default();
        let sink_lines = Arc::clone(&lines);
        let subscriber = tracing_subscriber::registry().with(TracingLayer::with_sink(
            Config {
                debug: false,
                diagnostics: false,
                all: false,
            },
            move |_target, level, body| {
                sink_lines.lock().push((level, body.to_string()));
            },
        ));

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let _guard = tracing::subscriber::set_default(subscriber);
        assert!(!tracing::enabled!(
            target: "AgentScreen::control",
            Level::DEBUG
        ));
        assert!(tracing::enabled!(
            target: "AgentScreen::control",
            Level::WARN
        ));
        rt.block_on(async {
            let span = tracing::info_span!(
                target: "AgentScreen::control",
                "control.dispatch",
                method = "click"
            );
            async {
                tracing::debug!(target: "AgentScreen::control", "hidden debug");
                tracing::warn!(target: "AgentScreen::control", code = "failed", "dispatch warn");
            }
            .instrument(span)
            .await;
        });

        let captured = lines.lock().clone();
        assert_eq!(
            captured,
            vec![(
                log::Level::Warn,
                "[control.dispatch{method=\"click\"}] dispatch warn code=\"failed\"".to_string()
            )]
        );
    }

    #[test]
    fn rmcp_and_third_party_debug_payloads_are_never_logged_even_with_log_all() {
        let lines: Arc<Mutex<Vec<(log::Level, String)>>> = Arc::default();
        let sink_lines = Arc::clone(&lines);
        let subscriber = tracing_subscriber::registry().with(TracingLayer::with_sink(
            Config {
                debug: true,
                diagnostics: true,
                all: true,
            },
            move |_target, level, body| {
                sink_lines.lock().push((level, body.to_string()));
            },
        ));

        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(
                target: "rmcp::service",
                request = "SECRET_PASSWORD",
                "handling request"
            );
            tracing::info!(
                target: "rmcp::transport",
                payload = "PRIVATE_WINDOW_TITLE",
                "frame"
            );
            tracing::error!(
                target: "rmcp",
                result = "BASE64_SCREENSHOT",
                "transport error"
            );
            // Third-party debug/info stays hidden, while warnings/errors pass under LOG_ALL.
            tracing::debug!(target: "gpui::platform", detail = "hidden", "gpui debug");
            tracing::error!(target: "gpui::platform", "surface lost");
        });

        let captured = lines.lock().clone();
        assert_eq!(
            captured,
            vec![(log::Level::Error, "surface lost".to_string())]
        );
    }

    #[test]
    fn log_tracer_bridges_targets_cleanly_and_blocks_rmcp() {
        let lines: Arc<Mutex<Vec<(String, log::Level, String)>>> = Arc::default();
        let sink_lines = Arc::clone(&lines);
        let subscriber = tracing_subscriber::registry().with(TracingLayer::with_sink(
            Config {
                debug: true,
                diagnostics: false,
                all: true,
            },
            move |target, level, body| {
                sink_lines
                    .lock()
                    .push((target.to_string(), level, body.to_string()));
            },
        ));
        let tracer = tracing_log::LogTracer::new();

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                target: "AgentScreen::control",
                "control.dispatch",
                method = "useDisplay"
            );
            let _guard = span.enter();
            let emit = |level: log::Level, target: &str, msg: &str| {
                tracer.log(
                    &log::Record::builder()
                        .level(level)
                        .target(target)
                        .module_path(Some(target))
                        .file(Some("src/example.rs"))
                        .line(Some(42))
                        .args(format_args!("{msg}"))
                        .build(),
                );
            };
            emit(log::Level::Warn, "AgentScreen::phone::ios_usb", "usb reset");
            emit(log::Level::Error, "rmcp::service", "SECRET_PAYLOAD");
            emit(log::Level::Debug, "gpui::platform", "gpui debug hidden");
            emit(log::Level::Warn, "gpui::platform", "gpui warning shown");
        });

        let captured = lines.lock().clone();
        assert_eq!(
            captured,
            vec![
                (
                    "AgentScreen::phone::ios_usb".to_string(),
                    log::Level::Warn,
                    "[control.dispatch{method=\"useDisplay\"}] usb reset".to_string(),
                ),
                (
                    "gpui::platform".to_string(),
                    log::Level::Warn,
                    "[control.dispatch{method=\"useDisplay\"}] gpui warning shown".to_string(),
                ),
            ]
        );
    }

    #[test]
    fn machine_parsed_targets_omit_span_prefixes() {
        let lines: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let sink_lines = Arc::clone(&lines);
        let subscriber = tracing_subscriber::registry().with(TracingLayer::with_sink(
            Config {
                debug: false,
                diagnostics: true,
                all: false,
            },
            move |target, _level, body| {
                sink_lines
                    .lock()
                    .push((target.to_string(), body.to_string()));
            },
        ));

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                target: "AgentScreen::control",
                "control.dispatch",
                method = "endDisplay"
            );
            let _guard = span.enter();
            tracing::info!(
                target: crate::lifecycle::TARGET,
                "ended display=3 kind=virtual reason=agent"
            );
            tracing::info!(
                target: crate::mac::click_diagnostics::TARGET,
                "{{\"stage\":\"stamp\"}}"
            );
        });

        let captured = lines.lock().clone();
        assert_eq!(
            captured,
            vec![
                (
                    crate::lifecycle::TARGET.to_string(),
                    "ended display=3 kind=virtual reason=agent".to_string(),
                ),
                (
                    crate::mac::click_diagnostics::TARGET.to_string(),
                    "{\"stage\":\"stamp\"}".to_string(),
                ),
            ]
        );
    }
}
