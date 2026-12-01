# rig-agentcore-tools

Rig tools for AWS Bedrock AgentCore. An agent can run Python, JavaScript or TypeScript
in Code Interpreter without that code running on your host, and it can read and act on web
pages in the AgentCore cloud browser.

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
- **Session ended:** when AWS has ended the session (for example after its timeout),
  the model sees: "The sandbox session ended and its state is gone; call the tool again
  to start a new session." The next call starts a new session, and the old state is gone.
  AWS reports this as a `ValidationException` saying the session "is not active", not as
  a missing resource; both are handled the same way.
- **Output limit:** stdout and stderr are each cut to `max_output_chars` (20,000 by
  default). A cut output ends with a marker line and sets `truncated`.
- **Session timeout:** AWS takes whole seconds from 1 to 28,800 (8 hours). A fraction
  rounds up. Any other value is rejected before the session starts, with a message
  saying the range. The default is 900 seconds.
- **Builder:** `identifier`, `session_timeout`, `max_output_chars`, `name`, and
  `record_content` (off by default; puts code and output on the tracing spans).
  `CodeInterpreter::new(&SdkConfig)` takes an AWS configuration you load yourself.

## Browser

`Browser` runs web pages in an AgentCore cloud browser, and five tools let a model read
and act on them. The model sees only text: an accessibility snapshot of each page, with
refs such as `[ref=e18]` for the elements it can act on.

```rust
use rig_agent::AgentBuilder;
use rig_agentcore_tools::{Browser, BrowserBack, BrowserClick, BrowserNavigate, BrowserSnapshot, BrowserType};

async fn reader(model: rig_core::DynModel<rig_core::operation::Completion>)
    -> Result<(), Box<dyn std::error::Error>>
{
    let browser = Browser::from_env().await;
    let agent = AgentBuilder::new(model)
        .tool(BrowserNavigate::new(browser.clone()))
        .tool(BrowserSnapshot::new(browser.clone()))
        .tool(BrowserClick::new(browser.clone()))
        .tool(BrowserType::new(browser.clone()))
        .tool(BrowserBack::new(browser.clone()))
        .default_max_turns(8)
        .build();
    let response = agent.prompt("Open example.com and tell me the title.").await?;
    println!("{}", response.output());
    browser.close().await?;
    Ok(())
}
```

| Tool | Arguments | What it does |
|---|---|---|
| `browser_navigate` | `url` | Opens an http or https address. |
| `browser_snapshot` | none | Returns the current page with a fresh snapshot. |
| `browser_click` | `ref` | Clicks an element from the latest snapshot. |
| `browser_type` | `ref`, `text`, `submit` | Replaces a text field's value; `submit` presses Enter. |
| `browser_back` | none | Goes back one entry in the history. |

Every tool returns the same page state: `url`, `title`, `snapshot`, `truncated`,
`dialog` (the text of a JavaScript dialog the browser dismissed, if one opened) and a
notice that the page text is untrusted. Refs come from the latest snapshot only. A ref
that was not in it is refused with a message to take a new snapshot. A ref whose element
has gone from the page gives a "no longer on the page" message. The snapshot is cut at
`max_snapshot_chars` (20,000 by default) on a line boundary, and marked when it is cut.

- **Session:** the first action starts a session on the system browser `aws.browser.v1`
  in the region of the AWS configuration. Clones of one `Browser` share it. `close().await`
  stops it, and dropping the last clone stops it in the background when a Tokio runtime is
  running. AWS also ends it at its timeout.
- **Timeout:** `session_timeout` defaults to 900 seconds. AWS takes whole seconds from 1
  to 28,800, and the value is checked before any AWS call. AWS counts the timeout as a
  time-to-live: the session ends at that time even while in use. Calls after that get
  "The browser session ended", and the next action starts a new session.
- **Viewport:** 1280 by 800 by default. AWS takes a width from 800 to 1920 and a height from
  600 to 1080.
- **Builder:** `identifier`, `session_timeout`, `viewport`, `max_snapshot_chars`,
  `load_timeout` (15 seconds by default), `allow_hosts`, `deny_hosts`, `name`, and
  `record_content` (off by default). `Browser::new(&SdkConfig)` takes a configuration you
  load yourself.
