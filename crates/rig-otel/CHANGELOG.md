# Changelog

## Unreleased

- Breaking: metric names, old to new. Migration: rename in dashboards and alerts.
  - `gen_ai.client.operation.duration` on `chat`, `text_completion`, `generate_content` -> `gen_ai.client.inference.duration`.
  - `gen_ai.client.operation.duration` on `embeddings` -> `gen_ai.client.embeddings.duration`.
  - `gen_ai.client.operation.duration` on `invoke_agent` -> `gen_ai.invoke_agent.duration` (one point per run).
  - `gen_ai.client.operation.duration` on `execute_tool` -> `gen_ai.execute_tool.duration` (one point per tool call).
  - `gen_ai.client.operation.duration` on `retrieval` -> removed (the semconv says not to report it there). It stays on `rerank`, `transcription`, `image_generation` and `audio_generation`.
  - `gen_ai.client.token.usage` with `gen_ai.token.type` `input`, on `chat`, `text_completion`, `generate_content` -> `gen_ai.client.inference.operation.input_tokens` (per-operation histogram) and `gen_ai.client.inference.usage.input_tokens` (counter, use this for totals).
  - `gen_ai.client.token.usage` with `gen_ai.token.type` `output`, on `chat`, `text_completion`, `generate_content` -> `gen_ai.client.inference.operation.output_tokens` and `gen_ai.client.inference.usage.output_tokens`.
  - `gen_ai.client.token.usage` with `gen_ai.token.type` `input`, on `embeddings` -> `gen_ai.client.embeddings.operation.input_tokens`.
  - `gen_ai.client.token.usage` with `gen_ai.token.type` `output`, on `embeddings` -> removed.
  - `gen_ai.client.token.usage` on `rerank`, `transcription`, `image_generation`, `audio_generation` -> removed; the semconv has no name for them yet.
  - `gen_ai.token.type` attribute -> removed. `gen_ai.token.modality` is added to the usage counters, with value `unknown` (Rig does not know the modality of the tokens).
- Breaking: the `gen_ai.*` duration histograms use the semconv's buckets. Generic and inference durations: `0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10, 30, 60` seconds (was 0.01 to 81.92 s, exponential). `gen_ai.invoke_agent.duration`: `0.1` to `86400` seconds. Migration: quantiles shift; re-baseline alerts. The `rig.*` duration metrics keep their buckets.
- Breaking: the token histograms record `0` for a model call whose provider reported no usage, failed calls included (the semconv's rule). Their counts rise for those calls. The usage counters record positive counts only.
- Migration for totals: sum `gen_ai.client.inference.usage.input_tokens` and `...output_tokens`, not the histograms. The histograms are per-operation distributions; do not sum them.
- Breaking: `rig.token.usage` is removed. Migration: `rig.token.usage` with `rig.token.type` `cache_read` -> `gen_ai.client.inference.usage.cache_read.input_tokens`; `cache_creation` -> `gen_ai.client.inference.usage.cache_write.input_tokens`; `reasoning` -> `gen_ai.client.inference.usage.reasoning.output_tokens`. The new counters are positive counts from `chat`, `text_completion` and `generate_content` spans. The cache counters carry `gen_ai.token.modality` `unknown`; the reasoning counter has no modality, as the semconv defines none. They are subsets of the input and output counters, not added to them.

## 0.47.7 (2026-11-29)

- No changes; released with the other crates.

## 0.47.6 (2026-11-28)

- Example `console`: `RIG_MODEL=opencode-go/<model>` (key in `OPENCODE_GO_API_KEY`) or `RIG_MODEL=<id>` (OpenRouter) runs it on a live model. Unset, it stays scripted and needs no key. The dev-dependency on rig-core enables `reqwest` and `rustls`; the library is unchanged.
- Fix: `gen_ai.client.token.usage` counted a run's tokens twice when the app did not wrap the run in `agent_span()`. Rig's own `invoke_agent` span carries the run's totals, and those were recorded next to the chat spans' (a run with 80 input tokens showed 160). Token usage is now recorded from model-call spans only. Totals without `agent_span` were doubled before: dashboards that summed the metric will now show the correct, halved totals. Runs with `agent_span` are unchanged.
- `rig.token.usage` records cached input, cache creation and reasoning tokens from `chat` spans, by `rig.token.type` (`cache_read`, `cache_creation`, `reasoning`). The spec revision checked ([gen-ai-token-metrics.md](https://github.com/open-telemetry/semantic-conventions-genai/blob/main/docs/gen-ai/gen-ai-token-metrics.md), `main`, 2026-11-28) has no `gen_ai.token.type` value for them, so they stay out of `gen_ai.client.token.usage`, which is unchanged.

## 0.47.5 (2026-11-28)

- No changes; released with the other crates.

## 0.47.4 (2026-11-27)

- `agent_span(name)`: the outer span of an agent run, named `invoke_agent <name>` with `gen_ai.operation.name` `invoke_agent` and `gen_ai.agent.name`. Rig adopts an enabled outer span as the run's span, so a bare `conversation` span exported no `invoke_agent` span. The README and the `console` example use it now, with `set_session`.
- An `OTEL_EXPORTER_OTLP_ENDPOINT` (or traces or metrics endpoint) value that is not an `http` or `https` URL with a host is reported as a warning at setup, naming the variable and the value. Setup still succeeds, as before.
- Failed exports are logged as warnings naming the signal and the endpoint, at most once a minute per exporter, with a count of the failures skipped. They reach stderr with `RUST_LOG` set. The README has a "No traces showing up?" list.
- The CloudWatch exporters (`aws_cloudwatch`) time out: 10 s per request by default, set by `OTEL_EXPORTER_OTLP_TRACES_TIMEOUT` / `OTEL_EXPORTER_OTLP_METRICS_TIMEOUT` or `OTEL_EXPORTER_OTLP_TIMEOUT` (milliseconds; zero is ignored), with a 5 s connect timeout. A hung endpoint no longer stalls the batch exporter or shutdown. If the HTTP client cannot be built, the cause is logged and `AwsError` reports the unit variant `HttpClient`.
- README snippets are compile-checked as doctests; the conversation example awaits the prompt inside an async block before `.instrument(span)`.
- New metrics read from the same spans: `rig.tool.call_count`, `rig.tool.success_count`, `rig.tool.error_count` and `rig.tool.duration` (from `execute_tool` spans), and `rig.model.request_count` and `rig.model.request_duration` (from `chat` spans, one per model request attempt). The existing GenAI metrics are unchanged. See the README's metrics table.

## 0.47.3 (2026-11-27)

- Example `console`: the README flow with a scripted model, printing spans, or sending them to an OTLP endpoint if one is set.

Versions follow Rig's: rig-otel 0.47.x works with Rig 0.47.

## 0.47.2 (2026-11-26)

- docs.rs documents every feature, each item marked with the feature it needs.

## 0.47.0 (2026-11-26)

First release.

- `init()` and `Telemetry::builder()`: Rig's spans over OTLP, GenAI duration and token
  metrics read from them, logs to stderr, scope `opentelemetry.instrumentation.rig`.
- `set_session`: `session.id` on every span of a conversation, carried as baggage.
- `inject` and `extract`: W3C trace context and baggage in HTTP headers.
- Feature `aws`: `TelemetryBuilder::aws_cloudwatch()` exports to Amazon CloudWatch's OTLP
  endpoints, signed with SigV4 from the standard AWS credential chain.
