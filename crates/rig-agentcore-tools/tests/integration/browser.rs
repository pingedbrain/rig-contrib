//! Offline checks of the browser: replayed AWS HTTP for the session, and a
//! local fake CDP WebSocket server for the page. No AWS call is made.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_config::{BehaviorVersion, Region, SdkConfig};
use aws_credential_types::Credentials;
use aws_credential_types::provider::SharedCredentialsProvider;
use aws_smithy_http_client::test_util::{ReplayEvent, StaticReplayClient};
use aws_smithy_types::body::SdkBody;
use futures_util::{SinkExt, StreamExt};
use rig_agentcore_tools::{
    Browser, BrowserBack, BrowserClick, BrowserError, BrowserNavigate, BrowserSnapshot,
    BrowserType, PageState,
};
use rig_core::tool::Tool;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

/// One replayed AWS answer: status, error type header, body.
type Reply = (u16, Option<&'static str>, String);

fn ok(body: Value) -> Reply {
    (200, None, body.to_string())
}

fn start_reply(port: u16, session: &str) -> Reply {
    ok(json!({
        "browserIdentifier": "aws.browser.v1",
        "sessionId": session,
        "createdAt": "2026-12-01T00:00:00Z",
        "streams": {
            "automationStream": {
                "streamEndpoint": format!("ws://127.0.0.1:{port}/browser-streams/aws.browser.v1/sessions/{session}/automation"),
                "streamStatus": "ENABLED"
            },
            "liveViewStream": {"streamEndpoint": format!("https://127.0.0.1:{port}/live-view")}
        }
    }))
}

fn stop_reply() -> Reply {
    ok(
        json!({"browserIdentifier": "aws.browser.v1", "sessionId": "s-1", "lastUpdatedAt": "2026-12-01T00:00:00Z"}),
    )
}

fn status_reply(status: &str) -> Reply {
    ok(json!({
        "browserIdentifier": "aws.browser.v1",
        "sessionId": "s-1",
        "createdAt": "2026-12-01T00:00:00Z",
        "lastUpdatedAt": "2026-12-01T00:00:00Z",
        "sessionTimeoutSeconds": 300,
        "status": status,
        "viewPort": {"width": 1280, "height": 800},
        "streams": {
            "automationStream": {"streamEndpoint": "wss://bedrock-agentcore.us-east-1.amazonaws.com/x", "streamStatus": "ENABLED"},
            "liveViewStream": {"streamEndpoint": "https://bedrock-agentcore.us-east-1.amazonaws.com/x"}
        }
    }))
}

/// A browser whose AWS calls are answered by `replies`, in order, with no retries.
fn browser(replies: Vec<Reply>) -> Browser {
    browser_with_replay(replies).0
}

/// Like [`browser`], and also returns the replay client, to read the requests it got.
fn browser_with_replay(replies: Vec<Reply>) -> (Browser, StaticReplayClient) {
    let events = replies
        .into_iter()
        .map(|(status, error_type, body)| {
            let mut response = http::Response::builder().status(status);
            if let Some(error_type) = error_type {
                response = response.header("x-amzn-errortype", error_type);
            }
            let response = response.body(SdkBody::from(body)).expect("response");
            let request = http::Request::builder()
                .uri("https://bedrock-agentcore.us-east-1.amazonaws.com/")
                .body(SdkBody::empty())
                .expect("request");
            ReplayEvent::new(request, response)
        })
        .collect();
    let replay = StaticReplayClient::new(events);
    let config = SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
            "AKIDTEST",
            "test-secret",
            None,
            None,
            "test",
        )))
        .http_client(replay.clone())
        .retry_config(aws_config::retry::RetryConfig::disabled())
        .build();
    (Browser::new(&config), replay)
}

/// What the fake browser received.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    params: Value,
    session: String,
}

