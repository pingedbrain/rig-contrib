//! GenAI metrics read from Rig's spans: how long each model and tool call
//! took, the tokens it used, and the tool calls and model requests behind an
//! agent run.
//!
//! Which GenAI names are emitted is chosen by [`GenAiSemconv`]: the names Rig
//! has always used by default, the current semantic conventions' names, or
//! both.

use std::time::Instant;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram, Meter};
use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::{LookupSpan, SpanRef};

/// The environment variable that opts into the current GenAI names, as the
/// OpenTelemetry semantic conventions define it.
pub(crate) const OPT_IN_VAR: &str = "OTEL_SEMCONV_STABILITY_OPT_IN";

/// The opt-in list entry for the current names only.
const LATEST_ENTRY: &str = "gen_ai_latest_experimental";

/// The opt-in list entry for the old and the current names together.
const DUPLICATE_ENTRY: &str = "gen_ai_latest_experimental/dup";

/// Bucket boundaries for `gen_ai.client.operation.duration` (the legacy name)
/// and the `rig.*` duration metrics, in seconds.
const DURATION_BUCKETS: [f64; 14] = [
    0.01, 0.02, 0.04, 0.08, 0.16, 0.32, 0.64, 1.28, 2.56, 5.12, 10.24, 20.48, 40.96, 81.92,
];

/// Bucket boundaries the GenAI semantic conventions advise for
/// `gen_ai.client.inference.duration`, `gen_ai.client.embeddings.duration`,
/// `gen_ai.retrieval.duration` and `gen_ai.client.operation.duration`, in
/// seconds.
const SPEC_DURATION_BUCKETS: [f64; 12] = [
    0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
];

/// Bucket boundaries the GenAI semantic conventions advise for
/// `gen_ai.invoke_agent.duration`, in seconds.
const INVOKE_AGENT_BUCKETS: [f64; 18] = [
    0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0, 7200.0,
    21600.0, 43200.0, 86400.0,
];

/// Bucket boundaries the GenAI semantic conventions advise for the token
/// histograms.
const TOKEN_BUCKETS: [f64; 14] = [
    1.0, 4.0, 16.0, 64.0, 256.0, 1024.0, 4096.0, 16384.0, 65536.0, 262144.0, 1048576.0, 4194304.0,
    16777216.0, 67108864.0,
];

/// Which GenAI metric names are recorded.
///
/// The names Rig has always emitted are the default, so existing dashboards
/// keep working. The current semantic conventions renamed them (see the
/// crate README, "Metric names and migration"); opt in to the new names with
/// [`TelemetryBuilder::metrics_semconv`](crate::TelemetryBuilder::metrics_semconv),
/// or with `OTEL_SEMCONV_STABILITY_OPT_IN=gen_ai_latest_experimental`. The
/// explicit option wins over the environment variable.
///
/// The legacy names are deprecated in favour of the current ones, which become
/// the default in a later release. `rig.*` metrics are the same in every mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum GenAiSemconv {
    /// The legacy names only: `gen_ai.client.operation.duration` and
    /// `gen_ai.client.token.usage`, as Rig has always emitted them. The default.
    #[default]
    Legacy,
    /// The current semantic conventions' names, with the current duration
    /// buckets: for example `gen_ai.client.inference.duration` and the
    /// `gen_ai.client.inference.usage.*` counters. The generic
    /// `gen_ai.client.operation.duration` stays for operations with no
    /// dedicated name (`rerank`, `transcription`, `image_generation`,
    /// `audio_generation`), as the semantic conventions keep it for those, and
    /// records them with the current buckets. Retrieval records
    /// `gen_ai.retrieval.duration`. No legacy token histogram is recorded.
    Latest,
    /// Both the legacy and the current names, so dashboards can move without a
    /// gap. Costs roughly twice the GenAI metric series. Given together with
    /// `gen_ai_latest_experimental` in the variable, this mode wins.
    Duplicate,
}

