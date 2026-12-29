//! What agents did is in the session, for showing the chat again and for nothing else.

use async_trait::async_trait;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::shown::{Shown, shown};
use super::tests::{Bench, bench, order, say, test_config};
use super::*;

/// Until the session of this project has these words on the disk.
async fn written(root: &std::path::Path, words: &str) {
    let sessions = root.join(".varuna/sessions");
    let has = || {
        let files = std::fs::read_dir(&sessions).unwrap().flatten();
        let mut texts = files.filter_map(|file| std::fs::read_to_string(file.path()).ok());
        texts.any(|text| text.contains(words))
    };
    let waiting = async {
        while !has() {
            tokio::task::yield_now().await;
        }
    };
    let limit = Duration::from_secs(20);
    tokio::time::timeout(limit, waiting).await.expect(words);
}

/// Goes on only when its step is in the session.
struct Careful;

#[async_trait]
impl AgentBackend for Careful {
    fn id(&self) -> &str {
        "claude"
    }
    fn family(&self) -> &str {
        "test"
    }
    fn available(&self) -> bool {
        true
    }
    async fn run(
        &self,
        task: Delegation,
        live: LiveSink,
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        live.send(starts("1", "Bash", json!({"command": "make it"})));
        written(&task.workdir, "make it").await;
        Err(Error::Other("it is gone".into()))
    }
}

/// Sends these events, and then ends like this.
struct Agent {
    does: Vec<LiveEvent>,
    ends: Result<DelegateStatus>,
    answer: &'static str,
}

#[async_trait]
impl AgentBackend for Agent {
    fn id(&self) -> &str {
        "claude"
    }
    fn family(&self) -> &str {
        "test"
    }
    fn available(&self) -> bool {
        true
    }
    async fn run(
        &self,
        _: Delegation,
        live: LiveSink,
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        self.does.iter().for_each(|event| live.send(event.clone()));
        let status = match &self.ends {
            Ok(status) => *status,
            Err(error) => return Err(Error::Other(error.to_string())),
        };
        Ok(DelegationResult {
            agent: "claude".into(),
            status,
            summary: self.answer.into(),
            session_ref: None,
            usage: None,
            exit_code: Some(0),
            trace_path: None,
            lost: false,
        })
    }
}

fn says(text: &str) -> LiveEvent {
    LiveEvent::Text { text: text.into() }
}

fn starts(id: &str, name: &str, arguments: Value) -> LiveEvent {
    let call = ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    };
    LiveEvent::ToolStart { call }
}

fn ends(id: &str, content: &str, diff: Option<&str>) -> LiveEvent {
    let result = ToolResult {
        call_id: id.into(),
        outcome: Outcome::Success,
        content: content.into(),
        diff: diff.map(String::from),
        data: Value::Null,
        attachments: Vec::new(),
    };
    LiveEvent::ToolEnd { result }
}

/// Lets it work on one message. What it does is also sent to the chat.
async fn work(agent: impl AgentBackend + 'static) -> (Bench, UnboundedReceiver<LiveEvent>) {
    let mut config = test_config();
    config.permissions.allow = vec!["agent".into()];
    let mut bench = bench(config, vec![], vec![]).await;
    let (sender, events) = unbounded_channel();
    bench.engine.live = LiveSink::new(sender);
    let never = CancellationToken::new();
    // How it ends is up to the test.
    let _ = bench
        .engine
        .work_of(Arc::new(agent), order("claude", "go"), &never)
        .await;
    bench
        .engine
        .reports
        .close(&mut bench.engine.session)
        .unwrap();
    (bench, events)
}