/// The fake page: one tab, a URL, a history and a few fixture pages.
#[derive(Default)]
struct State {
    url: String,
    entries: Vec<(i64, String, String)>,
    index: usize,
    value: String,
    clicks: Vec<(f64, f64)>,
    log: Vec<Seen>,
    authorization: Vec<String>,
    close_on_next_snapshot: bool,
    /// Drops new WebSocket connections before the handshake, as if the browser refused them.
    refuse_connections: bool,
}

type Shared = Arc<Mutex<State>>;

/// What the fake sends back for one request.
struct Answer {
    events: Vec<Value>,
    result: Result<Value, String>,
    close: bool,
}

impl Answer {
    fn ok(result: Value) -> Self {
        Self {
            events: vec![],
            result: Ok(result),
            close: false,
        }
    }
    fn err(message: &str) -> Self {
        Self {
            events: vec![],
            result: Err(message.into()),
            close: false,
        }
    }
}

fn load_events() -> Vec<Value> {
    vec![
        json!({"method": "Page.frameStartedLoading", "params": {}, "sessionId": "S1"}),
        json!({"method": "Page.loadEventFired", "params": {"timestamp": 1.0}, "sessionId": "S1"}),
    ]
}

fn title_of(url: &str) -> &'static str {
    match url {
        "https://example.com/" => "Example Domain",
        "https://example.com/more" => "More",
        "https://example.com/lab" => "Lab",
        _ => "Thanks",
    }
}

/// Fixture accessibility trees. Refs: 18 is a link on `/`; 31, 32 and 60 are on
/// `/lab`; 99 is a stale node (its DOM calls fail); 77 has no box.
fn tree(url: &str, value: &str) -> Value {
    let node = |id: &str, role: &str, name: &str, backend: Option<i64>, children: Vec<&str>| {
        let mut node = json!({"nodeId": id, "role": {"value": role}, "name": {"value": name}, "childIds": children});
        if let Some(backend) = backend {
            node["backendDOMNodeId"] = json!(backend);
        }
        node
    };
    let nodes = match url {
        "https://example.com/" => vec![
            node("1", "RootWebArea", "Example Domain", None, vec!["2", "3"]),
            node("2", "heading", "Example Domain", None, vec![]),
            node("3", "link", "More information", Some(18), vec![]),
        ],
        "https://example.com/lab" => vec![
            node(
                "1",
                "RootWebArea",
                "Lab",
                None,
                vec!["2", "3", "4", "5", "6"],
            ),
            node("2", "link", "Stale", Some(99), vec![]),
            node("3", "button", "Hidden", Some(77), vec![]),
            {
                let mut field = node("4", "textbox", "Name", Some(31), vec![]);
                if !value.is_empty() {
                    field["properties"] =
                        json!([{"name": "value", "value": {"type": "string", "value": value}}]);
                }
                field
            },
            node("5", "button", "Dialog", Some(32), vec![]),
            node("6", "link", "Open tab", Some(60), vec![]),
        ],
        _ => vec![
            node("1", "RootWebArea", title_of(url), None, vec!["2"]),
            node("2", "heading", title_of(url), None, vec![]),
        ],
    };
    json!({"nodes": nodes})
}

/// The box of a ref, in CSS pixels: x0, y0, x1, y1. Refs without a box return `None`.
fn rect(id: i64) -> Option<(f64, f64, f64, f64)> {
    match id {
        18 => Some((10.0, 10.0, 50.0, 30.0)),
        31 => Some((10.0, 110.0, 110.0, 130.0)),
        32 => Some((10.0, 140.0, 60.0, 160.0)),
        60 => Some((10.0, 170.0, 60.0, 190.0)),
        _ => None,
    }
}