/// The mode the opt-in list in `OTEL_SEMCONV_STABILITY_OPT_IN` asks for.
///
/// The list is comma-separated; entries are trimmed and unknown ones ignored.
/// `gen_ai_latest_experimental/dup` gives [`GenAiSemconv::Duplicate`],
/// `gen_ai_latest_experimental` gives [`GenAiSemconv::Latest`], and anything
/// else, including no value, gives [`GenAiSemconv::Legacy`]. If both gen_ai
/// entries are listed, the duplicate mode wins.
pub(crate) fn semconv_from_opt_in(value: Option<&str>) -> GenAiSemconv {
    let mut latest = false;
    for entry in value.unwrap_or_default().split(',').map(str::trim) {
        if entry == DUPLICATE_ENTRY {
            return GenAiSemconv::Duplicate;
        }
        if entry == LATEST_ENTRY {
            latest = true;
        }
    }
    if latest {
        GenAiSemconv::Latest
    } else {
        GenAiSemconv::Legacy
    }
}

/// The mode to use: the explicit option if one was given, else the opt-in
/// list's.
pub(crate) fn resolve_semconv(
    explicit: Option<GenAiSemconv>,
    opt_in: Option<&str>,
) -> GenAiSemconv {
    explicit.unwrap_or_else(|| semconv_from_opt_in(opt_in))
}

/// The legacy instruments, recorded in `Legacy` and `Duplicate` modes.
struct LegacyMetrics {
    duration: Histogram<f64>,
    tokens: Histogram<u64>,
}

impl LegacyMetrics {
    fn new(meter: &Meter) -> Self {
        Self {
            duration: meter
                .f64_histogram("gen_ai.client.operation.duration")
                .with_unit("s")
                .with_description("GenAI operation duration")
                .with_boundaries(DURATION_BUCKETS.to_vec())
                .build(),
            tokens: meter
                .u64_histogram("gen_ai.client.token.usage")
                .with_unit("{token}")
                .with_description("Number of input and output tokens used")
                .with_boundaries(TOKEN_BUCKETS.to_vec())
                .build(),
        }
    }
}

/// The current semantic conventions' instruments, recorded in `Latest` and
/// `Duplicate` modes.
struct LatestMetrics {
    inference_duration: Histogram<f64>,
    embeddings_duration: Histogram<f64>,
    retrieval_duration: Histogram<f64>,
    /// Generic duration for operations with no dedicated name. Only in
    /// `Latest` mode: in `Duplicate` mode the legacy duration already covers
    /// them, and two instruments under one name would double count.
    operation_duration: Option<Histogram<f64>>,
    execute_tool_duration: Histogram<f64>,
    invoke_agent_duration: Histogram<f64>,
    inference_input_tokens: Histogram<u64>,
    inference_output_tokens: Histogram<u64>,
    embeddings_input_tokens: Histogram<u64>,
    usage_input_tokens: Counter<u64>,
    usage_output_tokens: Counter<u64>,
    usage_cache_read_tokens: Counter<u64>,
    usage_cache_write_tokens: Counter<u64>,
    usage_reasoning_tokens: Counter<u64>,
}

