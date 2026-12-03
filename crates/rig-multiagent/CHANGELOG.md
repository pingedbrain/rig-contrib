# Changelog

Versions follow Rig's: rig-multiagent 0.47.x works with Rig 0.47.

## 0.47.14 (2026-12-03)

- Internal: run_task split into steps; shared Graph/Swarm plumbing; no API or behaviour change.

## 0.47.13 (2026-12-03)

- No changes; released with the other crates.

## 0.47.12 (2026-12-02)

- Docs: the 0.47.0 entry says a checkpoint that cannot be written fails the run. That
  holds only for the save before a swarm turn or graph batch and for a failed load. A
  failed save after a node or swarm finish, the graph end save and a journal write are
  logged at `warn` and the run goes on. The 0.48 policy for other writes is open (#98).
  No behaviour changed.
- Docs: `SwarmBuilder::build` adds the handoff tool only with more than one agent, and
  `ask_human` when questions are allowed. It adds them to the agents passed in, in place.
  An agent reused in another swarm keeps the tools of the first, and a handoff tool
  stays offered in a later standalone run.
- Docs: a graph agent node whose journal cannot be loaded fails as a node failure, not a
  checkpoint failure; the other branches keep running.
- Docs: the README no longer says resuming after a restart is unsupported. A question
  waiting in memory is asked again by a resumed run.
- Tests: a run whose finished mark or graph end save fails still returns its answer; an
  agent reused across two swarms keeps the tools of the first, and a single-agent swarm
  keeps the handoff tool an earlier swarm added.

## 0.47.11 (2026-12-01)

- No changes; released with the other crates.

## 0.47.10 (2026-12-01)

- No changes; released with the other crates.

## 0.47.9 (2026-12-01)

- No changes; released with the other crates.

## 0.47.8 (2026-11-30)

- No changes; released with the other crates.

## 0.47.7 (2026-11-29)

- No changes; released with the other crates.

## 0.47.6 (2026-11-28)

- Tests: a corrupt checkpoint is refused on resume and never restarts the run.

## 0.47.5 (2026-11-28)

- Examples: `swarm_graph` prints only the failure kind (for example `agent_failed`) and exits 1 when a run fails. It no longer prints the Rig error text, which can carry provider output.

## 0.47.4 (2026-11-27)

- Logs no longer print checkpoint or node error text. A failed node or checkpoint write logs a short `kind` only, because the text can carry provider output or prompt content. No public API or behavior changed.
- Telemetry change: the `swarm.handoff` event no longer records `swarm.message`, the handoff text. It records `swarm.message_chars`, the text's length in characters. Dashboards or queries that read `swarm.message` must switch to `swarm.message_chars`.
- Examples: `swarm_graph` live replies are capped at 4096 tokens, not 1024, because reasoning tokens count toward the cap. `RIG_MAX_TOKENS` overrides it. The scripted run keeps 1024.
- Docs: doc aliases `node_timeout` on `SwarmBuilder::agent_timeout` and `agent_timeout` on `GraphBuilder::node_timeout`. The root README has a table of the settings across the crates. No names or behavior changed.
- README snippets are compile-checked as doctests, so the examples cannot rot.
- `RunState` implements `UnwindSafe` and `RefUnwindSafe`, so `GraphState` and `GraphRun` keep the auto traits they had in 0.47.3.
- Feature: request-scoped run state. `RunState` carries typed values (a user id, a database
  handle) into a graph run through `run_with_state`, `stream_with_state`, `run_as_with_state` and
  `stream_as_with_state`. Nodes made with `node_fn_with_state`, edge conditions and nested
  graphs read it. It is never sent to a model and not checkpointed: a resumed run is given it
  again. Existing `run`, `stream` and resume signatures are unchanged.

## 0.47.3 (2026-11-27)

- Fix: the agent a handoff reaches is now given what the agents before it wrote and read
  in their turns (text and tool results), not only the handoff message and context. Before,
  the next agent saw only that message, so the work a handed-back agent had done was lost
  to it. The prompt now says an agent that can complete the request should answer it, and
  hands off only when another agent must act. No API change; checkpoints from before still
  load. The forwarded work is cut to 4 KiB an entry and 32 KiB in all, oldest first.
- `examples/swarm_graph.rs`: `RIG_MODEL=opencode-go/<model>` runs the live snippets on OpenCode
  Go (`OPENCODE_GO_API_KEY`); live replies may use 1024 tokens; a failed swarm run prints its
  handoffs.
- `Swarm::detect_repetition` is documented and tested: two agents passing the work back
  and forth fail with `SwarmFailure::Repetitive` once the last window of turns went to
  fewer agents than the minimum. Still off by default; a run with no window is never
  stopped for repetition, and a forward chain (A, B, C) is not stopped.
- The handoff tool's description now asks the model to answer directly when it can, and
  not to hand back to the agent that just handed off unless it has new information.
  Prompt text only; the tool's name and parameters are unchanged.
- `examples/swarm_graph.rs`: the Swarm, streaming and Graph snippets, on scripted models
  with no key; `OPENROUTER_MODEL` (with `OPENROUTER_API_KEY`) runs them live.
- `Swarm::max_turns_per_agent(n)` and `Graph::max_turns_per_agent(n)`: the model calls one
  agent run may make, eight by default; zero fails the build with `BuildError::ZeroTurns`.
  An agent's own `default_max_turns` is kept when it is higher.
- Behavior change, no API break: with Rig's budget of one, a run that made a tool call
  other than a handoff ran the tool and then failed with `MaxTurns`. It now continues to
  its answer. A handoff or a direct answer takes one model call under either budget, so
  those runs make the same calls as before. Set `max_turns_per_agent(1)` to restore the
  old limit.

## 0.47.2 (2026-11-26)

- docs.rs documents every feature, each item marked with the feature it needs.

## 0.47.0 (2026-11-26)

First release.

- `Swarm`: named Rig agents that hand work to each other through a `handoff_to_agent`
  tool, with handoff messages and shared context, limits on handoffs and time, and
  repetition detection. A handoff ends the agent's turn.
- `Graph`: agents, swarms, graphs and async functions (`node_fn`) as nodes; edges with
  optional conditions; parallel batches; inputs built from dependencies; bounded
  cycles; failed branches pruned while the rest finish.
- `Swarm::stream` and `Graph::stream`: turns or nodes starting and finishing, the text
  agents write as they write it, handoffs, and the outcome last; nested swarms and graphs
  stream their text; dropping the stream stops the run.
- A person in the loop: `Question` events in streamed runs; `human(question)` graph
  nodes; `SwarmBuilder::allow_questions` and the `ask_human` tool; `NodeIo::ask` for
  custom nodes. Time waiting for an answer does not count against timeouts.
- Checkpoints in any rig-memory store (`checkpoints`): `run_as` / `stream_as` resume a
  run after a failure or a restart, keeping its progress, its pending questions and its
  counted time; `Resumed` events. Graphs save as each node finishes; every agent run
  keeps a journal of its tool results (and answers from people), replayed instead of
  run again; nested swarms and graphs resume inside their node. A checkpoint that cannot
  be read or written fails the run with a typed `CheckpointError`.
- `Node::run(input, io)` with `NodeIo` (text, questions, saving) replaces the separate
  streaming method.
- One prompt-cache key per conversation (swarm turn, agent node), stable across
  resumes, unless the agent sets its own.
- Token usage of every model call, stopped turns included; tracing spans per run and
  per turn or node.