/// What stands in the conversation in the end, one line for each thing.
fn lines(events: impl IntoIterator<Item = LiveEvent>) -> Vec<String> {
    let mut all = Vec::new();
    let mut said = String::new();
    for event in events {
        if let LiveEvent::Text { text } = &event {
            said += text;
            continue;
        }
        let line = match event {
            LiveEvent::ToolStart { call } => format!("{} {}", call.name, call.arguments),
            LiveEvent::ToolEnd { result } if result.outcome == Outcome::Interrupted => {
                "stopped".into()
            }
            LiveEvent::ToolEnd { result } => {
                format!("{} {:?}", result.content, result.diff)
            }
            LiveEvent::Error { message } => format!("error {message}"),
            LiveEvent::Agent { agent, event } => match lines([*event]).as_slice() {
                [] => continue,
                its => format!("{agent}: {}", its.join(" ")),
            },
            LiveEvent::Thinking { .. }
            | LiveEvent::ToolOutput { .. }
            | LiveEvent::Usage { .. }
            | LiveEvent::Context { .. }
            | LiveEvent::Checking { .. }
            | LiveEvent::Waiting { .. }
            | LiveEvent::TurnEnd => continue,
            event => format!("{event:?}"),
        };
        all.extend([std::mem::take(&mut said), line]);
    }
    all.push(said);
    all.retain(|line| !line.trim().is_empty());
    all
}

pub(super) fn again(engine: &Engine) -> Vec<String> {
    let now = engine.session.now();
    lines(shown(&now.events).into_iter().filter_map(|m| match m.what {
        Shown::Live(event) => Some(event),
        _ => None,
    }))
}

/// Without who was asked to do it.
fn steps(engine: &Engine) -> Vec<String> {
    let mut lines = again(engine);
    lines.retain(|line| !line.starts_with("Routing"));
    lines
}

pub(super) fn live(mut events: UnboundedReceiver<LiveEvent>) -> Vec<String> {
    lines(std::iter::from_fn(|| events.try_recv().ok()))
}

fn session_file(engine: &Engine) -> String {
    std::fs::read_to_string(engine.session.path()).unwrap()
}

#[tokio::test]
async fn what_an_agent_did_is_shown_again_as_it_was() {
    let diff = "--- a/b.txt\n+++ b/b.txt\n@@ -1,1 +1,1 @@\n-red\n+blue";
    let does = vec![
        says("I lo"),
        says("ok first.\n"),
        LiveEvent::Thinking { text: "hm".into() },
        starts("1", "Bash", json!({"command": "ls"})),
        ends("1", "b.txt", None),
        starts("2", "Edit", json!({"file_path": "b.txt"})),
        ends("2", "", Some(diff)),
        LiveEvent::Notice {
            text: "it is late".into(),
        },
        says("It is"),
        LiveEvent::Context {
            used: 5,
            window: 100,
        },
        says(" blue."),
    ];
    let agent = Agent {
        does,
        ends: Ok(DelegateStatus::Completed),
        answer: "It is blue.",
    };
    let (b, events) = work(agent).await;
    let again = again(&b.engine);
    assert_eq!(again, live(events));
    assert_eq!(steps(&b.engine).first().unwrap(), "I look first.\n");
    assert_eq!(again.last().unwrap(), "It is blue.");
    // Whoever answers next is told of the answer, and of nothing else.
    let told = serde_json::to_string(&rebuild(&b.engine.session.now().events)).unwrap();
    assert!(
        told.contains("It is blue.") && !told.contains("b.txt"),
        "{told}"
    );
}