impl LatestMetrics {
    fn new(meter: &Meter, generic_duration: bool) -> Self {
        Self {
            inference_duration: meter
                .f64_histogram("gen_ai.client.inference.duration")
                .with_unit("s")
                .with_description("GenAI client inference operation duration")
                .with_boundaries(SPEC_DURATION_BUCKETS.to_vec())
                .build(),
            embeddings_duration: meter
                .f64_histogram("gen_ai.client.embeddings.duration")
                .with_unit("s")
                .with_description("GenAI client embeddings operation duration")
                .with_boundaries(SPEC_DURATION_BUCKETS.to_vec())
                .build(),
            retrieval_duration: meter
                .f64_histogram("gen_ai.retrieval.duration")
                .with_unit("s")
                .with_description(
                    "The duration of a retrieval operation - an execution of a framework retrieval pipeline that returns documents relevant to a query.",
                )
                .with_boundaries(SPEC_DURATION_BUCKETS.to_vec())
                .build(),
            operation_duration: generic_duration.then(|| {
                meter
                    .f64_histogram("gen_ai.client.operation.duration")
                    .with_unit("s")
                    .with_description("GenAI operation duration")
                    .with_boundaries(SPEC_DURATION_BUCKETS.to_vec())
                    .build()
            }),
            execute_tool_duration: meter
                .f64_histogram("gen_ai.execute_tool.duration")
                .with_unit("s")
                .with_description("The duration of a single tool execution")
                .with_boundaries(SPEC_DURATION_BUCKETS.to_vec())
                .build(),
            invoke_agent_duration: meter
                .f64_histogram("gen_ai.invoke_agent.duration")
                .with_unit("s")
                .with_description(
                    "The end-to-end duration of a single in-process agent, workflow, or framework entrypoint invocation",
                )
                .with_boundaries(INVOKE_AGENT_BUCKETS.to_vec())
                .build(),
            inference_input_tokens: meter
                .u64_histogram("gen_ai.client.inference.operation.input_tokens")
                .with_unit("{token}")
                .with_description("The number of input tokens used per inference operation")
                .with_boundaries(TOKEN_BUCKETS.to_vec())
                .build(),
            inference_output_tokens: meter
                .u64_histogram("gen_ai.client.inference.operation.output_tokens")
                .with_unit("{token}")
                .with_description("The number of output tokens used per inference operation")
                .with_boundaries(TOKEN_BUCKETS.to_vec())
                .build(),
            embeddings_input_tokens: meter
                .u64_histogram("gen_ai.client.embeddings.operation.input_tokens")
                .with_unit("{token}")
                .with_description("The number of input tokens used per embeddings operation")
                .with_boundaries(TOKEN_BUCKETS.to_vec())
                .build(),
            usage_input_tokens: meter
                .u64_counter("gen_ai.client.inference.usage.input_tokens")
                .with_unit("{token}")
                .with_description("The number of input (prompt) tokens used, including cached tokens")
                .build(),
            usage_output_tokens: meter
                .u64_counter("gen_ai.client.inference.usage.output_tokens")
                .with_unit("{token}")
                .with_description("The number of output (completion) tokens used")
                .build(),
            usage_cache_read_tokens: meter
                .u64_counter("gen_ai.client.inference.usage.cache_read.input_tokens")
                .with_unit("{token}")
                .with_description("The number of input tokens served from a provider-managed cache")
                .build(),
            usage_cache_write_tokens: meter
                .u64_counter("gen_ai.client.inference.usage.cache_write.input_tokens")
                .with_unit("{token}")
                .with_description("The number of input tokens written to a provider-managed cache")
                .build(),
            usage_reasoning_tokens: meter
                .u64_counter("gen_ai.client.inference.usage.reasoning.output_tokens")
                .with_unit("{token}")
                .with_description(
                    "The number of output tokens used for reasoning (e.g. chain-of-thought, extended thinking)",
                )
                .build(),
        }
    }

    /// The duration histogram for an operation, or none. `invoke_agent` and
    /// `execute_tool` have dedicated metrics, recorded in `on_close`.
    /// `retrieval` has none here: it has its own metric,
    /// `gen_ai.retrieval.duration`, recorded in `on_close`.
    fn duration_for(&self, operation: &str) -> Option<&Histogram<f64>> {
        match operation {
            "invoke_agent" | "execute_tool" | "retrieval" => None,
            "chat" | "text_completion" | "generate_content" => Some(&self.inference_duration),
            "embeddings" => Some(&self.embeddings_duration),
            _ => self.operation_duration.as_ref(),
        }
    }

    /// The input and output token histograms for an operation. Only model
    /// calls have them; `embeddings` has no output histogram.
    fn tokens_for(&self, operation: &str) -> (Option<&Histogram<u64>>, Option<&Histogram<u64>>) {
        match operation {
            "chat" | "text_completion" | "generate_content" => (
                Some(&self.inference_input_tokens),
                Some(&self.inference_output_tokens),
            ),
            "embeddings" => (Some(&self.embeddings_input_tokens), None),
            _ => (None, None),
        }
    }
}

