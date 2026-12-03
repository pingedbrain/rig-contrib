# Changelog

## 0.47.14 (2026-12-03)

- No changes; released with the other crates.

## 0.47.13 (2026-12-03)

- Internal: the AgentCore session header name comes from rig-otel. Nothing user-visible changes.

## 0.47.12 (2026-12-02)

- Fix: plain tools now honour client cancellation and `max_run_duration`, as agents already did. A cancelled or timed-out tool call frees its concurrency slot.
- Fix: `max_run_duration` accepts any `Duration`. A value too large to add to the clock means no deadline, instead of a panic on the first agent call.
- Changed: plain tools now get the `max_run_duration` ceiling, 600 s by default. A tool that runs longer is stopped; raise `max_run_duration` if tools are slow.
- Fix: the template matcher memoises failed states, so worst-case work is O(pieces × length²) rather than exponential in the variable count. Matches are unchanged.
- Fix: the bearer scheme is matched case-insensitively, and any ASCII whitespace may separate it from the token.
- Add `agent_presented`, `typed_agent_presented` and `binary_resource_presented`.
- Docs: `max_sessions` and `history_store` each replace the other; the last call wins.
- Docs: the first example's dependency list includes `rig-agent` and `rig-core`.

Versions follow Rig's: rig-mcp-server 0.47.x works with Rig 0.47.

## 0.47.11 (2026-12-01)

- No changes; released with the other crates.

## 0.47.10 (2026-12-01)

- No changes; released with the other crates.

## 0.47.9 (2026-12-01)

- Caching hints for MCP 2026-07-28 (SEP-2549): `tools/list`, `prompts/list`, `resources/list`, `resources/templates/list` and static `resources/read` results now set explicit `ttlMs` and `cacheScope` values, so clients can cache the catalog. Before, rmcp filled in `ttlMs: 0` and `private`, which is valid but never cached. Catalog results are `public` with a one-minute TTL, which `McpServer::list_ttl(Duration)` changes; they are `private` when a bearer token guards the endpoint, since a shared cache could then serve them to callers without the token. Template reads are `ttlMs: 0` and `private`, because a callback produces their text. Clients on 2025-11-25 get the same results without the fields.

## 0.47.8 (2026-11-30)

- Docs: the first example lists its dependencies (`rig-mcp-server`, `schemars`, `serde` with `derive`, `serde_json`).

## 0.47.7 (2026-11-29)

- No changes; released with the other crates.

## 0.47.6 (2026-11-28)

- `McpServer::resource_template(uri_template, name, description, mime_type, read)` and `resource_template_presented`, opt-in: RFC 6570 `{name}` templates, listed by `resources/templates/list` and read for matching URIs with percent-decoded variables. Malformed or repeated templates are refused at build; completion takes a template's text as the target.
- `McpServer::completer(f)`, opt-in: an async function that answers `completion/complete` for prompt arguments and resources. It advertises the `completions` capability only when set, caps values at 100, and refuses unknown prompts, arguments and resources with invalid params. New types `CompletionRequest` and `CompletionTarget`.
- `McpServer::ping_route()` (opt-in, off by default): the HTTP router also answers `GET /ping` with `{"status": "Healthy"}`, the health route AWS Bedrock AgentCore Runtime recommends for MCP servers. It takes no bearer token and no `Host` check; `/mcp` is unchanged.
- Titles and icons (MCP 2025-11-25) are opt-in: `McpServer::title()` and `icon()` (one icon per call) for the server, and `tool_presented`, `dynamic_tool_presented`, `resource_presented` and `prompt_presented` with a `Presentation` for each item. Unset fields stay out of the listings. Icon sources must be `http(s)` URLs or `data:` URIs (`BuildError::InvalidIcon`).

## 0.47.5 (2026-11-28)

- Docs: the settings table in the README lists `max_request_bytes` (4 MiB, HTTP 413, Streamable HTTP only).

## 0.47.4 (2026-11-27)

- Logs no longer print the Rig error text. A failed agent call, a failed typed call, and a failed session load or save log a short `kind` and a fixed reason, never the error text, because the text can carry provider output or prompt content. No public API or behavior changed.
- `McpServer::max_request_bytes(n)`, with `DEFAULT_MAX_REQUEST_BYTES` (4 MiB, the limit the
  MCP SDK already applied): an HTTP request body over the limit gets 413 Payload Too Large
  before it is parsed. The default is unchanged. Needs rmcp 3.12.

- Docs: doc alias `max_concurrent_tasks` on `McpServer::max_concurrent_calls`. The root README has a table of the settings across the crates. No names or behavior changed.
- Examples `typed_tool` and `mcp_echo_server` print one line on failure (`error: could not listen on
  127.0.0.1:3400: ...`, or the `PORT` value that is not a number) instead of Rust's `Debug` output.
- Docs: the front page shows serving over Streamable HTTP with a bearer token and how an HTTP client connects; the README shows the Claude Code HTTP command and where content recording is set.
- Agents that hit their turn limit now say how to raise it: the error result names `AgentBuilder::default_max_turns(n)`. Error variants and statuses are unchanged.
- `McpServer::resource`, `binary_resource` and `prompt` offer fixed resources and prompts
  (`resources/list`, `resources/read`, `prompts/list`, `prompts/get`). The server
  advertises those capabilities only when it has some; templates, subscriptions and
  list-changed notifications are not supported.
- `into_router` docs list the duplicate resource and prompt errors, not only duplicate tools.
- README snippets are compile-checked as doctests, so the examples cannot rot.

## 0.47.3 (2026-11-27)

- `examples/typed_tool`: a typed Rig tool (arguments derived from a struct, schema
  generated with `args_schema`) served over stdio or Streamable HTTP, with a test that
  checks the schema a client sees.

## 0.47.2 (2026-11-26)

- docs.rs documents every feature, each item marked with the feature it needs.

## 0.47.0 (2026-11-26)

First release.

- `McpServer`: Rig agents, typed agents and plain Rig tools as MCP tools, on the
  official MCP Rust SDK (rmcp 3.11).
- Agents keep sessions (in memory or any rig-memory store, windowed by token budget),
  stream their text as progress notifications, stop on cancellation, and answer with
  text, images and `{answer, session_id}`; typed agents with structured content
  matching their output schema.
- Rig tool annotations carried over (readOnlyHint, destructiveHint, ...).
- stdio, Streamable HTTP (bearer token, allowed hosts) and any rmcp transport.
- Limits on concurrent calls and run duration; `mcp.agent_call` tracing spans.
- `otel` feature: calls continue the client's trace (W3C trace context from the HTTP
  headers or the request's `_meta`), and agent calls' spans carry `session.id` (the
  AgentCore Runtime session header, else the call's `session_id`), through rig-otel.
- Two tools with one name are refused with `BuildError::DuplicateTool` when the
  server is served or turned into a router.
- Keyless interop suite against the official MCP Python SDK, in CI.
