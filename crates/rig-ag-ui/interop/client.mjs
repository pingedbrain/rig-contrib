// Drives rig-ag-ui's echo server with the official AG-UI TypeScript client.
// HttpAgent runs the protocol's own event verifier on every stream, so a
// run that breaks an ordering rule or sends a null optional fails here.
//
// Usage: node client.mjs <base-url> <bearer-token>
// The echo server answers its script in order, one step per model call:
// "pong", then a backend call to `weather` and "sunny", then a frontend call
// to `confirm` and "deployed". The cases below run in that order.

import { HttpAgent, verifyEvents } from "@ag-ui/client";
import { from } from "rxjs";

const [base, token] = process.argv.slice(2);
if (!base || !token) {
  console.error("usage: node client.mjs <base-url> <bearer-token>");
  process.exit(2);
}

const CONFIRM = {
  name: "confirm",
  description: "Ask the user to approve an action.",
  parameters: { type: "object", properties: { action: { type: "string" } } },
};

/** A fresh client for one thread, with the given token (or none). */
function client(threadId, bearer) {
  const headers = bearer ? { Authorization: `Bearer ${bearer}` } : {};
  return new HttpAgent({ url: `${base}/`, headers, threadId });
}

/** Collects every event type the run streamed, in order. */
function recorder() {
  const types = [];
  const events = [];
  return {
    types,
    events,
    subscriber: {
      onEvent: (params) => {
        const event = params.event ?? params;
        types.push(event.type);
        events.push(event);
      },
    },
  };
}

function check(condition, message) {
  if (!condition) {
    throw new Error(message);
  }
}

const cases = [];

cases.push(["text run", async () => {
  const agent = client("interop-text", token);
  agent.messages = [{ id: "u1", role: "user", content: "ping" }];
  const rec = recorder();
  await agent.runAgent({ runId: "run-text" }, rec.subscriber);
  const reply = agent.messages.find((m) => m.role === "assistant");
  check(reply && reply.content === "pong", `assistant reply was ${JSON.stringify(reply)}`);
  check(rec.types[0] === "RUN_STARTED", `first event ${rec.types[0]}`);
  check(rec.types.at(-1) === "RUN_FINISHED", `last event ${rec.types.at(-1)}`);
}]);

cases.push(["backend tool call and result", async () => {
  const agent = client("interop-backend", token);
  agent.messages = [{ id: "u2", role: "user", content: "weather in Lima?" }];
  const rec = recorder();
  await agent.runAgent({ runId: "run-backend" }, rec.subscriber);
  const call = agent.messages.find((m) => m.role === "assistant" && m.toolCalls?.length);
  check(call && call.toolCalls[0].function.name === "weather", `no weather call in ${JSON.stringify(agent.messages)}`);
  const result = agent.messages.find((m) => m.role === "tool");
  check(result && result.toolCallId === call.toolCalls[0].id, "the result answers the call");
  check(result.content === "sunny, 24 C", `result content ${result.content}`);
  const answer = agent.messages.filter((m) => m.role === "assistant" && m.content).at(-1);
  check(answer && answer.content === "sunny", `final answer ${JSON.stringify(answer)}`);
}]);

cases.push(["frontend tool round trip", async () => {
  const agent = client("interop-frontend", token);
  agent.messages = [{ id: "u3", role: "user", content: "deploy?" }];
  const first = recorder();
  await agent.runAgent({ runId: "run-front-1", tools: [CONFIRM] }, first.subscriber);
  check(!first.types.includes("TOOL_CALL_RESULT"), "the server never answers a frontend call");
  const finished = first.events.find((e) => e.type === "RUN_FINISHED");
  const pending = finished?.outcome?.pendingToolCallIds ?? [];
  check(pending.length === 1, `pending calls ${JSON.stringify(finished?.outcome)}`);
  const call = agent.messages.find((m) => m.role === "assistant" && m.toolCalls?.length);
  check(call?.toolCalls[0].id === pending[0], "the pending id is the streamed call");

  // The client runs the tool and answers it in the next run.
  agent.messages.push({ id: "t1", role: "tool", toolCallId: pending[0], content: "approved" });
  const second = recorder();
  await agent.runAgent({ runId: "run-front-2", tools: [CONFIRM] }, second.subscriber);
  const answer = agent.messages.filter((m) => m.role === "assistant" && m.content).at(-1);
  check(answer && answer.content === "deployed", `final answer ${JSON.stringify(answer)}`);
}]);

cases.push(["a call without the token fails", async () => {
  const agent = client("interop-auth", undefined);
  agent.messages = [{ id: "u4", role: "user", content: "ping" }];
  let refused = false;
  try {
    await agent.runAgent({ runId: "run-auth" }, recorder().subscriber);
  } catch (error) {
    refused = true;
    console.log(`  refused as expected: ${error.message}`);
  }
  check(refused, "the run without the token must fail");
}]);

/** Pushes events through the protocol verifier; resolves to what passes, rejects on a violation. */
function verify(events) {
  return new Promise((resolve, reject) => {
    const passed = [];
    from(events)
      .pipe(verifyEvents())
      .subscribe({ next: (event) => passed.push(event), error: reject, complete: () => resolve(passed) });
  });
}

cases.push(["cancelled outcome is accepted by the verifier", async () => {
  const started = { type: "RUN_STARTED", threadId: "t", runId: "r", protocolVersion: "1.0" };
  const cancelled = { type: "RUN_FINISHED", threadId: "t", runId: "r", outcome: { type: "cancelled" } };
  const passed = await verify([started, cancelled]);
  check(passed.length === 2, `the verifier passed ${passed.length} of 2 events`);
  // Control: the verifier is active, so an event after the end is refused.
  let refused = false;
  try {
    await verify([started, cancelled, { type: "TEXT_MESSAGE_START", messageId: "m", role: "assistant" }]);
  } catch (error) {
    refused = true;
  }
  check(refused, "an event after RUN_FINISHED must be refused by the verifier");
}]);

let failed = 0;
for (const [name, run] of cases) {
  try {
    await run();
    console.log(`ok: ${name}`);
  } catch (error) {
    failed += 1;
    console.error(`FAIL: ${name}: ${error.message}`);
  }
}
if (failed > 0) {
  process.exit(1);
}
console.log(`all ${cases.length} AG-UI client cases passed`);
