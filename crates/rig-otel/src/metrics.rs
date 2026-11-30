//! GenAI metrics read from Rig's spans: how long each model and tool call
//! took, the tokens it used, and the tool calls and model requests behind an
//! agent run.

use std::time::Instant;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram, Meter};
use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::{LookupSpan, SpanRef};

/// Bucket boundaries the GenAI semantic conventions advise for the duration
/// metrics (`gen_ai.client.inference.duration`, `gen_ai.client.embeddings.duration`,
/// `gen_ai.client.operation.duration`), in seconds.
const SPEC_DURATION_BUCKETS: [f64; 12] = [
    0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
];

/// Bucket boundaries the GenAI semantic conventions advise for
/// `gen_ai.invoke_agent.duration`, in seconds.
const INVOKE_AGENT_BUCKETS: [f64; 18] = [
    0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0, 7200.0,
    21600.0, 43200.0, 86400.0,
];

/// Exponential buckets for the `rig.*` duration metrics, which the
/// semantic conventions do not define.
const RIG_DURATION_BUCKETS: [f64; 14] = [
    0.01, 0.02, 0.04, 0.08, 0.16, 0.32, 0.64, 1.28, 2.56, 5.12, 10.24, 20.48, 40.96, 81.92,
];

/// Bucket boundaries the GenAI semantic conventions advise for the token
/// histograms (`gen_ai.client.inference.operation.*_tokens`,
/// `gen_ai.client.embeddings.operation.input_tokens`).
const TOKEN_BUCKETS: [f64; 14] = [
    1.0, 4.0, 16.0, 64.0, 256.0, 1024.0, 4096.0, 16384.0, 65536.0, 262144.0, 1048576.0, 4194304.0,
    16777216.0, 67108864.0,
];

/// Records the GenAI semconv duration and token metrics from Rig's spans.
///
/// Durations: `chat`, `text_completion` and `generate_content` go to
/// `gen_ai.client.inference.duration`, `embeddings` to
/// `gen_ai.client.embeddings.duration`, `execute_tool` to
/// `gen_ai.execute_tool.duration`, `invoke_agent` (Rig's in-process run) to
/// `gen_ai.invoke_agent.duration`, and other operations but `retrieval` to
/// `gen_ai.client.operation.duration`. The semconv says the generic metric
/// SHOULD NOT be used for `retrieval`, and for inference, embeddings, execute
/// tool and invoke agent operations.
///
/// Tokens: model calls only. `chat`, `text_completion` and `generate_content`
/// go to `gen_ai.client.inference.operation.{input,output}_tokens` (0 when the
/// provider reported none) and `gen_ai.client.inference.usage.{input,output}_tokens`
/// (positive counts only, `gen_ai.token.modality` `unknown`). `embeddings` goes
/// to `gen_ai.client.embeddings.operation.input_tokens`. An `invoke_agent`
/// span's totals repeat the model calls', so it records none. Cached input
/// (read and write) and reasoning tokens go to
/// `gen_ai.client.inference.usage.{cache_read,cache_write}.input_tokens` (with
/// `gen_ai.token.modality` `unknown`) and
/// `gen_ai.client.inference.usage.reasoning.output_tokens`, positive counts only.
///
/// Also derives tool and model-request metrics from the same spans:
/// `execute_tool` spans give the tool counts, durations and errors, and
/// `chat` spans give the model requests. A `chat` span is one model request
/// attempt, not one completed turn: a turn the hooks reject and a retried
/// request each get their own span, and so are counted.
pub(crate) struct GenAiMetrics {
    inference_duration: Histogram<f64>,
    embeddings_duration: Histogram<f64>,
    operation_duration: Histogram<f64>,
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
    tool_calls: Counter<u64>,
    tool_successes: Counter<u64>,
    tool_errors: Counter<u64>,
    tool_duration: Histogram<f64>,
    requests: Counter<u64>,
    request_duration: Histogram<f64>,
}

