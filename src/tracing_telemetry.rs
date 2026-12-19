//! 结构化 `tracing` 订阅器初始化与慢阶段告警层（零新增依赖）。
//!
//! 默认完全静默（不安装全局订阅器，既有 `simplelog` 与控制台日志零变化，所有 `tracing::*_span!`
//! 走快速 `Interest::Never` 路径）。仅当显式配置环境变量时启用：
//! - `AIOS_LOG_FORMAT=json`：向 stderr 输出结构化 JSON tracing 事件。
//! - `AIOS_SLOW_SPAN_MS=<N>`（`N > 0`）：任何 span 持续时间达到或超过 `N` ms 时打印一条带字段的慢阶段告警。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::level_filters::LevelFilter;
use tracing::{Subscriber};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;

pub const LOG_FORMAT_ENV: &str = "AIOS_LOG_FORMAT";
pub const SLOW_SPAN_MS_ENV: &str = "AIOS_SLOW_SPAN_MS";

static SLOW_SPANS_TOTAL: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryConfig {
    pub json_enabled: bool,
    pub slow_span_threshold_ms: Option<u64>,
}

impl TelemetryConfig {
    pub fn from_raw(log_format: Option<&str>, slow_span_ms: Option<&str>) -> Self {
        let json_enabled = log_format
            .map(str::trim)
            .is_some_and(|value| value.eq_ignore_ascii_case("json"));
        let slow_span_threshold_ms = slow_span_ms
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|&ms| ms > 0);
        Self {
            json_enabled,
            slow_span_threshold_ms,
        }
    }

    pub fn from_env() -> Self {
        Self::from_raw(
            std::env::var(LOG_FORMAT_ENV).ok().as_deref(),
            std::env::var(SLOW_SPAN_MS_ENV).ok().as_deref(),
        )
    }

    pub fn is_active(&self) -> bool {
        self.json_enabled || self.slow_span_threshold_ms.is_some()
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TelemetrySnapshot {
    pub json_enabled: bool,
    pub slow_span_threshold_ms: Option<u64>,
    pub slow_spans_total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlowSpanEvent {
    pub name: &'static str,
    pub target: &'static str,
    pub elapsed_ms: u64,
    pub fields: BTreeMap<String, String>,
}

impl SlowSpanEvent {
    pub fn format_line(&self) -> String {
        if self.fields.is_empty() {
            format!(
                "[slow-span] span={} target={} elapsed_ms={}",
                self.name, self.target, self.elapsed_ms
            )
        } else {
            let fields = self
                .fields
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "[slow-span] span={} target={} elapsed_ms={} {fields}",
                self.name, self.target, self.elapsed_ms
            )
        }
    }
}

struct SpanTiming {
    started_at: Instant,
    fields: BTreeMap<String, String>,
}

struct FieldCollector<'a>(&'a mut BTreeMap<String, String>);

impl Visit for FieldCollector<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0
            .insert(field.name().to_owned(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }
}

type SlowSpanSink = Arc<dyn Fn(SlowSpanEvent) + Send + Sync>;

pub struct SlowSpanLayer {
    threshold: Duration,
    sink: SlowSpanSink,
}

impl SlowSpanLayer {
    pub fn new(threshold: Duration) -> Self {
        Self::with_sink(threshold, |event| {
            SLOW_SPANS_TOTAL.fetch_add(1, Ordering::Relaxed);
            log::warn!("{}", event.format_line());
        })
    }

    pub fn with_sink(
        threshold: Duration,
        sink: impl Fn(SlowSpanEvent) + Send + Sync + 'static,
    ) -> Self {
        Self {
            threshold,
            sink: Arc::new(sink),
        }
    }
}

impl<S> Layer<S> for SlowSpanLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            let mut fields = BTreeMap::new();
            attrs.record(&mut FieldCollector(&mut fields));
            span.extensions_mut().insert(SpanTiming {
                started_at: Instant::now(),
                fields,
            });
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            if let Some(timing) = span.extensions_mut().get_mut::<SpanTiming>() {
                values.record(&mut FieldCollector(&mut timing.fields));
            }
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        let timing = span.extensions_mut().remove::<SpanTiming>();
        let Some(timing) = timing else {
            return;
        };
        let elapsed = timing.started_at.elapsed();
        if elapsed >= self.threshold {
            let meta = span.metadata();
            (self.sink)(SlowSpanEvent {
                name: meta.name(),
                target: meta.target(),
                elapsed_ms: elapsed.as_millis() as u64,
                fields: timing.fields,
            });
        }
    }
}