fn answer(state: &mut State, method: &str, params: &Value) -> Answer {
    let node_id = params["backendNodeId"].as_i64().unwrap_or(-1);
    match method {
        "Target.setDiscoverTargets"
        | "Browser.setDownloadBehavior"
        | "Page.enable"
        | "DOM.enable"
        | "Accessibility.enable"
        | "Runtime.enable"
        | "Page.handleJavaScriptDialog" => Answer::ok(json!({})),
        "Target.getTargets" => Answer::ok(
            json!({"targetInfos": [{"targetId": "T1", "type": "page", "url": "chrome://newtab/"}]}),
        ),
        "Target.attachToTarget" => {
            let session = if params["targetId"] == "T2" {
                "S2"
            } else {
                "S1"
            };
            Answer::ok(json!({"sessionId": session}))
        }
        "Page.navigate" => {
            let url = params["url"].as_str().unwrap_or("").to_owned();
            if url.ends_with("/unreachable") {
                return Answer::ok(
                    json!({"frameId": "F", "errorText": "net::ERR_NAME_NOT_RESOLVED"}),
                );
            }
            navigate(state, &url);
            let mut answer = Answer::ok(json!({"frameId": "F"}));
            answer.events = vec![
                json!({"method": "Page.loadEventFired", "params": {"timestamp": 1.0}, "sessionId": "S1"}),
            ];
            answer
        }
        "Page.getNavigationHistory" => {
            let entries: Vec<Value> = state
                .entries
                .iter()
                .map(|(id, url, title)| json!({"id": id, "url": url, "title": title}))
                .collect();
            Answer::ok(json!({"currentIndex": state.index, "entries": entries}))
        }
        "Page.navigateToHistoryEntry" => {
            let wanted = params["entryId"].as_i64().unwrap_or(-1);
            match state.entries.iter().position(|(id, _, _)| *id == wanted) {
                Some(position) => {
                    state.index = position;
                    state.url = state.entries[position].1.clone();
                    Answer::ok(json!({}))
                }
                None => Answer::err("No entry with given id"),
            }
        }
        "Accessibility.getFullAXTree" => {
            if state.close_on_next_snapshot {
                state.close_on_next_snapshot = false;
                let mut answer = Answer::err("closed");
                answer.close = true;
                return answer;
            }
            Answer::ok(tree(&state.url, &state.value))
        }
        "DOM.resolveNode" if node_id == 99 => Answer::err("No node with given id found"),
        "DOM.resolveNode" => {
            Answer::ok(json!({"object": {"type": "object", "objectId": format!("obj-{node_id}")}}))
        }
        "DOM.focus" | "DOM.scrollIntoViewIfNeeded" if node_id == 99 => {
            Answer::err("No node with given id found")
        }
        "DOM.focus" | "DOM.scrollIntoViewIfNeeded" => Answer::ok(json!({})),
        "DOM.getContentQuads" if node_id == 99 => Answer::err("No node with given id found"),
        "DOM.getContentQuads" => match rect(node_id) {
            Some((x0, y0, x1, y1)) => {
                Answer::ok(json!({"quads": [[x0, y0, x1, y0, x1, y1, x0, y1]]}))
            }
            None => Answer::ok(json!({"quads": []})),
        },
        "Runtime.callFunctionOn" => Answer::ok(json!({"result": {"type": "undefined"}})),
        "Input.insertText" => {
            state.value = params["text"].as_str().unwrap_or("").to_owned();
            Answer::ok(json!({}))
        }
        "Input.dispatchKeyEvent" => {
            if params["type"] == "keyDown"
                && params["key"] == "Enter"
                && state.url.ends_with("/lab")
            {
                navigate(state, "https://example.com/done");
                let mut answer = Answer::ok(json!({}));
                answer.events = load_events();
                return answer;
            }
            Answer::ok(json!({}))
        }
        "Input.dispatchMouseEvent" => {
            let x = params["x"].as_f64().unwrap_or(0.0);
            let y = params["y"].as_f64().unwrap_or(0.0);
            if params["type"] == "mousePressed" {
                state.clicks.push((x, y));
            }
            let mut answer = Answer::ok(json!({}));
            if params["type"] != "mouseReleased" {
                return answer;
            }
            let hit = [18, 31, 32, 60].into_iter().find(|id| {
                rect(*id).is_some_and(|(x0, y0, x1, y1)| x >= x0 && x <= x1 && y >= y0 && y <= y1)
            });
            match hit {
                Some(18) => {
                    navigate(state, "https://example.com/more");
                    answer.events = load_events();
                }
                Some(32) => {
                    answer.events = vec![json!({
                        "method": "Page.javascriptDialogOpening",
                        "params": {"message": "Delete it?", "type": "confirm", "url": state.url},
                        "sessionId": "S1"
                    })];
                }
                Some(60) => {
                    answer.events = vec![json!({
                        "method": "Target.targetCreated",
                        "params": {"targetInfo": {"targetId": "T2", "type": "page", "openerId": "T1", "url": "about:blank"}}
                    })];
                }
                _ => {}
            }
            answer
        }
        other => Answer::err(&format!("the fake browser does not handle {other}")),
    }
}