/// Records the GenAI duration and token metrics from Rig's spans, under the
/// names [`GenAiSemconv`] selects, plus the tool and model-request metrics.
///
/// Legacy: `gen_ai.client.operation.duration` for every GenAI span, and
/// `gen_ai.client.token.usage` for the model calls that report tokens (not
/// `invoke_agent` or `execute_tool`, whose totals repeat the model calls').
///
/// Latest: the names of [`LatestMetrics`]. Model calls record their tokens
/// per operation (0 when the provider reported none) and the usage counters
/// (positive counts only). Cached input and reasoning tokens are subsets of the
/// input and output counts, so they are not added to them.
///
/// Both modes: cached input and reasoning tokens also go to `rig.token.usage`,
/// by `rig.token.type`.
///
/// Also derives tool and model-request metrics from the same spans:
/// `execute_tool` spans give the tool counts, durations and errors, and
/// `chat` spans give the model requests. A `chat` span is one model request
/// attempt, not one completed turn: a turn the hooks reject and a retried
/// request each get their own span, and so are counted.
pub(crate) struct GenAiMetrics {
    legacy: Option<LegacyMetrics>,
    latest: Option<LatestMetrics>,
    extra_tokens: Histogram<u64>,
    tool_calls: Counter<u64>,
    tool_successes: Counter<u64>,
    tool_errors: Counter<u64>,
    tool_duration: Histogram<f64>,
    requests: Counter<u64>,
    request_duration: Histogram<f64>,
}

impl GenAiMetrics {
    pub(crate) fn new(meter: &Meter, semconv: GenAiSemconv) -> Self {
        Self {
            legacy: (semconv != GenAiSemconv::Latest).then(|| LegacyMetrics::new(meter)),
            latest: (semconv != GenAiSemconv::Legacy)
                .then(|| LatestMetrics::new(meter, semconv == GenAiSemconv::Latest)),
            extra_tokens: meter
                .u64_histogram("rig.token.usage")
                .with_unit("{token}")
                .with_description(
                    "Cached input and reasoning tokens, by rig.token.type. Subsets of the input and output tokens, not added to them",
                )
                .with_boundaries(TOKEN_BUCKETS.to_vec())
                .build(),
            tool_calls: meter
                .u64_counter("rig.tool.call_count")
                .with_unit("{call}")
                .with_description("Tool calls, one per execute_tool span")
                .build(),
            tool_successes: meter
                .u64_counter("rig.tool.success_count")
                .with_unit("{call}")
                .with_description("Tool calls that returned a result")
                .build(),
            tool_errors: meter
                .u64_counter("rig.tool.error_count")
                .with_unit("{call}")
                .with_description("Tool calls that failed")
                .build(),
            tool_duration: meter
                .f64_histogram("rig.tool.duration")
                .with_unit("s")
                .with_description("Tool call duration")
                .with_boundaries(DURATION_BUCKETS.to_vec())
                .build(),
            requests: meter
                .u64_counter("rig.model.request_count")
                .with_unit("{request}")
                .with_description("Model request attempts (chat spans) made by the agent")
                .build(),
            request_duration: meter
                .f64_histogram("rig.model.request_duration")
                .with_unit("s")
                .with_description("Duration of each model request attempt (chat span)")
                .with_boundaries(DURATION_BUCKETS.to_vec())
                .build(),
        }
    }
}

/// What a GenAI span says about itself, as its fields are recorded.
#[derive(Default)]
struct Operation {
    started: Option<Instant>,
    name: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    agent: Option<String>,
    tool: Option<String>,
    /// `gen_ai.tool.call.outcome` of an `execute_tool` span: `success`,
    /// `error`, `denied` or `skipped`.
    outcome: Option<String>,
    /// `gen_ai.tool.error.type` of a failed tool call. Rig records a tool's
    /// failure under this name, not `error.type`.
    tool_error: Option<String>,
    error: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_creation_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
}

impl Operation {
    fn set(&mut self, field: &str, value: String) {
        match field {
            "gen_ai.operation.name" => self.name = Some(value),
            "gen_ai.provider.name" => self.provider = Some(value),
            "gen_ai.request.model" => self.model = Some(value),
            "gen_ai.agent.name" => self.agent = Some(value),
            "gen_ai.tool.name" => self.tool = Some(value),
            "gen_ai.tool.call.outcome" => self.outcome = Some(value),
            "gen_ai.tool.error.type" => self.tool_error = Some(value),
            "error.type" => self.error = Some(value),
            "gen_ai.usage.input_tokens" => self.input_tokens = value.parse().ok(),
            "gen_ai.usage.output_tokens" => self.output_tokens = value.parse().ok(),
            "gen_ai.usage.cache_read.input_tokens" => self.cache_read_tokens = value.parse().ok(),
            "gen_ai.usage.cache_creation.input_tokens" => {
                self.cache_creation_tokens = value.parse().ok();
            }
            "gen_ai.usage.reasoning_tokens" => self.reasoning_tokens = value.parse().ok(),
            _ => {}
        }
    }