static ACTIVE_CONFIG: OnceLock<TelemetryConfig> = OnceLock::new();

/// 按环境变量幂等初始化结构化 tracing 订阅器；未配置时零开销跳过。
pub fn init_from_env() -> TelemetryConfig {
    *ACTIVE_CONFIG.get_or_init(|| {
        let config = TelemetryConfig::from_env();
        if !config.is_active() {
            return config;
        }
        let filter = Targets::new()
            .with_target("aios_database", LevelFilter::TRACE)
            .with_target("aios_server", LevelFilter::TRACE)
            .with_target("aios_increment", LevelFilter::TRACE)
            .with_target("aios_mesh_tessellate", LevelFilter::TRACE)
            .with_target("aios_relay", LevelFilter::TRACE)
            .with_target("aios_review", LevelFilter::TRACE)
            .with_target("aios_rule_check", LevelFilter::TRACE);
        let slow_layer = config
            .slow_span_threshold_ms
            .map(|ms| SlowSpanLayer::new(Duration::from_millis(ms)));
        let json_layer = config.json_enabled.then(|| {
            tracing_subscriber::fmt::layer()
                .json()
                .with_target(true)
                .with_writer(std::io::stderr)
        });
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(slow_layer)
            .with(json_layer)
            .try_init();
        config
    })
}

pub fn snapshot() -> TelemetrySnapshot {
    let config = ACTIVE_CONFIG
        .get()
        .copied()
        .unwrap_or_else(TelemetryConfig::from_env);
    TelemetrySnapshot {
        json_enabled: config.json_enabled,
        slow_span_threshold_ms: config.slow_span_threshold_ms,
        slow_spans_total: SLOW_SPANS_TOTAL.load(Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn telemetry_config_defaults_disabled_and_parses_env_values() {
        let off = TelemetryConfig::from_raw(None, None);
        assert!(!off.is_active());
        assert!(!off.json_enabled);
        assert_eq!(off.slow_span_threshold_ms, None);

        let zero = TelemetryConfig::from_raw(Some("text"), Some("0"));
        assert!(!zero.is_active());

        let invalid = TelemetryConfig::from_raw(Some(""), Some("abc"));
        assert!(!invalid.is_active());

        let json_only = TelemetryConfig::from_raw(Some(" JSON "), None);
        assert!(json_only.is_active());
        assert!(json_only.json_enabled);
        assert_eq!(json_only.slow_span_threshold_ms, None);

        let slow_only = TelemetryConfig::from_raw(None, Some(" 250 "));
        assert!(slow_only.is_active());
        assert!(!slow_only.json_enabled);
        assert_eq!(slow_only.slow_span_threshold_ms, Some(250));
    }

    #[test]
    fn slow_span_layer_emits_only_above_threshold_with_structured_fields() {
        let recorded: Arc<Mutex<Vec<SlowSpanEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_buf = Arc::clone(&recorded);
        let layer = SlowSpanLayer::with_sink(Duration::from_millis(15), move |event| {
            sink_buf.lock().unwrap().push(event);
        });
        let subscriber = tracing_subscriber::registry().with(layer);

        tracing::subscriber::with_default(subscriber, || {
            {
                let _fast = tracing::info_span!("fast.op", dbnum = 1001u32).entered();
            }
            {
                let span = tracing::info_span!(
                    "slow.op",
                    dbnum = 7997u32,
                    roots = 12usize,
                    stage = tracing::field::Empty
                );
                let _entered = span.enter();
                span.record("stage", "persist");
                std::thread::sleep(Duration::from_millis(25));
            }
        });

        let events = recorded.lock().unwrap();
        assert_eq!(events.len(), 1, "only the slow span should be recorded: {events:?}");
        assert_eq!(events[0].name, "slow.op");
        assert!(events[0].elapsed_ms >= 15);
        assert_eq!(events[0].fields.get("dbnum").map(String::as_str), Some("7997"));
        assert_eq!(events[0].fields.get("roots").map(String::as_str), Some("12"));
        assert_eq!(events[0].fields.get("stage").map(String::as_str), Some("persist"));
        let line = events[0].format_line();
        assert!(line.contains("[slow-span] span=slow.op"), "{line}");
        assert!(line.contains("dbnum=7997"), "{line}");
        assert!(line.contains("stage=persist"), "{line}");
    }
}