fn navigate(state: &mut State, url: &str) {
    state.url = url.to_owned();
    state.value.clear();
    let next = state.index + 1;
    state.entries.truncate(next);
    let id = i64::try_from(state.entries.len() + 1).unwrap_or(0);
    state
        .entries
        .push((id, url.to_owned(), title_of(url).to_owned()));
    state.index = state.entries.len() - 1;
}

/// Starts the fake browser on a local port. Returns the port and its state.
async fn fake_browser(start_url: &str) -> (u16, Shared) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let state: Shared = Arc::new(Mutex::new(State {
        url: start_url.into(),
        entries: vec![(1, start_url.into(), title_of(start_url).into())],
        ..State::default()
    }));
    let shared = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let refuse = shared
                .lock()
                .map(|state| state.refuse_connections)
                .unwrap_or(false);
            if refuse {
                drop(stream);
                continue;
            }
            let auth = shared.clone();
            let accepted =
                accept_hdr_async(stream, move |request: &Request, response: Response| {
                    if let Some(value) = request
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        && let Ok(mut state) = auth.lock()
                    {
                        state.authorization.push(value.to_owned());
                    }
                    Ok(response)
                })
                .await;
            let Ok(mut socket) = accepted else {
                continue;
            };
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let request: Value = serde_json::from_str(text.as_str()).expect("json request");
                let method = request["method"].as_str().unwrap_or("").to_owned();
                let session = request["sessionId"].as_str().unwrap_or("").to_owned();
                let params = request["params"].clone();
                let (reply, close) = {
                    let mut state = shared.lock().expect("state");
                    state.log.push(Seen {
                        method: method.clone(),
                        params: params.clone(),
                        session: session.clone(),
                    });
                    let answer = answer(&mut state, &method, &params);
                    let reply = match &answer.result {
                        Ok(result) => json!({"id": request["id"], "result": result}),
                        Err(message) => {
                            json!({"id": request["id"], "error": {"code": -32000, "message": message}})
                        }
                    };
                    (
                        std::iter::once(None)
                            .chain(answer.events.into_iter().map(Some))
                            .chain(std::iter::once(Some(reply)))
                            .collect::<Vec<_>>(),
                        answer.close,
                    )
                };
                if close {
                    break;
                }
                for frame in reply.into_iter().flatten() {
                    if socket
                        .send(Message::Text(frame.to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    (port, state)
}

fn seen(state: &Shared) -> Vec<Seen> {
    state.lock().expect("state").log.clone()
}

fn methods(state: &Shared) -> Vec<String> {
    seen(state).into_iter().map(|s| s.method).collect()
}

#[test]
fn tools_name_the_five_actions_and_their_arguments() {
    let browser = browser(vec![]);
    let cases: Vec<(&str, String)> = vec![
        (
            <BrowserNavigate as Tool>::NAME,
            BrowserNavigate::new(browser.clone())
                .parameters()
                .to_string(),
        ),
        (
            <BrowserSnapshot as Tool>::NAME,
            BrowserSnapshot::new(browser.clone())
                .parameters()
                .to_string(),
        ),
        (
            <BrowserClick as Tool>::NAME,
            BrowserClick::new(browser.clone()).parameters().to_string(),
        ),
        (
            <BrowserType as Tool>::NAME,
            BrowserType::new(browser.clone()).parameters().to_string(),
        ),
        (
            <BrowserBack as Tool>::NAME,
            BrowserBack::new(browser.clone()).parameters().to_string(),
        ),
    ];
    let names: Vec<&str> = cases.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "browser_navigate",
            "browser_snapshot",
            "browser_click",
            "browser_type",
            "browser_back"
        ]
    );
    assert!(cases[0].1.contains("\"url\""));
    assert!(cases[2].1.contains("\"ref\""));
    assert!(cases[3].1.contains("\"submit\"") && cases[3].1.contains("\"text\""));
    let required = &cases[3].1;
    assert!(
        !required.contains("\"required\":[\"ref\",\"text\",\"submit\"]"),
        "submit is optional"
    );
}