    fn attributes(&self) -> Vec<KeyValue> {
        let fields = [
            ("gen_ai.operation.name", &self.name),
            ("gen_ai.provider.name", &self.provider),
            ("gen_ai.request.model", &self.model),
            ("gen_ai.tool.name", &self.tool),
            ("error.type", &self.error),
        ];
        fields
            .into_iter()
            .filter_map(|(key, value)| {
                value
                    .as_ref()
                    .map(|value| KeyValue::new(key, value.clone()))
            })
            .collect()
    }
}

impl Visit for Operation {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.set(field.name(), value.to_owned());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.set(field.name(), value.to_string());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.set(field.name(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let text = format!("{value:?}");
        self.set(field.name(), text.trim_matches('"').to_owned());
    }
}

/// Whether a `gen_ai.operation.name` is a model call: the operations rig-core
/// emits for inference, embeddings and the other modalities. Token usage is
/// recorded only for these. `invoke_agent` and `execute_tool` spans are not
/// model calls.
fn is_model_call(name: &str) -> bool {
    matches!(
        name,
        "chat"
            | "text_completion"
            | "generate_content"
            | "embeddings"
            | "rerank"
            | "transcription"
            | "image_generation"
            | "audio_generation"
    )
}

/// The agent a span runs for: its own `gen_ai.agent.name`, or the nearest
/// enclosing span that has one (a tool call inherits its agent this way).
fn enclosing_agent<R>(span: &SpanRef<'_, R>) -> Option<String>
where
    R: for<'a> LookupSpan<'a>,
{
    span.scope().skip(1).find_map(|ancestor| {
        ancestor
            .extensions()
            .get::<Operation>()
            .and_then(|operation| operation.agent.clone())
    })
}

/// One finished GenAI span, as `on_close` reads it.
struct Finished<'a> {
    name: &'a str,
    operation: &'a Operation,
    elapsed: f64,
    /// The operation's own attributes: name, provider, model, tool and error
    /// type. Labels every duration and usage metric.
    attributes: Vec<KeyValue>,
    /// The agent label, which the agent, tool and model-request metrics add.
    labels: Vec<KeyValue>,
}

impl GenAiMetrics {
    /// The legacy names: the duration, and the token usage of model calls.
    fn record_legacy(legacy: &LegacyMetrics, finished: &Finished<'_>) {
        legacy
            .duration
            .record(finished.elapsed, &finished.attributes);
        // Token usage only from model calls. An `invoke_agent` span that Rig
        // creates carries the run's totals, which its chat spans already count.
        if is_model_call(finished.name) {
            for (kind, count) in [
                ("input", finished.operation.input_tokens),
                ("output", finished.operation.output_tokens),
            ] {
                if let Some(count) = count {
                    let mut attributes = finished.attributes.clone();
                    attributes.push(KeyValue::new("gen_ai.token.type", kind));
                    legacy.tokens.record(count, &attributes);
                }
            }
        }
    }

    /// The current names: the duration and the token histograms of the
    /// operation.
    fn record_latest(latest: &LatestMetrics, finished: &Finished<'_>) {
        if let Some(duration) = latest.duration_for(finished.name) {
            duration.record(finished.elapsed, &finished.attributes);
        }
        // The semconv asks for a 0 when the provider reported no usage,
        // failed operations included.
        let (input, output) = latest.tokens_for(finished.name);
        for (histogram, count) in [
            (input, finished.operation.input_tokens),
            (output, finished.operation.output_tokens),
        ] {
            if let Some(histogram) = histogram {
                histogram.record(count.unwrap_or(0), &finished.attributes);
            }
        }
        Self::record_latest_usage(latest, finished);
    }