- **Not in v1:** screenshots, `InvokeBrowser` (native dialogs and desktop actions), live
  view and human takeover, profiles that keep cookies, and downloads and uploads (denied).

### Security notes

- **Prompt injection.** Page text is untrusted. A page can tell the model to do something
  else. The tool descriptions and every page state say so, but that is a mitigation, not a
  guarantee. Limit what the agent can reach with `allow_hosts`, and do not give the browser
  tools to an agent that also holds sensitive tools without a human in the loop.
- **URL policy is not a hard boundary.** It refuses non-http(s) schemes, URLs with
  credentials, `localhost`, and IP-literal private, loopback, link-local, CGNAT and
  multicast addresses (including the instance metadata address). It checks the URL on
  navigate and again after each action, and sends a page outside the policy to
  `about:blank`. It does not filter the page's own redirects, scripts or subresource
  requests, and DNS names resolve inside AWS. For a hard boundary, use Chrome enterprise
  policies (`URLAllowlist` / `URLBlocklist`) on a custom browser, as described in
  [AWS's blog on controlling where agents browse](https://aws.amazon.com/blogs/machine-learning/control-where-your-ai-agents-can-browse-with-chrome-enterprise-policies-on-amazon-bedrock-agentcore/).
- **Isolation.** The browser runs in an AWS microVM, not on the host. Each session starts
  with no cookies or storage, and those end with the session. One `Browser` is one session,
  so share it only among the agents of one end user.
- **Logging.** The live-view and automation endpoints, the signed headers and the page
  content stay out of the logs. URLs, typed text and snapshots reach the tracing spans only
  with `record_content(true)`. Typed text can be a password.
- **Proxies.** `HTTPS_PROXY` is not honored. The automation WebSocket connects directly, so
  a host that reaches AWS only through a proxy cannot use the browser tools.

### Cost and permissions

A browser session is billed per second for CPU and peak memory, from start to termination,
and includes idle time, plus data transfer. A session left running keeps costing until it
stops, so call `close()` when a conversation ends. Check the
[AgentCore pricing page](https://aws.amazon.com/bedrock/agentcore/pricing/).

The minimal policy for the system browser is below. The resource is the system browser, and
`browser-custom/<id>` is for a custom browser, which this crate does not create:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": [
        "bedrock-agentcore:StartBrowserSession",
        "bedrock-agentcore:GetBrowserSession",
        "bedrock-agentcore:StopBrowserSession",
        "bedrock-agentcore:ConnectBrowserAutomationStream"
      ],
      "Resource": [
        "arn:aws:bedrock-agentcore:<region>:aws:browser/aws.browser.v1",
        "arn:aws:bedrock-agentcore:<region>:<account-id>:browser-custom/<id>"
      ]
    }
  ]
}
```

Remove the second resource if you use only the system browser. The AWS service
authorization reference names the resource types `browser` (system and `browser/*`) and
`browser-custom`. The live test also reads the session with `GetBrowserSession`.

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
      "Resource": [
        "arn:aws:bedrock-agentcore:<region>:aws:code-interpreter/aws.codeinterpreter.v1",
        "arn:aws:bedrock-agentcore:<region>:<account-id>:code-interpreter-custom/<id>"
      ]
    }
  ]
}
```

The first ARN is the system interpreter. Its account field is `aws`. The second is for a
custom interpreter you create; this crate never creates one. The resource types follow
the AWS service authorization reference for Amazon Bedrock AgentCore. Remove the second
line if you only use the system interpreter.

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
- **Network:** AWS does not report a network mode for the system interpreter, and this
  crate cannot set one. Observed on 2026-12-01 in us-east-1: from inside
  `aws.codeinterpreter.v1`, an HTTPS request to `https://example.com` and a DNS lookup of
  `example.com` both failed with "Name or service not known". That is one observation,
  not a documented guarantee. Do not rely on it for code that must never reach the
  network; check it again when you depend on it.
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
- The browser has an offline suite (a fake CDP WebSocket server and replayed AWS HTTP) and
  two live tests, `browser_navigates_clicks_goes_back_and_stops` and
  `browser_session_expiry_is_reported`, which use the same `RIG_AGENTCORE_LIVE=1` gate.
- `cargo run -p rig-agentcore-tools --example browser` runs an agent over the browser tools.