#[tokio::test]
async fn bad_timeouts_viewports_and_urls_fail_before_any_aws_call() {
    let tiny = browser(vec![]).viewport(700, 700);
    assert!(matches!(tiny.snapshot().await, Err(BrowserError::Viewport)));
    let long = browser(vec![]).session_timeout(Duration::from_secs(28_801));
    assert!(matches!(
        long.snapshot().await,
        Err(BrowserError::Timeout(28_801))
    ));
    let policy = browser(vec![]);
    for url in [
        "file:///etc/passwd",
        "http://169.254.169.254/latest/meta-data/",
        "https://user:pw@example.com/",
    ] {
        assert!(
            matches!(
                policy.navigate(url).await,
                Err(BrowserError::UrlNotAllowed(_))
            ),
            "{url}"
        );
    }
    let limited = browser(vec![]).deny_hosts(["example.com"]);
    assert!(matches!(
        limited.navigate("https://example.com/").await,
        Err(BrowserError::UrlNotAllowed(_))
    ));
    // Closing with no session is a no-op, with no AWS call.
    policy.close().await.expect("close without a session");
}

#[tokio::test]
async fn navigate_snapshot_click_back_and_close_round_trip() {
    let (port, state) = fake_browser("https://example.com/").await;
    let browser = browser(vec![start_reply(port, "sess-7"), stop_reply()]);

    let first = browser
        .navigate("https://example.com/")
        .await
        .expect("navigate");
    assert_eq!(first.url, "https://example.com/");
    assert_eq!(first.title, "Example Domain");
    assert!(
        !format!("{first:?}").contains("Example Domain"),
        "page content leaked into Debug"
    );
    assert!(
        first
            .snapshot
            .contains("- link \"More information\" [ref=e18]"),
        "{}",
        first.snapshot
    );
    assert!(first.dialog.is_none());
    assert!(first.notice.starts_with("Untrusted web content"));
    assert!(!first.truncated);

    let debug = format!("{browser:?}");
    assert!(
        !debug.contains("sess-7") && !debug.contains("automation"),
        "debug leaks: {debug}"
    );

    let clicked = browser.click("e18").await.expect("click");
    assert_eq!(clicked.url, "https://example.com/more");
    assert_eq!(clicked.title, "More");
    assert_eq!(
        seen(&state)
            .iter()
            .find(|s| s.method == "Input.dispatchMouseEvent")
            .map(|s| s.params["x"].clone()),
        Some(json!(30.0))
    );

    let back = browser.back().await.expect("back");
    assert_eq!(back.url, "https://example.com/");

    // The start request was signed: the upgrade carried a SigV4 authorization.
    let auth = state.lock().expect("state").authorization.clone();
    assert!(
        auth.iter()
            .any(|value| value.contains("SignedHeaders=host;x-amz-date")
                && value.contains("bedrock-agentcore")),
        "{auth:?}"
    );

    browser.close().await.expect("close");
    assert!(browser.session_id().await.is_none());
    browser.close().await.expect("second close is a no-op");
}

