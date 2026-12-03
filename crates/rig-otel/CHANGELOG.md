# Changelog

## 0.47.14 (2026-12-03)

- Internal: split the GenAI metrics close handler and the exporter setup into named steps; no API or behaviour change.

## 0.47.13 (2026-12-03)

- Added: `AGENTCORE_SESSION_HEADER`, the header AWS Bedrock AgentCore Runtime names the session in, and `continue_trace(span, headers, fallback_session)`, which makes a span continue the caller's trace in that session. The fallback session applies when the header is missing, empty or not text. Also added: `SetParentError`, the error `continue_trace` and `set_session` return.
- Added: `TelemetryBuilder::aws_cloudwatch_with(&aws_config::SdkConfig)` (feature `aws`), which exports to CloudWatch with an AWS config the process already has, so no second config is loaded. The config must set a region (else `AwsError::NoRegion`) and have a credentials provider (else `AwsError::NoCredentials`). The signature exposes `aws_config::SdkConfig` from aws-config 1.x. `aws_cloudwatch()` is unchanged.

## 0.47.12 (2026-12-02)

- Log failed exports from the CloudWatch exporters (`aws_cloudwatch()`), as the OTLP exporters already do: a warning naming the signal and endpoint, at most once a minute per exporter.
- Document the `aws` feature and `aws_cloudwatch()` in the README. Fix the README's bucket claim: `gen_ai.client.operation.duration` uses the legacy duration buckets by default and the semantic conventions' duration buckets under `GenAiSemconv::Latest`; the token histograms use the semantic conventions' token buckets in both modes.
- Record `gen_ai.retrieval.duration` for retrieval operations in the `Latest` and `Duplicate` modes, with the spec's advised buckets (semantic-conventions-genai revision `d253b87`, 2026-12-02). `Legacy` output is unchanged.

## 0.47.11 (2026-12-01)

- Add `TelemetryBuilder::metrics_semconv` and `GenAiSemconv` to opt in to the current GenAI metric names (`gen_ai.client.inference.duration` and the other renamed metrics, see the README's "Metric names and migration"), or to both names, with `OTEL_SEMCONV_STABILITY_OPT_IN`. The legacy names stay the default, and the legacy `gen_ai.client.operation.duration` and `gen_ai.client.token.usage` are deprecated.

## 0.47.10 (2026-12-01)

- No changes; released with the other crates.

## 0.47.9 (2026-12-01)

- No changes; released with the other crates.

## 0.47.8 (2026-11-30)

- Docs: the first example lists its dependencies (`rig-otel`, `tracing`, `tracing-opentelemetry`, `http`).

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
