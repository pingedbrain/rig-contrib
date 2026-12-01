# rig-agentcore-tools

Rig tools that run code in AWS Bedrock AgentCore Code Interpreter. An agent can run
Python, JavaScript or TypeScript without that code running on your host.

```rust
use rig_agent::AgentBuilder;
use rig_agentcore_tools::{CodeInterpreter, ExecuteCode};

async fn calculator(model: rig_core::DynModel<rig_core::operation::Completion>)
    -> Result<(), Box<dyn std::error::Error>>
{
    let interpreter = CodeInterpreter::from_env().await;
    let agent = AgentBuilder::new(model)
        .tool(ExecuteCode::new(interpreter.clone()))
        .default_max_turns(4)
        .build();
    let response = agent.prompt("Sum the primes below 100, using Python.").await?;
    println!("{}", response.output());
    interpreter.close().await?;
    Ok(())
}
```

## Tools

| Tool | Arguments | What it does |
|---|---|---|
| `ExecuteCode` (`execute_code`) | `language`: `python`, `javascript` or `typescript`; `code` | Runs the code in the session. |
| `ExecuteCommand` (`execute_command`) | `command` | Runs a shell command in the same session. |

Both return the same JSON: `stdout`, `stderr`, `exit_code` (when AWS reports one),
`is_error` (set when AWS flags the run or the exit code is not zero) and `truncated`.

- **Session:** the first call starts a session on the system interpreter
  `aws.codeinterpreter.v1`. Later calls on the same `CodeInterpreter` (and its clones)
  reuse it, so variables and files persist. `close().await` stops it. Dropping the last
  clone stops it in the background when a Tokio runtime is running. This is best effort:
  AWS also ends the session after its timeout (900 seconds by default).
- **Session ended:** if AWS ended the session, the call fails with
  `the code interpreter session has ended`. The next call starts a new session, and its
  state is gone.
- **Output limit:** stdout and stderr are each cut to `max_output_chars` (20,000 by
  default). A cut output ends with a marker line and sets `truncated`.
- **Builder:** `identifier`, `session_timeout`, `max_output_chars`, `name`, and
  `record_content` (off by default; puts code and output on the tracing spans).
  `CodeInterpreter::new(&SdkConfig)` takes an AWS configuration you load yourself.

## Permissions

The session calls need this minimal policy. The tool calls `StartCodeInterpreterSession`,
`InvokeCodeInterpreter` and `StopCodeInterpreterSession`. The live test also reads the
session with `GetCodeInterpreterSession`.

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": [
        "bedrock-agentcore:StartCodeInterpreterSession",
        "bedrock-agentcore:InvokeCodeInterpreter",
        "bedrock-agentcore:StopCodeInterpreterSession",
        "bedrock-agentcore:GetCodeInterpreterSession"
      ],
      "Resource": "*"
    }
  ]
}
```

Narrow `Resource` to the interpreter's ARN once you have confirmed it for your account.

## Cost and limits

AgentCore bills Code Interpreter usage. A session that is left running keeps costing
until it stops, so call `close()` when a conversation ends. Check the current prices on
the AWS pricing page. Your account may also have service quotas for
sessions.

## Security

- The model's code runs in AWS, in the interpreter's sandbox. It does not run on the host
  process. The tools never run code locally.
- Code, commands, and their output are sent to AWS and back. Do not send data that your
  policy forbids AWS to see.
- Network access depends on the interpreter's network mode. This crate does not set it.
  The system interpreter's mode is set by AWS. Check the AWS documentation for
  `aws.codeinterpreter.v1` before you rely on either network access or its absence.
- Errors sent to the model contain only a short description. The AWS error, with any
  request ids, is kept as the error's source for the host.
- Tracing spans hold the code length, never the code, unless `record_content(true)`.

## Testing

- `cargo test -p rig-agentcore-tools` runs the offline checks, with no AWS calls.
- The live test calls AWS and is skipped unless `RIG_AGENTCORE_LIVE=1`. It also carries
  `#[ignore]`. Run it with
  `RIG_AGENTCORE_LIVE=1 cargo test -p rig-agentcore-tools --all-features -- --ignored`.
  It runs one session on the system interpreter and stops it.
- `cargo run -p rig-agentcore-tools --example code_interpreter` runs an agent over the
  tool. It needs `RIG_MODEL` and AWS credentials; see the example's header.