#[tokio::test]
async fn refs_must_come_from_the_latest_snapshot() {
    let (port, state) = fake_browser("https://example.com/").await;
    let browser = browser(vec![start_reply(port, "sess-8"), stop_reply()]);
    // No snapshot yet: the ref is unknown, and no click reaches the page.
    assert!(
        matches!(browser.click("e18").await, Err(BrowserError::UnknownRef(ref r)) if r == "e18")
    );
    assert!(matches!(
        browser.click("banana").await,
        Err(BrowserError::UnknownRef(_))
    ));
    browser.snapshot().await.expect("snapshot");
    assert!(matches!(
        browser.click("e999").await,
        Err(BrowserError::UnknownRef(_))
    ));
    assert!(!methods(&state).contains(&"Input.dispatchMouseEvent".to_owned()));
    browser.close().await.expect("close");
}

#[tokio::test]
async fn stale_and_hidden_refs_are_reported_as_such() {
    let (port, _state) = fake_browser("https://example.com/lab").await;
    let browser = browser(vec![start_reply(port, "sess-9"), stop_reply()]);
    browser.snapshot().await.expect("snapshot");
    assert!(matches!(
        browser.click("e99").await,
        Err(BrowserError::StaleRef)
    ));
    // A failed action clears the refs, so the model takes a new snapshot first.
    browser.snapshot().await.expect("snapshot");
    assert!(matches!(
        browser.click("e77").await,
        Err(BrowserError::NotVisible)
    ));
    browser.close().await.expect("close");
}

#[tokio::test]
async fn a_dialog_is_dismissed_and_its_text_is_returned() {
    let (port, state) = fake_browser("https://example.com/lab").await;
    let browser = browser(vec![start_reply(port, "sess-10"), stop_reply()]);
    browser.snapshot().await.expect("snapshot");
    let clicked = browser.click("e32").await.expect("click");
    assert_eq!(clicked.dialog.as_deref(), Some("Delete it?"));
    let dismissed = seen(&state)
        .into_iter()
        .find(|s| s.method == "Page.handleJavaScriptDialog")
        .expect("the dialog was answered");
    assert_eq!(dismissed.params["accept"], json!(false));
    browser.close().await.expect("close");
}

#[tokio::test]
async fn a_new_tab_is_followed() {
    let (port, state) = fake_browser("https://example.com/lab").await;
    let browser = browser(vec![start_reply(port, "sess-11"), stop_reply()]);
    browser.snapshot().await.expect("snapshot");
    browser.click("e60").await.expect("click");
    let log = seen(&state);
    assert!(
        log.iter()
            .any(|s| s.method == "Target.attachToTarget" && s.params["targetId"] == "T2")
    );
    let last_snapshot = log
        .iter()
        .rev()
        .find(|s| s.method == "Accessibility.getFullAXTree")
        .expect("a snapshot");
    assert_eq!(
        last_snapshot.session, "S2",
        "the snapshot came from the new tab"
    );
    browser.close().await.expect("close");
}

#[tokio::test]
async fn typing_inserts_unicode_and_submit_presses_enter() {
    let (port, state) = fake_browser("https://example.com/lab").await;
    let browser = browser(vec![start_reply(port, "sess-12"), stop_reply()]);
    browser.snapshot().await.expect("snapshot");
    let typed = browser
        .type_text("e31", "naïve ✓", true)
        .await
        .expect("type");
    assert_eq!(typed.url, "https://example.com/done");
    assert_eq!(typed.title, "Thanks");
    let log = seen(&state);
    assert!(
        log.iter()
            .any(|s| s.method == "Input.insertText" && s.params["text"] == "naïve ✓")
    );
    assert!(
        log.iter()
            .any(|s| s.method == "Input.dispatchKeyEvent" && s.params["key"] == "Enter")
    );

    let too_long = "x".repeat(10_001);
    assert!(matches!(
        browser.type_text("e31", &too_long, false).await,
        Err(BrowserError::InvalidInput(_))
    ));
    browser.close().await.expect("close");
}