    /// The current usage counters: positive contributions only.
    fn record_latest_usage(latest: &LatestMetrics, finished: &Finished<'_>) {
        let operation = finished.operation;
        // Rig does not know the modality of the tokens, so it reports
        // `unknown`. Cache counters are subsets of the input count and
        // reasoning of the output count; none is added to them. Reasoning has
        // no modality.
        if matches!(
            finished.name,
            "chat" | "text_completion" | "generate_content"
        ) {
            let mut usage = finished.attributes.clone();
            usage.push(KeyValue::new("gen_ai.token.modality", "unknown"));
            for (counter, count) in [
                (&latest.usage_input_tokens, operation.input_tokens),
                (&latest.usage_output_tokens, operation.output_tokens),
                (&latest.usage_cache_read_tokens, operation.cache_read_tokens),
                (
                    &latest.usage_cache_write_tokens,
                    operation.cache_creation_tokens,
                ),
            ] {
                if let Some(count) = count.filter(|count| *count > 0) {
                    counter.add(count, &usage);
                }
            }
            if let Some(count) = operation.reasoning_tokens.filter(|count| *count > 0) {
                latest
                    .usage_reasoning_tokens
                    .add(count, &finished.attributes);
            }
        }
    }

    /// An `invoke_agent` span: the agent run's duration.
    fn record_invoke_agent(latest: &LatestMetrics, finished: &Finished<'_>) {
        let mut run = finished.attributes.clone();
        run.extend(finished.labels.iter().cloned());
        latest.invoke_agent_duration.record(finished.elapsed, &run);
    }

    /// A `retrieval` span. The metric's attributes are the operation name and,
    /// on a failure, the error type: no agent or provider.
    fn record_retrieval(latest: &LatestMetrics, finished: &Finished<'_>) {
        let mut retrieval = vec![KeyValue::new("gen_ai.operation.name", "retrieval")];
        if let Some(error) = &finished.operation.error {
            retrieval.push(KeyValue::new("error.type", error.clone()));
        }
        latest
            .retrieval_duration
            .record(finished.elapsed, &retrieval);
    }

    /// An `execute_tool` span: the tool counts, the errors by type, and the
    /// durations.
    fn record_tool(&self, latest: Option<&LatestMetrics>, finished: &Finished<'_>) {
        let mut labels = finished.labels.clone();
        if let Some(tool) = &finished.operation.tool {
            labels.push(KeyValue::new("gen_ai.tool.name", tool.clone()));
        }
        self.tool_calls.add(1, &labels);
        let mut duration_labels = labels.clone();
        match finished.operation.outcome.as_deref() {
            Some("success") => self.tool_successes.add(1, &labels),
            Some("error") => {
                let kind = finished
                    .operation
                    .tool_error
                    .clone()
                    .unwrap_or_else(|| "error".to_owned());
                let mut failure = labels.clone();
                failure.push(KeyValue::new("error.type", kind.clone()));
                self.tool_errors.add(1, &failure);
                duration_labels.push(KeyValue::new("error.type", kind));
            }
            // Denied and skipped calls count as calls only.
            _ => {}
        }
        self.tool_duration
            .record(finished.elapsed, &duration_labels);
        if let Some(latest) = latest {
            latest
                .execute_tool_duration
                .record(finished.elapsed, &duration_labels);
        }
    }