#[tokio::test]
async fn an_agent_that_failed_or_broke_off_is_shown_up_to_there() {
    for (end, reason) in [
        (Ok(DelegateStatus::Failed), Some("error no money left")),
        (Err(Error::Other("it is gone".into())), None),
    ] {
        let does = vec![
            says("I look.\n"),
            starts("1", "Bash", json!({"command": "sleep 100"})),
            says("Still"),
        ];
        let agent = Agent {
            does,
            ends: end,
            answer: "no money left",
        };
        let (b, _) = work(agent).await;
        let mut expected = vec!["I look.\n", r#"Bash {"command":"sleep 100"}"#, "Still"];
        expected.extend(reason);
        expected.push("stopped");
        assert_eq!(steps(&b.engine), expected);
    }
}

#[tokio::test]
async fn a_step_is_on_the_disk_while_the_work_goes_on() {
    let (b, _) = work(Careful).await;
    let started = r#"Bash {"command":"make it"}"#;
    assert_eq!(steps(&b.engine), [started, "stopped"]);

    // The same for helpers that a tool of ours has started.
    let mut b = bench(test_config(), vec![], vec![]).await;
    let live = b.engine.consent().live.for_agent("codex");
    let root = b.dir.path().to_path_buf();
    let tool = async {
        live.send(starts("2", "Bash", json!({"command": "test it"})));
        written(&root, "test it").await;
    };
    b.engine.meanwhile(tool).await.unwrap();
    let started = r#"codex: Bash {"command":"test it"}"#;
    assert_eq!(again(&b.engine), [started, "codex: stopped"]);
}

#[tokio::test]
async fn what_the_user_is_told_on_the_way_stays_in_the_chat() {
    let script = vec![say("Done.")];
    let mut b = bench(test_config(), script, vec![]).await;
    b.engine.live.notice("it is late");
    b.engine
        .turn("go", &CancellationToken::new())
        .await
        .unwrap();
    let told = r#"Notice { text: "it is late" }"#;
    assert_eq!(steps(&b.engine), [told, "Done."]);
}

#[tokio::test]
async fn an_answer_that_was_never_said_is_shown() {
    let agent = Agent {
        does: vec![],
        ends: Ok(DelegateStatus::Completed),
        answer: "It is blue.",
    };
    let (b, _) = work(agent).await;
    assert_eq!(steps(&b.engine), ["It is blue."]);
}

#[tokio::test]
async fn a_key_in_what_an_agent_did_never_reaches_the_disk() {
    let key = format!("ghp_{}", "Ab1".repeat(12));
    let diff = format!("--- a/.env\n+++ b/.env\n@@ -0,0 +1,1 @@\n+KEY={key}");
    let does = vec![
        says(&format!("The key is {key}.\n")),
        starts("1", "Bash", json!({"command": format!("echo {key}")})),
        ends("1", &format!("KEY={key}\n"), Some(&diff)),
        LiveEvent::Agent {
            agent: "codex".into(),
            event: Box::new(ends("2", &key, None)),
        },
        // In two pieces, as words arrive.
        says(&key[..20]),
        says(&key[20..]),
    ];
    let agent = Agent {
        does,
        ends: Ok(DelegateStatus::Completed),
        answer: "done",
    };
    let (b, _) = work(agent).await;
    let file = session_file(&b.engine);
    assert!(file.contains("echo [REDACTED]"), "{file}");
    assert!(!file.contains(&key[..20]), "{file}");
    assert!(!file.contains(&key[20..]), "{file}");
}

/// Agents only say what they did. Someone could claim that the tests passed, or name a file.
#[tokio::test]
async fn nothing_an_agent_says_it_did_counts_as_done() {
    let passed = Evidence {
        rung: Rung::Test,
        status: Status::Passed,
        command: "cargo test".into(),
        exit_code: Some(0),
        signal: None,
        duration_ms: 1,
        scope: vec!["b.txt".into()],
        output: String::new(),
    };
    let does = vec![
        starts(
            "1",
            "todo",
            json!({"todos": [{"text": "x", "status": "done"}]}),
        ),
        ends("1", "", Some("--- a/b.txt\n+++ b/b.txt\n+blue")),
        LiveEvent::Verify { evidence: passed },
    ];
    let quiet = || Agent {
        does: vec![],
        ends: Ok(DelegateStatus::Completed),
        answer: "done",
    };
    let (told, _) = work(Agent { does, ..quiet() }).await;
    let (silent, _) = work(quiet()).await;
    assert_eq!(steps(&told.engine).len(), 4);

    let known = |b: &Bench| {
        let engine = &b.engine;
        let past = past::Past::of(engine.session.events());
        let messages = serde_json::to_string(&past.messages).unwrap();
        let undone: Vec<bool> = engine.earlier().iter().map(|m| m.changed).collect();
        let cost = engine.session.total_cost_usd().to_string();
        (messages, past.todos.len(), past.approved, undone, cost)
    };
    assert_eq!(known(&told), known(&silent));
    let checks = told.engine.session.events().iter();
    assert_eq!(checks.filter(|e| e.kind == "verification").count(), 0);
}