#[tokio::test]
async fn back_at_the_first_entry_says_so_and_unreachable_pages_fail() {
    let (port, _state) = fake_browser("https://example.com/").await;
    let browser = browser(vec![start_reply(port, "sess-13"), stop_reply()]);
    browser.snapshot().await.expect("snapshot");
    assert!(matches!(browser.back().await, Err(BrowserError::NoHistory)));
    assert!(matches!(
        browser.navigate("https://example.com/unreachable").await,
        Err(BrowserError::LoadFailed(_))
    ));
    browser.close().await.expect("close");
}

#[tokio::test]
async fn snapshots_are_capped_and_marked() {
    let (port, _state) = fake_browser("https://example.com/").await;
    let browser = browser(vec![start_reply(port, "sess-14"), stop_reply()]).max_snapshot_chars(30);
    let state: PageState = browser.snapshot().await.expect("snapshot");
    assert!(state.truncated);
    assert!(state.snapshot.contains("[snapshot truncated"));
    browser.close().await.expect("close");
}

#[tokio::test]
async fn a_refused_stop_keeps_the_session_and_an_already_terminated_one_counts_as_stopped() {
    let (port, _state) = fake_browser("https://example.com/").await;
    let conflict: Reply = (
        409,
        Some("ConflictException"),
        r#"{"message":"Session already terminated"}"#.into(),
    );
    let refused: Reply = (500, None, "{}".into());
    let browser = browser(vec![start_reply(port, "sess-15"), refused, conflict]);
    browser.snapshot().await.expect("snapshot");
    assert!(browser.close().await.is_err());
    assert_eq!(browser.session_id().await.as_deref(), Some("sess-15"));
    browser
        .close()
        .await
        .expect("already terminated is stopped");
    assert!(browser.session_id().await.is_none());
}

#[tokio::test]
async fn a_terminated_session_clears_the_slot_and_the_next_action_starts_a_new_one() {
    let (port, state) = fake_browser("https://example.com/").await;
    state.lock().expect("state").close_on_next_snapshot = true;
    let browser = browser(vec![
        start_reply(port, "sess-16"),
        status_reply("TERMINATED"),
        start_reply(port, "sess-16b"),
        stop_reply(),
    ]);
    let ended = browser.snapshot().await.expect_err("the socket closed");
    assert!(matches!(ended, BrowserError::SessionEnded), "{ended:?}");
    assert!(browser.session_id().await.is_none());

    // The next action starts a new session and gets an answer from it.
    let next = browser.snapshot().await.expect("a new session answers");
    assert_eq!(next.url, "https://example.com/");
    assert_eq!(browser.session_id().await.as_deref(), Some("sess-16b"));
    browser.close().await.expect("close the new session");
}

/// A socket that drops, where the reconnect is refused and AWS then says TERMINATED:
/// the slot is cleared, not left with a dead connection.
#[tokio::test]
async fn a_refused_reconnect_on_a_terminated_session_clears_the_slot() {
    let (port, state) = fake_browser("https://example.com/").await;
    let browser = browser(vec![
        start_reply(port, "sess-18"),
        status_reply("READY"),
        status_reply("TERMINATED"),
        start_reply(port, "sess-18b"),
        stop_reply(),
    ]);
    // The session connects normally; then the socket drops and the reconnect is refused.
    browser.snapshot().await.expect("the session starts");
    {
        let mut state = state.lock().expect("state");
        state.close_on_next_snapshot = true;
        state.refuse_connections = true;
    }
    let first = browser.snapshot().await.expect_err("the socket closed");
    assert!(matches!(first, BrowserError::SessionEnded), "{first:?}");
    assert!(browser.session_id().await.is_none());

    state.lock().expect("state").refuse_connections = false;
    browser.snapshot().await.expect("the new session answers");
    assert_eq!(browser.session_id().await.as_deref(), Some("sess-18b"));
    browser.close().await.expect("close");
}

