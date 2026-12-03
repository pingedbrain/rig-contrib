# rig-agentcore

Run a [Rig](https://github.com/0xPlaygrounds/rig) agent on
[AWS Bedrock AgentCore Runtime](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/runtime-http-protocol-contract.html).

AgentCore runs an agent as an ARM64 container serving its HTTP protocol contract on port
8080. `AgentCoreApp` serves it for a Rig agent:

| Path | What it does |
|---|---|
| `POST /invocations` | Takes `{"prompt": "..."}`. Answers `{"response": "...", "status": "success"}`, or server-sent events (`{"text"}` as the model writes, then `{"response"}`) when the caller accepts `text/event-stream`. |
| `GET /ping` | `{"status": "Healthy"}`, or `"HealthyBusy"` while work is open, with `time_of_last_update`. |
| `GET /ws` | WebSocket. Each text message takes the `/invocations` body, and the reply comes back as frames. See [WebSocket (/ws)](#websocket-ws). |

```rust
use rig_agent::Agent;
use rig_agentcore::AgentCoreApp;

async fn serve(agent: Agent) -> Result<(), Box<dyn std::error::Error>> {
    AgentCoreApp::new(agent)
        .record_content(true) // prompts and replies on the spans, for AgentCore Evaluations
        .serve()              // 0.0.0.0:$PORT, default 8080; stops on SIGTERM
        .await?;
    Ok(())
}
```

- **Sessions:** the `X-Amzn-Bedrock-AgentCore-Runtime-Session-Id` header names the
  conversation; each session's messages are kept and sent with its next invocation.
  By default they live in memory (at most 1000 sessions, oldest forgotten first).
  `history_store` keeps them in any [`rig-memory`](https://crates.io/crates/rig-memory)
  store (`DirStore` on disk, `rig-sqlite`, `rig-postgres`), so they survive a restart
  and several apps can share them. Any session id works: one of 1-128 of `[A-Za-z0-9_-]`
  names its log as it is, any other is hashed into a safe log name. A save that loses
  a race with another writer retries up to 10 times; if it still fails, the answer is
  returned, the failure is logged, and that turn is not persisted. A failed load is an
  error reported before the agent runs.
  Each invocation sends the newest messages that fit `history_window` (32k tokens by
  default, `rig_memory::recent::TokenBudget`), never splitting a tool call from its
  result. An empty window sends no history. In memory, messages beyond the window are
  forgotten when a run is saved. With `history_store`, the store keeps the whole
  conversation and the window only limits what is sent.

  ```rust
  use rig_agent::Agent;
  use rig_agentcore::AgentCoreApp;

  fn sessions(agent: Agent) -> Result<AgentCoreApp, rig_memory::SessionError> {
      Ok(AgentCoreApp::new(agent)
          .history_store(rig_memory::DirStore::open("/var/lib/agent/sessions")?)
          .history_window(rig_memory::recent::TokenBudget::new(16_000)))
  }
  ```

  `DirStore` needs rig-memory's `fs` feature: enable it in your own `Cargo.toml`
  (`rig-memory = { version = "0.47", features = ["fs"] }`).
- **Summaries:** `summarize_history(summarizer, keep_recent, trigger_messages)` makes a
  long session shorter. Once a session holds more than `trigger_messages` messages, an
  agent without tools (`summarizer`) summarizes all but the newest `keep_recent`, and that
  one summary becomes the session's first message. The cut never separates a tool call
  from its result. If the summary fails, a warning is logged, the session keeps its full
  history, and the invocation answers as usual. With `history_store`, the summary is written
  to the store in place of the messages it replaces. Rig-memory has no summarizing window
  (its compaction is a planning API the caller drives), so this option is built on its
  compaction helpers.

  Each summary attempt is traced as an `agentcore.summarize` span under the invocation span.
  It records the messages summarized and kept, the outcome (`summarized`, `skipped_changed`,
  `skipped_nothing_older` or `failed`), and the summarizer's token usage. The prompt and the
  summary text are recorded only with `record_content`. Success is also an info event, and a
  failure keeps its warning.

  ```rust
  use rig_agent::Agent;
  use rig_agentcore::AgentCoreApp;

  fn app(agent: Agent, summarizer: Agent) -> AgentCoreApp {
      AgentCoreApp::new(agent).summarize_history(summarizer, 20, 60)
  }
  ```
- **Traces:** each invocation runs in an `agentcore.invocation` span that continues the
  caller's trace (`traceparent`) and gives every span under it `session.id`, through
  [`rig-otel`](https://crates.io/crates/rig-otel). With rig-otel's `aws` feature exporting to CloudWatch, that
  is what AgentCore Observability and AgentCore Evaluations read. To see the spans of the
  `serve` example on your machine, set `OTEL_EXPORTER_OTLP_ENDPOINT` (for example
  `http://127.0.0.1:4318`) and run it against a collector.
- **Limits:** all opt-in. `max_concurrent_tasks` caps invocations running at once (past
  the cap, 429 before the agent runs; no cap by default, since AgentCore Runtime gives each
  session its own microVM). `max_run_duration` stops an invocation, summarizing included,
  after a time (504, or an `{"error"}` event when streaming, and its turn is not kept; no
  limit by default). `max_request_bytes` sets the body limit (default 2 MiB): 413 for `/invocations`, and a closed
  `/ws` connection after an error frame for a larger message.
  Outside AgentCore Runtime, a cap around 32 and a ten-minute run limit suit most agents.

  ```rust
  use std::time::Duration;

  use rig_agent::Agent;
  use rig_agentcore::AgentCoreApp;

  fn limited(agent: Agent) -> AgentCoreApp {
      AgentCoreApp::new(agent)
          .max_concurrent_tasks(32)
          .max_run_duration(Duration::from_secs(600))
          .max_request_bytes(256 * 1024)
  }
  ```
- **Background work:** `/ping` answers `HealthyBusy` while an invocation is running, and
  while work from `spawn_task` or a `track_task` guard is open. AgentCore Runtime keeps a
  session running while it reports `HealthyBusy`, so a background task outlives the
  invocation that started it. The status returns to `Healthy` when the work ends.

  ```rust
  use rig_agentcore::AgentCoreApp;

  fn start_background(app: &AgentCoreApp) {
      app.spawn_task(async {
          // Work that continues after the invocation has answered.
      });
  }
  ```
- **Content:** `record_content(true)` records prompts and replies on the GenAI spans.
  AgentCore Evaluations needs them to judge a session. They are off by default, as in Rig.
  The setting applies to every invocation and always overrides `AgentBuilder::record_content_telemetry`
  on the agent. Unset, the agent's setting is ignored when it is served through `AgentCoreApp`.
  Call `.record_content_from_agent()` on the app to let an unset app follow the agent's setting.
  Unlike `rig-ag-ui`, where the agent's setting is the only switch, the app's setting wins here.
  Whether an unset app follows the agent by default is open for 0.48 ([#98](https://github.com/pingedbrain/rig-contrib/issues/98)).
  The invocation span
  (`gen_ai.task.input`, `gen_ai.task.output`, `agentcore.invocation.*`) has no agent setting to
  follow, so it carries content only with `record_content(true)`.

## WebSocket (/ws)

`/ws` is the contract's WebSocket endpoint, served on the same port beside `/invocations`
and `/ping`. It needs no setting.

- Upgrade `GET /ws`. The session header (`X-Amzn-Bedrock-AgentCore-Runtime-Session-Id`)
  names the session. Without it, a message's `session_id` does, or the connection gets its own.
- Only JSON text messages are accepted: an object with a `prompt`, as the `/invocations` body
  is. The contract also lists plain text and binary "based on application requirement"; this
  crate does not read them, and such a message gets an error frame.
- Replies are frames: `{"text", "session_id", "message_type": "agent_text"}` as the model
  writes, then `{"response", "session_id", "message_type": "agent_response"}`. Errors are
  `{"error", "status": "error", "message_type": "error"}`.
- A connection has one run in flight. A message sent during a run gets a busy error frame.
  Pings are answered during a run.
- A message over `max_request_bytes` gets an error frame, and the connection closes.
- A `/ws` client that disconnects cancels the agent's run. A reply that has finished is still saved.
- A `/ws` run queues its events in memory without a limit by default: a client that stops reading
  while its TCP connection stays open does not stop the run, and the events pile up until the run
  ends or `max_run_duration` stops it. Set `event_buffer(n)` to opt in to a bounded queue (256
  events is `DEFAULT_EVENT_BUFFER`). With it, a client that reads slowly makes the run wait, so
  memory stays bounded. The run resumes as the client reads. A client that stops reading holds its
  run and its slot until it reads again, its socket errors, or the send timeout (`send_timeout`,
  60 s by default) or `max_run_duration` stops the run. When the run stops with the queue full, the
  client gets the text it has read and no terminal frame. The bounded queue is planned to become
  the default in 0.48 (see [#98](https://github.com/pingedbrain/rig-contrib/issues/98)).
- An `/invocations` stream is not paced by its client: its events queue in memory until the run
  ends or `max_run_duration` stops it. A stream that disconnects does not cancel its run, so the
  run finishes even with nobody reading. Changing the cancellation is tracked in
  [#98](https://github.com/pingedbrain/rig-contrib/issues/98).
- Open sockets are not capped and have no idle timeout. Bound the runs with
  `max_concurrent_tasks` and `max_run_duration`.

**Frame limits.** AgentCore Runtime limits a WebSocket
[frame to 64 KB](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/bedrock-agentcore-limits.html)
and a connection to
[250 frames per second](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/bedrock-agentcore-limits.html).
The [troubleshooting page](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/runtime-troubleshooting.html)
says the connection closes when these are exceeded. So:

- A prompt over 64 KB cannot be sent in one frame. `max_request_bytes` (2 MB by default) does
  not lift the AWS limit.
- Text deltas go out at most once per 10 ms, so a fast model stays under 100 text frames a
  second, well inside 250. Deltas are gathered, not dropped.
- A final reply over 64 KB gets an error frame instead of the answer. Its text was already
  streamed in `agent_text` frames, or use `/invocations` for it.

The AWS pages give no close codes or ping/pong rules for `/ws`; the WebSocket defaults apply.

## Verified on AWS

On 2026-11-26, an agent built with this crate ran on Amazon Bedrock AgentCore Runtime in
us-east-1:

- It was deployed as an ARM64 container image from Amazon ECR, with an execution role.
- A two-turn session kept its conversation across invocations.
- Its traces reached CloudWatch (`aws/spans`), with the session id on every span. The agent
  used `record_content(true)` and rig-otel's `aws` export.
- AgentCore Evaluations' built-in evaluators scored the sessions from those spans:
  GoalSuccessRate 1.0, Helpfulness 0.83 and Correctness 1.0 per turn.

That agent was a private application that used a calculator tool and a Bedrock model. The
steps below use the public `serve` example instead. They reproduce the deployment and
invocation. The example does not export traces, so step 6 adds that to your own agent.

Set these once. Replace the placeholders with your values:

```sh
export AWS_REGION=<region>
export ACCOUNT=<account>
export REPO=rig-agentcore-serve
export IMAGE=$ACCOUNT.dkr.ecr.$AWS_REGION.amazonaws.com/$REPO:latest
```

1. Build the ARM64 image from the repository root. Docker needs buildx. On an x86 host the
   build runs under emulation and is slow.

   ```sh
   docker buildx build --platform linux/arm64 \
     -f crates/rig-agentcore/deploy/Dockerfile -t $IMAGE --load .
   ```

2. Create an ECR repository and push the image:

   ```sh
   aws ecr create-repository --repository-name $REPO \
     --image-scanning-configuration scanOnPush=true --region $AWS_REGION
   aws ecr get-login-password --region $AWS_REGION | \
     docker login --username AWS --password-stdin $ACCOUNT.dkr.ecr.$AWS_REGION.amazonaws.com
   docker push $IMAGE
   ```

3. Create an execution role for the runtime. AWS documents the required permissions in
   [IAM permissions for AgentCore Runtime](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/runtime-permissions.html).
   Save the trust policy as `trust.json`:

   ```json
   {
     "Version": "2012-10-17",
     "Statement": [{
       "Effect": "Allow",
       "Principal": {"Service": "bedrock-agentcore.amazonaws.com"},
       "Action": "sts:AssumeRole",
       "Condition": {
         "StringEquals": {"aws:SourceAccount": "<account>"},
         "ArnLike": {"aws:SourceArn": "arn:aws:bedrock-agentcore:<region>:<account>:*"}
       }
     }]
   }
   ```

   Save this permissions policy as `execution.json`. It covers pulling the image, writing logs,
   and sending traces and metrics (the statements AWS lists for the runtime execution role).
   Add `bedrock:InvokeModel` and `bedrock:InvokeModelWithResponseStream` for your model
   only if your agent calls Bedrock:

   ```json
   {
     "Version": "2012-10-17",
     "Statement": [
       {"Effect": "Allow", "Action": ["ecr:BatchGetImage", "ecr:GetDownloadUrlForLayer"],
        "Resource": "arn:aws:ecr:<region>:<account>:repository/<repo>"},
       {"Effect": "Allow", "Action": "ecr:GetAuthorizationToken", "Resource": "*"},
       {"Effect": "Allow", "Action": ["logs:CreateLogGroup", "logs:DescribeLogStreams"],
        "Resource": "arn:aws:logs:<region>:<account>:log-group:/aws/bedrock-agentcore/runtimes/*"},
       {"Effect": "Allow", "Action": "logs:DescribeLogGroups",
        "Resource": "arn:aws:logs:<region>:<account>:log-group:*"},
       {"Effect": "Allow", "Action": ["logs:CreateLogStream", "logs:PutLogEvents"],
        "Resource": "arn:aws:logs:<region>:<account>:log-group:/aws/bedrock-agentcore/runtimes/*:log-stream:*"},
       {"Effect": "Allow",
        "Action": ["xray:PutTraceSegments", "xray:PutTelemetryRecords",
                   "xray:GetSamplingRules", "xray:GetSamplingTargets"],
        "Resource": "*"},
       {"Effect": "Allow", "Action": "cloudwatch:PutMetricData", "Resource": "*",
        "Condition": {"StringEquals": {"cloudwatch:namespace": "bedrock-agentcore"}}}
     ]
   }
   ```

   ```sh
   aws iam create-role --role-name <role-name> --assume-role-policy-document file://trust.json
   aws iam put-role-policy --role-name <role-name> --policy-name execution \
     --policy-document file://execution.json
   export ROLE_ARN=$(aws iam get-role --role-name <role-name> --query Role.Arn --output text)
   ```

4. Create the runtime with the AWS CLI. Its `help` output lists every option:
   `aws bedrock-agentcore-control create-agent-runtime help`. Or use the console, under
   Amazon Bedrock AgentCore. The developer guide is at
   <https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/>.

   ```sh
   aws bedrock-agentcore-control create-agent-runtime \
     --agent-runtime-name rig_agentcore_serve \
     --agent-runtime-artifact "{\"containerConfiguration\":{\"containerUri\":\"$IMAGE\"}}" \
     --role-arn $ROLE_ARN \
     --network-configuration networkMode=PUBLIC \
     --protocol-configuration serverProtocol=HTTP \
     --region $AWS_REGION
   ```

   The runtime starts in `CREATING`. Wait until `status` is `READY`, then note its ARN:

   ```sh
   aws bedrock-agentcore-control get-agent-runtime --agent-runtime-id <runtime-id> \
     --query '{status:status,arn:agentRuntimeArn}' --region $AWS_REGION
   ```

   The example serves `/ping` and `/invocations` on port 8080, as the
   [HTTP protocol contract](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/runtime-http-protocol-contract.html)
   requires.

5. Invoke the runtime. The session id must be at least 33 characters, and `uuidgen` gives 36.
   The output goes to `out.json`:

   Save the request body as `payload.json`:

   ```sh
   echo '{"prompt":"Hi, I am Ana."}' > payload.json
   ```

   ```sh
   aws bedrock-agentcore invoke-agent-runtime \
     --agent-runtime-arn <agent-runtime-arn> \
     --runtime-session-id "$(uuidgen)" \
     --content-type application/json --accept application/json \
     --payload fileb://payload.json \
     --region $AWS_REGION out.json
   cat out.json
   ```

   Send a second call with the same `--runtime-session-id` and a prompt such as
   `What is my name?`. The runtime's logs show that the second request carries the first
   turn's messages. Without `RIG_MODEL` (or `OPENROUTER_MODEL`) and its key in the runtime's
   environment, the example answers with a scripted model. Keep API keys out of plain
   environment variables: use AWS Secrets Manager.

6. Enable observability. Turn on CloudWatch Transaction Search once per account. AWS
   documents the steps in
   [Enable transaction search](https://docs.aws.amazon.com/AmazonCloudWatch/latest/monitoring/Enable-TransactionSearch.html).
   Create the resource policy from that page (`aws logs put-resource-policy`), then run:

   ```sh
   aws xray update-trace-segment-destination --destination CloudWatchLogs --region $AWS_REGION
   ```

   Then add traces to your agent. Serve it through `AgentCoreApp::new(agent).record_content(true)`,
   since the app's setting overrides the agent's `record_content_telemetry`. Call
   `rig_otel::Telemetry::builder().aws_cloudwatch().await`, and set
   `OTEL_RESOURCE_ATTRIBUTES=service.name=<name>,aws.log.group.names=/aws/bedrock-agentcore/runtimes/<runtime-id>-DEFAULT`
   on the runtime, as `rig-otel` documents. AgentCore Observability and Evaluations then read
   the spans.

7. Clean up when you are done:

   ```sh
   aws bedrock-agentcore-control delete-agent-runtime --agent-runtime-id <runtime-id> --region $AWS_REGION
   aws ecr delete-repository --repository-name $REPO --force --region $AWS_REGION
   aws iam delete-role-policy --role-name <role-name> --policy-name execution
   aws iam delete-role --role-name <role-name>
   ```

## Testing

`cargo test` serves the contract over real HTTP for agents on scripted models: ping (with
busy status while work is open), a
session keeping its conversation, sessions kept apart, streamed replies, a bad body,
the run and body limits, and an invocation continuing the caller's trace with the session on every span.