impl GenAiMetrics {
    pub(crate) fn new(meter: &Meter) -> Self {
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
            operation_duration: meter
                .f64_histogram("gen_ai.client.operation.duration")
                .with_unit("s")
                .with_description("GenAI operation duration")
                .with_boundaries(SPEC_DURATION_BUCKETS.to_vec())
                .build(),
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
                .with_boundaries(RIG_DURATION_BUCKETS.to_vec())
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
                .with_boundaries(RIG_DURATION_BUCKETS.to_vec())
                .build(),
        }
    }
}

impl GenAiMetrics {
    /// The generic or inference duration histogram for an operation, or none.
    /// `invoke_agent` and `execute_tool` have dedicated metrics, recorded in
    /// `on_close`. `retrieval` has none: the semconv says not to report the
    /// generic metric for it.
    fn duration_for(&self, operation: &str) -> Option<&Histogram<f64>> {
        match operation {
            "invoke_agent" | "execute_tool" | "retrieval" => None,
            "chat" | "text_completion" | "generate_content" => Some(&self.inference_duration),
            "embeddings" => Some(&self.embeddings_duration),
            _ => Some(&self.operation_duration),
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
        let attributes = operation.attributes();
        if let Some(duration) = self.duration_for(name) {
            duration.record(elapsed, &attributes);
        }
        // Token usage only from model calls. An `invoke_agent` span that Rig
        // creates carries the run's totals, which its chat spans already count.
        // The semconv asks for a 0 when the provider reported no usage, failed
        // operations included.
        let (input, output) = self.tokens_for(name);
        for (histogram, count) in [
            (input, operation.input_tokens),
            (output, operation.output_tokens),
        ] {
            if let Some(histogram) = histogram {
                histogram.record(count.unwrap_or(0), &attributes);
            }
        }
        // Usage counters: positive contributions only. Rig does not know the
        // modality of the tokens, so it reports `unknown`.
        // Cache counters are subsets of the input count and reasoning of the
        // output count; none is added to them. Reasoning has no modality.
        if matches!(
            name.as_str(),
            "chat" | "text_completion" | "generate_content"
        ) {
            let mut usage = attributes.clone();
            usage.push(KeyValue::new("gen_ai.token.modality", "unknown"));
            for (counter, count) in [
                (&self.usage_input_tokens, operation.input_tokens),
                (&self.usage_output_tokens, operation.output_tokens),
                (&self.usage_cache_read_tokens, operation.cache_read_tokens),
                (
                    &self.usage_cache_write_tokens,
                    operation.cache_creation_tokens,
                ),
            ] {
                if let Some(count) = count.filter(|count| *count > 0) {
                    counter.add(count, &usage);
                }
            }
            if let Some(count) = operation.reasoning_tokens.filter(|count| *count > 0) {
                self.usage_reasoning_tokens.add(count, &attributes);
            }
        }
        // Attributes: the agent, the tool, and the error type on a
        // failure. Only these; the rest of the span stays out of the metrics.
        let mut labels = Vec::new();
        if let Some(agent) = operation.agent.clone().or_else(|| enclosing_agent(&span)) {
            labels.push(KeyValue::new("gen_ai.agent.name", agent));
        }
        match name.as_str() {
            "invoke_agent" => {
                let mut run = attributes.clone();
                run.extend(labels.iter().cloned());
                self.invoke_agent_duration.record(elapsed, &run);
            }
            "execute_tool" => {
                if let Some(tool) = &operation.tool {
                    labels.push(KeyValue::new("gen_ai.tool.name", tool.clone()));
                }
                self.tool_calls.add(1, &labels);
                let mut duration_labels = labels.clone();
                match operation.outcome.as_deref() {
                    Some("success") => self.tool_successes.add(1, &labels),
                    Some("error") => {
                        let kind = operation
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
                self.tool_duration.record(elapsed, &duration_labels);
                self.execute_tool_duration.record(elapsed, &duration_labels);
            }
            // One `chat` span per model request attempt (retries and hook-rejected
            // turns included).
            "chat" => {
                self.requests.add(1, &labels);
                self.request_duration.record(elapsed, &labels);
            }
            _ => {}
        }
    }
}