/// A browser that accepts the TCP connection and never answers the handshake.
#[tokio::test]
async fn a_connect_that_never_completes_times_out() {
    let silent = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = silent.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            held.push(stream);
        }
    });
    let browser = browser(vec![start_reply(port, "sess-19"), stop_reply()])
        .connect_timeout(Duration::from_secs(1));
    let started = std::time::Instant::now();
    let error = browser.snapshot().await.expect_err("the connect times out");
    assert!(matches!(error, BrowserError::Connect(_)), "{error:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
    assert!(
        browser.session_id().await.is_none(),
        "the failed session was stopped"
    );
}

#[tokio::test]
async fn timeouts_and_load_limits_are_checked_before_any_aws_call() {
    let long_load = browser(vec![]).load_timeout(Duration::from_secs(3_600));
    assert!(matches!(
        long_load.snapshot().await,
        Err(BrowserError::InvalidInput(_))
    ));
    let zero_call = browser(vec![]).aws_call_timeout(Duration::ZERO);
    assert!(matches!(
        zero_call.snapshot().await,
        Err(BrowserError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn a_dropped_socket_on_a_live_session_reconnects_and_asks_for_a_snapshot() {
    let (port, state) = fake_browser("https://example.com/").await;
    state.lock().expect("state").close_on_next_snapshot = true;
    let browser = browser(vec![
        start_reply(port, "sess-17"),
        status_reply("READY"),
        stop_reply(),
    ]);
    let dropped = browser.snapshot().await.expect_err("the socket closed");
    assert!(
        matches!(dropped, BrowserError::Protocol(ref text) if text.contains("reopened")),
        "{dropped:?}"
    );
    let again = browser
        .snapshot()
        .await
        .expect("the reconnected page answers");
    assert_eq!(again.url, "https://example.com/");
    browser.close().await.expect("close");
}

/// Dropping `snapshot` while the session connects stops the session AWS started.
#[tokio::test]
async fn a_start_dropped_mid_connect_stops_the_session() {
    let silent = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = silent.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            held.push(stream);
        }
    });
    let (browser, replay) = browser_with_replay(vec![start_reply(port, "sess-20"), stop_reply()]);
    let cancelled = tokio::time::timeout(Duration::from_millis(300), browser.snapshot()).await;
    assert!(cancelled.is_err(), "the connect should still be pending");

    // The stop runs on a spawned task after the drop; wait for it to be sent.
    let mut stopped = false;
    for _ in 0..100 {
        stopped = replay
            .actual_requests()
            .any(|request| request.uri().to_string().contains("/sessions/stop"));
        if stopped {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        stopped,
        "the session started by the dropped call was not stopped"
    );
    assert!(browser.session_id().await.is_none());
}

/// A session whose automation stream is disabled is stopped, and the start fails.
#[tokio::test]
async fn a_disabled_stream_is_stopped_and_the_start_fails() {
    let disabled: Reply = (
        200,
        None,
        json!({
            "browserIdentifier": "aws.browser.v1",
            "sessionId": "sess-22",
            "createdAt": "2026-12-01T00:00:00Z",
            "streams": {"automationStream": {
                "streamEndpoint": "ws://127.0.0.1:9/unused",
                "streamStatus": "DISABLED"
            }}
        })
        .to_string(),
    );
    let (browser, replay) = browser_with_replay(vec![disabled, stop_reply()]);
    let error = browser.snapshot().await.expect_err("the start fails");
    assert!(matches!(error, BrowserError::Connect(_)), "{error:?}");
    let mut stopped = false;
    for _ in 0..100 {
        stopped = replay
            .actual_requests()
            .any(|request| request.uri().to_string().contains("/sessions/stop"));
        if stopped {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        stopped,
        "the session with a disabled stream was not stopped"
    );
}