    /// A `chat` span: one model request attempt (retries and hook-rejected
    /// turns included), with its cached and reasoning tokens.
    fn record_chat(&self, finished: &Finished<'_>) {
        // Cached input and reasoning tokens are subsets of the chat span's input
        // and output counts. They go under `rig.token.type`, not
        // `gen_ai.token.type`: the spec revision checked has no value for them on
        // `gen_ai.client.token.usage`. Only chat spans carry them, so an agent
        // span with the same totals does not record them twice.
        for (kind, count) in [
            ("cache_read", finished.operation.cache_read_tokens),
            ("cache_creation", finished.operation.cache_creation_tokens),
            ("reasoning", finished.operation.reasoning_tokens),
        ] {
            if let Some(count) = count {
                let mut attributes = finished.attributes.clone();
                attributes.push(KeyValue::new("rig.token.type", kind));
                self.extra_tokens.record(count, &attributes);
            }
        }
        self.requests.add(1, &finished.labels);
        self.request_duration
            .record(finished.elapsed, &finished.labels);
    }
}
impl<S> Layer<S> for GenAiMetrics
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut operation = Operation::default();
        attrs.record(&mut operation);
        if let Some(span) = ctx.span(id) {
            operation.started = Some(Instant::now());
            span.extensions_mut().insert(operation);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id)
            && let Some(operation) = span.extensions_mut().get_mut::<Operation>()
        {
            values.record(operation);
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        let Some(operation) = span.extensions_mut().remove::<Operation>() else {
            return;
        };
        // Only GenAI operations: the spans of the app around them have no
        // operation name.
        let (Some(name), Some(started)) = (&operation.name, operation.started) else {
            return;
        };
        let elapsed = started.elapsed().as_secs_f64();
        // The agent label: the span's own, or the nearest enclosing span's.
        let mut labels = Vec::new();
        if let Some(agent) = operation.agent.clone().or_else(|| enclosing_agent(&span)) {
            labels.push(KeyValue::new("gen_ai.agent.name", agent));
        }
        let finished = Finished {
            name,
            operation: &operation,
            elapsed,
            attributes: operation.attributes(),
            labels,
        };

        if let Some(legacy) = &self.legacy {
            Self::record_legacy(legacy, &finished);
        }
        if let Some(latest) = &self.latest {
            Self::record_latest(latest, &finished);
        }
        match finished.name {
            "invoke_agent" => {
                if let Some(latest) = &self.latest {
                    Self::record_invoke_agent(latest, &finished);
                }
            }
            "retrieval" => {
                if let Some(latest) = &self.latest {
                    Self::record_retrieval(latest, &finished);
                }
            }
            "execute_tool" => self.record_tool(self.latest.as_ref(), &finished),
            "chat" => self.record_chat(&finished),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GenAiSemconv, resolve_semconv, semconv_from_opt_in};

    // The env var is parsed through these pure functions, so these tests never
    // touch the process environment and cannot race other tests.

    #[test]
    fn opt_in_list_parsing() {
        let cases = [
            (None, GenAiSemconv::Legacy),
            (Some(""), GenAiSemconv::Legacy),
            (Some("   "), GenAiSemconv::Legacy),
            (Some("gen_ai_latest_experimental"), GenAiSemconv::Latest),
            (
                Some("gen_ai_latest_experimental/dup"),
                GenAiSemconv::Duplicate,
            ),
            (
                Some(" gen_ai_latest_experimental , http_stable"),
                GenAiSemconv::Latest,
            ),
            (
                Some("http_stable,gen_ai_latest_experimental/dup"),
                GenAiSemconv::Duplicate,
            ),
            (
                Some("gen_ai_latest_experimental,gen_ai_latest_experimental/dup"),
                GenAiSemconv::Duplicate,
            ),
            (Some("unknown_value"), GenAiSemconv::Legacy),
            (Some("GEN_AI_LATEST_EXPERIMENTAL"), GenAiSemconv::Legacy),
            (
                Some("gen_ai_latest_experimental/other"),
                GenAiSemconv::Legacy,
            ),
            (Some(","), GenAiSemconv::Legacy),
        ];
        for (value, expected) in cases {
            assert_eq!(semconv_from_opt_in(value), expected, "{value:?}");
        }
    }

    #[test]
    fn the_explicit_option_overrides_the_env_var() {
        assert_eq!(
            resolve_semconv(
                Some(GenAiSemconv::Legacy),
                Some("gen_ai_latest_experimental")
            ),
            GenAiSemconv::Legacy
        );
        assert_eq!(
            resolve_semconv(
                Some(GenAiSemconv::Latest),
                Some("gen_ai_latest_experimental/dup")
            ),
            GenAiSemconv::Latest
        );
        assert_eq!(
            resolve_semconv(None, Some("gen_ai_latest_experimental")),
            GenAiSemconv::Latest
        );
        assert_eq!(resolve_semconv(None, None), GenAiSemconv::Legacy);
    }
}
