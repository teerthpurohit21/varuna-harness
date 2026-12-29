mod real;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::backends::agent::tests::{assert_codex_is_held, fake, offered, task};
use crate::backends::agent::{CLIS, CliAgent};
use crate::config::{Mode, PermissionConfig};
use crate::pending::{Pending, Reader, When};
use crate::permissions::{Approval, Approver, Policy, Wish};
use crate::protocol::{
    AgentBackend, Asks, DelegateAccess, DelegateStatus, DelegationResult, LiveEvent, Outcome,
};
use crate::workspace::Workspace;

const LIMIT: Duration = Duration::from_secs(20);

/// Gives these answers one after the other, and thinks for ever when there is no more.
#[derive(Default)]
struct User {
    answers: Mutex<VecDeque<Approval>>,
    words: Option<&'static str>,
    asked: Mutex<Vec<Wish>>,
    was_asked: Notify,
}

#[async_trait]
impl Approver for User {
    async fn approve(&self, wish: Wish) -> Approval {
        self.asked.lock().unwrap().push(wish);
        self.was_asked.notify_one();
        let answer = self.answers.lock().unwrap().pop_front();
        match answer {
            Some(answer) => answer,
            None => std::future::pending().await,
        }
    }

    async fn question(&self, _: Option<&str>, _: &str, _: &[String]) -> Option<String> {
        self.words.map(String::from)
    }
}

fn user(answers: &[Approval]) -> Arc<User> {
    Arc::new(User {
        answers: Mutex::new(answers.iter().cloned().collect()),
        ..User::default()
    })
}

fn consent(dir: &Path, access: DelegateAccess, user: &Arc<User>) -> Consent {
    let mode = match access {
        DelegateAccess::ReadOnly => Mode::Plan,
        DelegateAccess::Ask => Mode::Ask,
        DelegateAccess::WorkspaceWrite => Mode::AcceptEdits,
    };
    Consent {
        policy: Policy::new(mode, PermissionConfig::default(), false),
        workspace: Workspace::at(dir).unwrap(),
        who: None,
        approver: Arc::clone(user) as Arc<dyn Approver>,
        saved: None,
        turn: Arc::default(),
        records: unbounded_channel().0,
        live: LiveSink::null(),
    }
}

/// What the stand-in for codex does before every task. `hear` waits for a line from us and writes it down.
const OPENS: &str = r#"
[ "$1" = sandbox ] && exit 0
[ "$1" = app-server ] || exit 2
hear() { IFS= read -r line || exit 0; printf '%s\n' "$line" >> "$0.heard"; }
tell() { printf '%s\n' "$1"; }
asked() { printf '%s\n' "$line" | sed "s/.*\"$1\":\"\([^\"]*\)\".*/\1/"; }
news() { tell "{\"method\":\"$1\",\"params\":{\"threadId\":\"thread-1\",\"turnId\":\"turn-1\",$2}}"; }
item() { news "item/$1" "\"item\":$2"; }
says() { item completed "{\"type\":\"agentMessage\",\"id\":\"m1\",\"text\":\"$1\",\"phase\":\"final_answer\"}"; }
ends() { news turn/completed "\"turn\":{\"id\":\"turn-1\",\"status\":\"$1\"}"; }
wants() { tell "{\"id\":$1,\"method\":\"item/commandExecution/requestApproval\",\"params\":{\"kind\":\"command\",\"threadId\":\"thread-1\",\"turnId\":\"turn-1\",\"itemId\":\"call$1\",\"environmentId\":\"local\",\"command\":\"/usr/bin/bash -lc '$2'\"}}"; }
hear; tell '{"id":1,"result":{"userAgent":"varuna/0.179.0"}}'
hear
hear; tell '{"id":2,"result":{"account":{"type":"chatgpt"},"requiresOpenaiAuth":true,"config":{"include_permissions_instructions":false,"include_environment_context":false}}}'
hear
"#;

/// A conversation with exactly the limits that we asked for, and the turn.
const STARTS: &str = r#"
sandbox=readOnly
case $line in *'".":"write"'*) sandbox=workspaceWrite;; esac
inquires=false
[ "$(asked approvalPolicy)" = on-request ] && inquires=true
tell "{\"id\":3,\"result\":{\"thread\":{\"id\":\"thread-1\"},\"approvalPolicy\":\"$(asked approvalPolicy)\",\"approvalsReviewer\":\"user\",\"sandbox\":{\"type\":\"$sandbox\",\"networkAccess\":false},\"activePermissionProfile\":{\"id\":\"$(asked default_permissions)\",\"extends\":null}}}"
hear
tell '{"id":4,"result":{"data":[{"name":"exec_permission_approvals","enabled":false},{"name":"request_permissions_tool","enabled":'"$inquires"'}]}}'
hear; tell '{"id":5,"result":{"turn":{"id":"turn-1"}}}'
"#;

struct Stage {
    dir: tempfile::TempDir,
    agent: CliAgent,
    user: Arc<User>,
    cancel: CancellationToken,
}

impl Stage {
    fn new(script: &str, answers: &[Approval]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let agent = CliAgent {
            cli: CLIS.iter().find(|cli| cli.id == "codex").unwrap(),
            ..fake(dir.path(), script)
        };
        Self {
            dir,
            agent,
            user: user(answers),
            cancel: CancellationToken::new(),
        }
    }

    /// One that has begun with the task when `script` goes on.
    fn working(script: &str, answers: &[Approval]) -> Self {
        Self::new(&format!("{OPENS}{STARTS}{script}"), answers)
    }

    fn task(&self, access: DelegateAccess) -> Delegation {
        Delegation {
            consent: Some(consent(self.dir.path(), access, &self.user)),
            ..task(self.dir.path(), access)
        }
    }

    async fn run(&self) -> (DelegationResult, Vec<LiveEvent>) {
        let (result, events) = self.try_run(self.task(DelegateAccess::Ask)).await;
        (result.unwrap(), events)
    }

    async fn try_run(&self, task: Delegation) -> (crate::Result<DelegationResult>, Vec<LiveEvent>) {
        let (live, mut events) = unbounded_channel();
        let run = self
            .agent
            .run(task, LiveSink::new(live), self.cancel.clone());
        let result = tokio::time::timeout(LIMIT, run).await.expect("it hangs");
        (
            result,
            std::iter::from_fn(|| events.try_recv().ok()).collect(),
        )
    }

    /// All that codex heard from us, the first greeting of the version check included.
    fn heard(&self) -> Vec<Value> {
        let heard = self.agent.program.with_extension("heard");
        let heard = std::fs::read_to_string(heard).unwrap_or_default();
        let lines = heard.lines();
        lines.map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    /// Our answer to its question with this number.
    fn answer(&self, id: u64) -> Option<Value> {
        let heard = self.heard();
        let mut answers = heard
            .iter()
            .filter(|m| m["id"] == id && m["method"].is_null());
        let answer = answers.next().cloned();
        assert!(answers.next().is_none(), "answered twice");
        answer
    }

    fn requests(&self, method: &str) -> Vec<Value> {
        let heard = self.heard().into_iter();
        heard.filter(|m| m["method"] == method).collect()
    }

    fn asked(&self) -> Vec<Wish> {
        self.user.asked.lock().unwrap().clone()
    }
}

fn notices(events: &[LiveEvent]) -> Vec<&str> {
    let notices = events.iter().filter_map(|event| match event {
        LiveEvent::Notice { text } => Some(text.as_str()),
        _ => None,
    });
    notices.collect()
}

fn ends(events: &[LiveEvent]) -> Vec<(&str, Outcome)> {
    let ends = events.iter().filter_map(|event| match event {
        LiveEvent::ToolEnd { result } => Some((result.call_id.as_str(), result.outcome)),
        _ => None,
    });
    ends.collect()
}

#[tokio::test]
async fn text_and_output_are_on_screen_while_it_still_works() {
    // It goes on only when the test has seen what it said until then.
    let stage = Stage::working(
        r#"
        news item/agentMessage/delta '"itemId":"m0","delta":"Looking"'
        item started '{"type":"commandExecution","id":"call1","command":"/usr/bin/bash -lc '"'make test'"'"}'
        news item/commandExecution/outputDelta '"itemId":"call1","delta":"1 passed\n"'
        until [ -e "$0.seen" ]; do sleep 0.05; done
        item completed '{"type":"commandExecution","id":"call1","command":"x","status":"completed","exitCode":0,"aggregatedOutput":"1 passed\n"}'
        says "All good"
        ends completed
        hear"#,
        &[],
    );
    let (live, mut events) = unbounded_channel();
    let task = stage.task(DelegateAccess::Ask);
    let run = stage
        .agent
        .run(task, LiveSink::new(live), stage.cancel.clone());
    let watch = async {
        let mut seen = Vec::new();
        while let Some(event) = events.recv().await {
            let output = matches!(event, LiveEvent::ToolOutput { .. });
            seen.push(event);
            if output {
                std::fs::write(stage.agent.program.with_extension("seen"), "").unwrap();
            }
        }
        seen
    };
    let both = async { tokio::join!(run, watch) };
    let (result, events) = tokio::time::timeout(LIMIT, both).await.expect("it hangs");
    let result = result.unwrap();
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(result.summary, "All good");
    assert_eq!(result.session_ref.as_deref(), Some("thread-1"));
    // It ended by itself when we had nothing more to say.
    assert_eq!(result.exit_code, Some(0));
    let shown: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            LiveEvent::Text { text } => Some(text.clone()),
            LiveEvent::ToolStart { call } => Some(format!("{} {}", call.name, call.arguments)),
            LiveEvent::ToolOutput { chunk, .. } => Some(chunk.clone()),
            LiveEvent::ToolEnd { result } => Some(result.content.clone()),
            _ => None,
        })
        .collect();
    let expected = [
        "Looking",
        r#"bash {"command":"make test"}"#,
        "1 passed\n",
        "1 passed\n",
        "\n\nAll good",
    ];
    assert_eq!(shown, expected);
}

#[tokio::test]
async fn a_question_is_answered_once_for_good_or_with_a_no() {
    let script = r#"
        wants 71 "make a"; hear
        wants 72 "make a"; hear
        wants 73 "make b"; hear
        wants 74 "make b"; hear
        wants 75 "make c"; hear
        says done
        ends completed
        hear"#;
    let answers = [
        Approval::Once,
        Approval::Session("bash(make a)".into()),
        Approval::Session("bash(make b)".into()),
        // Not asked about the second time.
        Approval::Deny(BARE_NO.into()),
    ];
    let stage = Stage::working(script, &answers);
    let (result, _) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    let commands: Vec<String> = stage.asked().iter().map(|w| w.reason.clone()).collect();
    assert_eq!(commands.len(), 4, "{commands:?}");
    for (id, decision) in [
        (71, "accept"),
        (72, "accept"),
        (73, "accept"),
        (74, "accept"),
        (75, "decline"),
    ] {
        let answer = stage.answer(id).unwrap();
        assert_eq!(answer["result"], json!({"decision": decision}), "{id}");
    }
    // Codex knows what a no means, and there is nothing more to say.
    assert!(stage.requests("turn/steer").is_empty());
}

#[tokio::test]
async fn a_no_reaches_codex_with_its_reason() {
    let script = r#"
        wants 71 "npm install"; hear
        hear; tell "{\"id\":$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/'),\"result\":{}}"
        says "I use make"
        ends completed
        hear"#;
    let no = Approval::Deny("The user said no: use make".into());
    let stage = Stage::working(script, &[no]);
    let (result, events) = stage.run().await;
    assert_eq!(result.summary, "I use make");
    let answer = stage.answer(71).unwrap();
    assert_eq!(answer["result"], json!({"decision": "decline"}));
    let [steer] = &stage.requests("turn/steer")[..] else {
        panic!("{:?}", stage.heard());
    };
    assert_eq!(steer["params"]["expectedTurnId"], "turn-1");
    let words = steer["params"]["input"][0]["text"].as_str().unwrap();
    assert!(words.contains("npm install") && words.ends_with("The user said no: use make"));
    let notices = notices(&events).join("\n");
    assert!(notices.contains("npm install"), "{notices}");
    assert!(!notices.contains("could read"), "{notices}");
}

#[tokio::test]
async fn a_reason_that_came_too_late_is_said_to_the_user() {
    let script = r#"
        wants 71 "npm install"; hear
        says done
        ends completed
        hear"#;
    let no = Approval::Deny("The user said no: use make".into());
    let (_, events) = Stage::working(script, &[no]).run().await;
    let notices = notices(&events).join("\n");
    assert!(notices.contains("ended before it could read"), "{notices}");
}

/// What the user writes while codex works, and what of it codex has read.
struct Talk {
    pending: Pending,
    read: UnboundedReceiver<String>,
    task: Delegation,
    _reader: Reader,
}

impl Talk {
    fn with(stage: &Stage, messages: &[&str]) -> Self {
        let pending = Pending::default();
        for message in messages {
            pending.add(message, When::NextStep);
        }
        let (sender, read) = unbounded_channel();
        let reader = pending.read_by(|_| true);
        let task = Delegation {
            messages: Some(reader.inbox(sender)),
            ..stage.task(DelegateAccess::Ask)
        };
        Self {
            pending,
            read,
            task,
            _reader: reader,
        }
    }
}

/// `gets N` is the model getting message N, by the name that we gave it.
const READS: &str = r#"
named() { printf '%s\n' "$line" | sed 's/.*"clientUserMessageId":"\([^"]*\)".*/\1/'; }
number() { printf '%s\n' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/'; }
gets() { item started "{\"type\":\"userMessage\",\"id\":\"u\",\"clientId\":\"$1\",\"content\":[]}"; }
until_seen() { while [ ! -e "$0.$1" ]; do sleep 0.01; done; }
"#;

#[tokio::test]
async fn a_message_is_the_users_until_the_model_gets_it() {
    let script = r#"
gets null
hear; name=$(named); tell "{\"id\":$(number),\"result\":{\"turnId\":\"turn-1\"}}"
item started '{"type":"commandExecution","id":"old","command":"for the first message"}'
until_seen checked
gets "$name"
item started '{"type":"commandExecution","id":"new","command":"for the second one"}'
hear; name=$(named); tell "{\"id\":$(number),\"result\":{\"turnId\":\"turn-1\"}}"; gets "$name"
says done; ends completed
"#;
    let stage = Stage::working(&format!("{READS}{script}"), &[]);
    let Talk {
        pending,
        mut read,
        task,
        _reader,
    } = Talk::with(&stage, &["use b.txt", "and be quick"]);
    let (live, mut events) = unbounded_channel();
    let mut run = stage
        .agent
        .run(task, LiveSink::new(live), stage.cancel.clone());
    let begins = |event: &LiveEvent, call: &str| matches!(event, LiveEvent::ToolStart { call: c } if c.id == call);

    // Accepted, and it still works for the message before.
    loop {
        tokio::select! {
            _ = &mut run => panic!("it ended too early"),
            Some(event) = events.recv() => if begins(&event, "old") { break },
        }
    }
    assert_eq!(all(&mut read), [""; 0]);
    assert_eq!(pending.all().len(), 2);
    assert_eq!(pending.take_back().as_deref(), Some("and be quick"));
    pending.add("and be quick", When::NextStep);
    std::fs::write(stage.agent.program.with_extension("checked"), "").unwrap();

    // It is recorded before anything that comes of it.
    let first = tokio::select! {
        biased;
        Some(message) = read.recv() => message,
        _ = &mut run => panic!("it ended too early"),
    };
    assert_eq!(first, "use b.txt");
    let early = std::iter::from_fn(|| events.try_recv().ok()).any(|event| begins(&event, "new"));
    assert!(!early, "its work was on screen before the message");
    let result = tokio::time::timeout(LIMIT, run).await.unwrap().unwrap();
    assert_eq!(result.status, DelegateStatus::Completed);
    assert_eq!(all(&mut read), ["and be quick"]);
    assert!(pending.is_empty());

    let steers = stage.requests("turn/steer");
    let [one, two] = &steers[..] else {
        panic!("{steers:?}");
    };
    assert_eq!(one["params"]["expectedTurnId"], "turn-1");
    assert_eq!(one["params"]["input"][0]["text"], "use b.txt");
    let names = [one, two].map(|m| m["params"]["clientUserMessageId"].as_str().unwrap());
    assert_ne!(names[0], names[1]);
}

#[tokio::test]
async fn a_message_that_codex_refuses_waits_for_the_end_and_the_next_one_is_tried() {
    let script = r#"
hear; tell "{\"id\":$(number),\"error\":{\"code\":-32600,\"message\":\"cannot steer a compact turn\"}}"
hear; name=$(named); tell "{\"id\":$(number),\"result\":{\"turnId\":\"turn-1\"}}"; gets "$name"
says done; ends completed
"#;
    let stage = Stage::working(&format!("{READS}{script}"), &[]);
    let mut talk = Talk::with(&stage, &["one", "two"]);
    let (result, events) = stage.try_run(talk.task).await;
    assert_eq!(result.unwrap().status, DelegateStatus::Completed);
    assert_eq!(all(&mut talk.read), ["two"]);
    let left = [("one".to_owned(), When::Afterwards)];
    assert_eq!(talk.pending.all(), left);
    assert_eq!(notices(&events), [""; 0]);
}

#[tokio::test]
async fn a_message_that_the_model_did_not_get_is_there_for_the_next_turn() {
    let accepted = r#"
hear; tell "{\"id\":$(number),\"result\":{\"turnId\":\"turn-1\"}}"
"#;
    let ways = [
        // The turn was over, the program died, and the user stopped it.
        ("says done; ends completed", DelegateStatus::Completed),
        ("exit 3", DelegateStatus::Failed),
        (
            ": > \"$0.stop\"; hear; ends interrupted",
            DelegateStatus::Cancelled,
        ),
    ];
    for (end, status) in ways {
        let stage = Stage::working(&format!("{READS}{accepted}{end}"), &[]);
        let mut talk = Talk::with(&stage, &["one"]);
        let stop = async {
            if status == DelegateStatus::Cancelled {
                while !stage.agent.program.with_extension("stop").exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                stage.cancel.cancel();
            }
        };
        let ((result, _), ()) = tokio::join!(stage.try_run(talk.task), stop);
        assert_eq!(result.unwrap().status, status);
        assert_eq!(all(&mut talk.read), [""; 0], "{end}");
        // Nobody holds it any more, so the user can have it back.
        assert_eq!(talk.pending.take_back().as_deref(), Some("one"), "{end}");
    }
}

#[tokio::test]
async fn only_a_codex_that_converses_takes_messages() {
    let stage = Stage::working("", &[]);
    assert!(!stage.agent.takes_messages(), "nobody has asked it yet");
    assert_eq!(stage.agent.asks().await, Asks::Itself);
    assert!(stage.agent.takes_messages());
    let old = Stage::new("[ \"$1\" = app-server ] && exit 2", &[]);
    assert_eq!(old.agent.asks().await, Asks::No);
    assert!(!old.agent.takes_messages());
}

/// An answer names nothing but the number, so a yes to one of them could count for the other.
#[tokio::test]
async fn two_questions_under_one_number_are_both_refused() {
    let script = r#"
        wants 71 "make a"
        while [ ! -e "$0.asked" ]; do sleep 0.05; done
        wants 71 "make b"; hear
        wants 71 "make c"; hear
        says done; ends completed; hear"#;
    let stage = Stage::working(script, &[]);
    let user = async {
        stage.user.was_asked.notified().await;
        // For the third question: the first one never gets an answer.
        stage.user.answers.lock().unwrap().push_back(Approval::Once);
        std::fs::write(stage.agent.program.with_extension("asked"), "").unwrap();
    };
    let ((result, events), ()) = tokio::join!(stage.run(), user);
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    let heard = stage.heard().into_iter();
    let answers = heard.filter(|m| m["id"] == 71 && m["method"].is_null());
    let answers: Vec<Value> = answers.map(|m| m["result"]["decision"].clone()).collect();
    assert_eq!(answers, ["decline", "accept"]);
    let asked: Vec<Value> = (stage.asked().iter())
        .map(|wish| wish.call.arguments["command"].clone())
        .collect();
    assert_eq!(asked, ["make a", "make c"]);
    let notices = notices(&events).join("\n");
    assert!(notices.contains("two things under one number"), "{notices}");
}

#[tokio::test]
async fn a_stop_during_a_question_refuses_it_and_keeps_the_conversation() {
    let script = r#"
        item started '{"type":"commandExecution","id":"call71","command":"make"}'
        wants 71 make
        hear; hear
        wants 72 "make more"
        hear
        item completed '{"type":"commandExecution","id":"call71","command":"make","status":"declined"}'
        item started '{"type":"commandExecution","id":"call73","command":"sleep 9"}'
        item completed '{"type":"commandExecution","id":"call73","command":"sleep 9","status":"failed","exitCode":130}'
        ends interrupted
        hear"#;
    let stage = Stage::working(script, &[]);
    let stop = async {
        stage.user.was_asked.notified().await;
        stage.cancel.cancel();
    };
    let ((result, events), ()) = tokio::join!(stage.run(), stop);
    assert_eq!(result.status, DelegateStatus::Cancelled);
    assert_eq!(result.session_ref.as_deref(), Some("thread-1"));
    for id in [71, 72] {
        let answer = stage.answer(id).unwrap();
        assert_eq!(answer["result"], json!({"decision": "decline"}), "{id}");
    }
    let [interrupt] = &stage.requests("turn/interrupt")[..] else {
        panic!("{:?}", stage.heard());
    };
    let turn = json!({"threadId": "thread-1", "turnId": "turn-1"});
    assert_eq!(interrupt["params"], turn);
    let stopped = ["call71", "call73"].map(|id| (id, Outcome::Cancelled));
    assert_eq!(ends(&events), stopped);
    assert_eq!(stage.asked().len(), 1);
}

#[tokio::test]
async fn a_stop_counts_although_codex_has_not_begun_with_the_turn_yet() {
    // An answer to this shows that the start of the turn has arrived at our end.
    let script = r#"
tell '{"id":99,"method":"test/unknown","params":{}}'; hear
: > "$0.stop"; hear
tell "{\"id\":$(number),\"error\":{\"code\":-32600,\"message\":\"no active turn to interrupt\"}}"
news turn/started '"turn":{"id":"turn-1","status":"inProgress"}'
hear; ends interrupted
"#;
    let stage = Stage::working(&format!("{READS}{script}"), &[]);
    let stop = async {
        while !stage.agent.program.with_extension("stop").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stage.cancel.cancel();
    };
    let ((result, _), ()) = tokio::join!(stage.run(), stop);
    assert_eq!(result.status, DelegateStatus::Cancelled);
    assert_eq!(stage.requests("turn/interrupt").len(), 2);
}

#[tokio::test]
async fn one_that_ignores_a_stop_and_the_end_of_its_input_is_ended() {
    let script = r#"
        wants 71 make
        trap '' TERM
        while :; do news item/agentMessage/delta '"itemId":"m1","delta":"x"'; sleep 0.1; done"#;
    let stage = Stage::working(script, &[]);
    let stop = async {
        stage.user.was_asked.notified().await;
        stage.cancel.cancel();
    };
    let ((result, _), ()) = tokio::join!(stage.run(), stop);
    assert_eq!(result.status, DelegateStatus::Cancelled);
}

#[tokio::test]
async fn an_answer_counts_although_the_program_does_not_end() {
    let script = r#"
        says done
        ends completed
        trap '' TERM
        while :; do sleep 0.1; done"#;
    let (result, _) = Stage::working(script, &[]).run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(result.summary, "done");
}

#[tokio::test]
async fn one_that_dies_in_the_middle_is_a_failure_and_its_open_question_is_gone() {
    let script = r#"
        news item/agentMessage/delta '"itemId":"m0","delta":"I will"'
        item started '{"type":"commandExecution","id":"call71","command":"make"}'
        wants 71 make
        echo "it broke" >&2
        exit 3"#;
    let stage = Stage::working(script, &[]);
    let (result, events) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Failed);
    assert_eq!(result.reason(), "it broke");
    assert_eq!(result.exit_code, Some(3));
    assert_eq!(ends(&events), [("call71", Outcome::Interrupted)]);
}

#[tokio::test]
async fn a_request_that_nobody_knows_is_refused_and_said() {
    let script = r#"
        tell '{"id":71,"method":"item/teleport/requestApproval","params":{"threadId":"thread-1"}}'; hear
        tell '{"id":72,"method":"item/commandExecution/requestApproval","params":{"threadId":"thread-1","itemId":"c"}}'; hear
        tell '{"id":73,"method":"item/fileChange/requestApproval","params":{"threadId":"thread-1","itemId":"never announced"}}'; hear
        says done
        ends completed
        hear"#;
    let stage = Stage::working(script, &[Approval::Once]);
    let (result, events) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(stage.answer(71).unwrap()["error"]["code"], -32601);
    for id in [72, 73] {
        let answer = stage.answer(id).unwrap();
        assert_eq!(answer["result"], json!({"decision": "decline"}), "{id}");
    }
    assert!(stage.asked().is_empty());
    let notices = notices(&events).join("\n");
    for told in ["item/teleport/requestApproval", "which", "refused"] {
        assert!(notices.contains(told), "{told}: {notices}");
    }
}

#[tokio::test]
async fn a_question_that_codex_took_back_gets_no_late_answer() {
    let script = r#"
        wants 71 make
        until [ -e "$0.asked" ]; do sleep 0.05; done
        news serverRequest/resolved '"requestId":71'
        wants 72 "make more"; hear
        says done
        ends completed
        hear"#;
    let stage = Stage::working(script, &[]);
    let answer = async {
        stage.user.was_asked.notified().await;
        // The first question stays open for ever, and the second one can only come when it is gone.
        let mut answers = stage.user.answers.lock().unwrap();
        answers.push_back(Approval::Once);
        drop(answers);
        std::fs::write(stage.agent.program.with_extension("asked"), "").unwrap();
    };
    let ((result, _), ()) = tokio::join!(stage.run(), answer);
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(stage.answer(71), None);
    assert_eq!(
        stage.answer(72).unwrap()["result"],
        json!({"decision": "accept"})
    );
}

#[tokio::test]
async fn without_anybody_to_ask_every_question_is_a_no() {
    let script = r#"
        wants 71 make; hear
        tell '{"id":72,"method":"item/permissions/requestApproval","params":{"threadId":"thread-1","permissions":{"network":{"enabled":true}}}}'; hear
        says done
        ends completed
        hear"#;
    let stage = Stage::working(script, &[Approval::Once, Approval::Once]);
    let mut task = stage.task(DelegateAccess::WorkspaceWrite);
    task.consent = None;
    let (result, _) = stage.try_run(task).await;
    assert_eq!(result.unwrap().status, DelegateStatus::Completed);
    let no = json!({"decision": "decline"});
    assert_eq!(stage.answer(71).unwrap()["result"], no);
    let nothing = json!({"permissions": {}, "scope": "turn"});
    assert_eq!(stage.answer(72).unwrap()["result"], nothing);
    assert!(stage.asked().is_empty());
}

#[tokio::test]
async fn it_does_not_start_with_other_limits_than_ours() {
    let as_asked = r#"{"thread":{"id":"thread-1"},"approvalPolicy":"on-request","approvalsReviewer":"user","sandbox":{"type":"readOnly","writableRoots":[],"networkAccess":false},"activePermissionProfile":{"id":"NAME","extends":null}}
{"data":[{"name":"other","enabled":true},{"name":"exec_permission_approvals","enabled":false},{"name":"request_permissions_tool","enabled":true}]}"#;
    let starts = |told: &str| {
        let told = told.replace('"', "\\\"");
        let told = told.replace("NAME", "$(asked default_permissions)");
        let (opened, features) = told.split_once('\n').unwrap();
        format!(
            r#"{OPENS}
            tell "{{\"id\":3,\"result\":{opened}}}"; hear
            tell "{{\"id\":4,\"result\":{features}}}"; hear
            tell '{{"id":5,"result":{{"turn":{{"id":"turn-1"}}}}}}'
            says done; ends completed; hear"#
        )
    };
    let (result, _) = Stage::new(&starts(as_asked), &[]).run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    for (ours, other) in [
        ("on-request", "never"),
        (r#":"user""#, r#":"auto_review""#),
        ("readOnly", "dangerFullAccess"),
        (r#""networkAccess":false"#, r#""networkAccess":true"#),
        (r#""networkAccess":false"#, r#""x":1"#),
        (r#""writableRoots":[]"#, r#""writableRoots":["/"]"#),
        (r#""id":"NAME""#, r#""id":"theirs""#),
        (r#""extends":null"#, r#""extends":":workspace""#),
        (r#","activePermissionProfile""#, r#","somethingElse""#),
        (
            r#"approvals","enabled":false"#,
            r#"approvals","enabled":true"#,
        ),
        // It may be on for good in a newer version.
        (r#""exec_permission_approvals""#, r#""renamed""#),
        (r#""data""#, r#""features""#),
    ] {
        let told = as_asked.replace(ours, other);
        assert_ne!(told, as_asked);
        let stage = Stage::new(&starts(&told), &[]);
        let (result, _) = stage.run().await;
        assert_eq!(result.status, DelegateStatus::Failed, "{other}");
        let why = result.reason();
        assert!(why.contains("did not accept the limits"), "{why}");
        assert!(why.ends_with("Nothing was started."), "{why}");
        assert!(stage.requests("turn/start").is_empty(), "{other}");
    }
}

#[tokio::test]
async fn what_stops_it_before_the_start_is_said_as_what_it_is() {
    let refuses = |why: &str| {
        format!(
            "{OPENS}tell '{{\"id\":3,\"error\":{{\"code\":-32600,\"message\":\"{why}\"}}}}'; hear"
        )
    };
    let stage = Stage::new(&refuses("unknown variant"), &[]);
    let (result, _) = stage.run().await;
    let why = result.reason();
    assert!(why.contains("unknown variant") && why.contains("Nothing was started"));
    assert!(!result.lost);

    // The engine tells everything again to one that has lost the conversation, and to no other.
    for (why, lost) in [
        ("no rollout found for thread id thread-0", true),
        ("invalid session id: x", true),
        ("failed to load configuration", false),
    ] {
        let stage = Stage::new(&refuses(why), &[]);
        let mut task = stage.task(DelegateAccess::Ask);
        task.resume = Some("thread-0".into());
        let (result, _) = stage.try_run(task).await;
        let result = result.unwrap();
        assert_eq!(
            (result.status, result.lost),
            (DelegateStatus::Failed, lost),
            "{why}"
        );
        let [resume] = &stage.requests("thread/resume")[..] else {
            panic!("{:?}", stage.heard());
        };
        assert_eq!(resume["params"]["threadId"], "thread-0");
        assert!(stage.requests("turn/start").is_empty());
    }

    let nobody = OPENS.replace(r#"{"type":"chatgpt"}"#, "null");
    assert_ne!(nobody, OPENS);
    let stage = Stage::new(&nobody, &[]);
    let (result, _) = stage.try_run(stage.task(DelegateAccess::Ask)).await;
    let error = result.unwrap_err();
    assert!(matches!(&error, crate::Error::Credential(why) if why.contains("codex login")));
}

#[tokio::test]
async fn a_version_without_a_conversation_works_the_old_way_and_says_so() {
    let output = include_str!("../fixtures/codex.jsonl");
    let script = format!(
        "[ \"$1\" = exec ] || exit 2\nprintf '%s\\0' \"$@\" > \"$0.args\"\ncat <<'END'\n{output}\nEND"
    );
    let stage = Stage::new(&script, &[]);
    assert_eq!(stage.agent.asks().await, Asks::No);
    let (result, events) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    let notices = notices(&events).join("\n");
    assert!(notices.contains("cannot ask before it acts") && notices.contains("codex update"));
    // Nobody hears its questions, so what the user wanted to be asked about does not happen.
    let args = std::fs::read_to_string(stage.agent.program.with_extension("args")).unwrap();
    assert!(args.contains(r#""."="read""#) && args.contains(r#"approval_policy="never""#));

    let stage = Stage::working("", &[]);
    assert_eq!(stage.agent.asks().await, Asks::Itself);
    let by_key = CliAgent {
        by_key: true,
        ..stage.agent
    };
    assert_eq!(by_key.asks().await, Asks::No);
    assert!(by_key.why_silent().contains("CODEX_API_KEY"));
}

/// Its provider would hear every path of our profile. `codex exec` ends by itself when it does not know them.
#[tokio::test]
async fn a_codex_without_the_settings_that_keep_our_limits_private_gets_no_conversation() {
    let known = r#""include_environment_context":false"#;
    for other in [r#""include_environment_context":true"#, r#""x":1"#] {
        let opens = OPENS.replace(known, other);
        assert_ne!(opens, OPENS);
        let stage = Stage::new(&format!("{opens}{STARTS}"), &[]);
        assert_eq!(stage.agent.asks().await, Asks::No, "{other}");
    }
}

#[tokio::test]
async fn the_model_hears_its_limits_in_our_words_and_without_a_path() {
    for (access, expected) in [
        (DelegateAccess::Ask, "ask for exactly that one"),
        (DelegateAccess::WorkspaceWrite, "ask for exactly that one"),
        (DelegateAccess::ReadOnly, "Nobody can open more"),
    ] {
        let stage = Stage::working("says done; ends completed; hear", &[]);
        let (result, _) = stage.try_run(stage.task(access)).await;
        assert_eq!(result.unwrap().status, DelegateStatus::Completed);
        let turn = &stage.requests("turn/start")[0]["params"];
        let words = turn["input"][0]["text"].as_str().unwrap();
        assert!(words.contains(expected), "{words}");
        let project = stage.dir.path().display().to_string();
        assert!(!words.contains(&project), "{words}");
    }
}

#[tokio::test]
async fn a_sandbox_that_runs_nothing_here_is_said_while_it_works() {
    let script = r#"
        until [ -e "$0.seen" ]; do sleep 0.05; done
        says done; ends completed; hear"#;
    let script = format!("{OPENS}{STARTS}{script}").replace(
        r#"[ "$1" = sandbox ] && exit 0"#,
        r#"[ "$1" = sandbox ] && { echo first >&2; echo "bwrap: cannot write to /home/u/my work/.env: no permission" >&2; exit 1; }"#,
    );
    let stage = Stage::new(&script, &[]);
    let (live, mut events) = unbounded_channel();
    let task = stage.task(DelegateAccess::Ask);
    let run = stage
        .agent
        .run(task, LiveSink::new(live), stage.cancel.clone());
    let watch = async {
        let mut said = Vec::new();
        while let Some(event) = events.recv().await {
            if let LiveEvent::Notice { text } = event {
                said.push(text);
                std::fs::write(stage.agent.program.with_extension("seen"), "").unwrap();
            }
        }
        said
    };
    let both = async { tokio::join!(run, watch) };
    let (result, said) = tokio::time::timeout(LIMIT, both).await.expect("it hangs");
    assert_eq!(result.unwrap().status, DelegateStatus::Completed);
    assert_eq!(said.len(), 1, "{said:?}");
    let why = "bwrap: cannot write to …: no permission";
    assert!(
        said[0].contains("can run no command") && said[0].ends_with(why),
        "{said:?}"
    );
}

#[test]
fn the_limits_hold_in_a_conversation_too() {
    let dir = tempfile::tempdir().unwrap();
    let ask = user(&[]);
    for access in [
        DelegateAccess::ReadOnly,
        DelegateAccess::Ask,
        DelegateAccess::WorkspaceWrite,
    ] {
        for somebody in [true, false] {
            let task = Delegation {
                consent: somebody.then(|| consent(dir.path(), access, &ask)),
                tools: Some(offered(0, false)),
                ..task(dir.path(), access)
            };
            let sent = Limits::of(&task, &Files::default()).of_thread(&task);
            assert_eq!(sent["cwd"], json!(dir.path()));
            // It would win over our profile.
            assert!(sent["sandbox"].is_null() && sent["config"]["sandbox_mode"].is_null());
            let mut settings = sent["config"].clone();
            settings["approval_policy"] = sent["approvalPolicy"].clone();
            settings["approvals_reviewer"] = sent["approvalsReviewer"].clone();
            // A plan is not asked about, it is only read.
            let asks = somebody && access != DelegateAccess::ReadOnly;
            assert_codex_is_held(&settings, access, asks);
        }
    }
}

#[test]
fn a_rule_about_commands_makes_codex_ask_about_them() {
    let dir = tempfile::tempdir().unwrap();
    let base = |ask: &[&str], deny: &[&str], somebody: bool| {
        let rules = |rules: &[&str]| rules.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        let access = DelegateAccess::WorkspaceWrite;
        let mut consent = consent(dir.path(), access, &user(&[]));
        consent.policy.rules.ask = rules(ask);
        consent.policy.rules.deny = rules(deny);
        let task = Delegation {
            deny: rules(deny),
            consent: somebody.then_some(consent),
            ..task(dir.path(), access)
        };
        let base = |limits: Limits| {
            let config = limits.of_thread(&task)["config"].clone();
            let name = config["default_permissions"].as_str().unwrap().to_owned();
            config["permissions"][name.as_str()]["filesystem"][":workspace_roots"]["."].clone()
        };
        // Nobody would hear the questions of `codex exec`, and it could do nothing.
        assert_eq!(
            base(Limits::unasked(&task, &Files::default())),
            if deny == ["edit"] { "read" } else { "write" }
        );
        base(Limits::of(&task, &Files::default()))
    };
    assert_eq!(base(&[], &["read(x)", "edit(y)"], true), "write");
    assert_eq!(base(&["bash(git push*)"], &[], true), "read");
    assert_eq!(base(&[], &["bash(make*)"], true), "read");
    assert_eq!(base(&["*"], &[], true), "read");
    assert_eq!(base(&[], &["bash(make*)"], false), "write");
    assert_eq!(base(&[], &["edit"], false), "read");
}

/// The news of a recorded turn.
fn replay(recording: &str) -> (Parsed, Vec<LiveEvent>) {
    let (live, mut events) = unbounded_channel();
    let live = LiveSink::new(live);
    let mut news = News::new("thread-1".into(), "turn-1".into(), &live, true);
    let mut ended = false;
    for line in recording.lines() {
        let message: Value = serde_json::from_str(line).unwrap();
        if message["id"].is_null() {
            assert!(!ended, "more after the end");
            ended = news.hear(message["method"].as_str().unwrap(), &message["params"]);
        }
    }
    let parsed = news.finish();
    assert_eq!(parsed.finished, ended);
    drop(live);
    (parsed, all(&mut events))
}

fn all<T>(events: &mut UnboundedReceiver<T>) -> Vec<T> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

#[test]
fn a_recorded_change_becomes_one_card_for_each_file() {
    let (parsed, events) = replay(include_str!("../fixtures/app-server/edit.jsonl"));
    assert_eq!(parsed.summary, "done");
    assert_eq!(parsed.error, None);
    let expected = [
        ("call1_0", Outcome::Success),
        ("call1_1", Outcome::Success),
        ("call2_0", Outcome::Denied),
        ("call2_1", Outcome::Denied),
    ];
    assert_eq!(ends(&events), expected);
    let diffs: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            LiveEvent::ToolEnd { result } => result.diff.as_deref(),
            _ => None,
        })
        .collect();
    let update = "--- a//work/a.txt\n+++ b//work/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n";
    assert_eq!(diffs[0], update);
    let new = "--- a//work/new.txt\n+++ b//work/new.txt\n@@ -0,0 +1,1 @@\n+fresh";
    assert_eq!(diffs[1], new);
    let usage = parsed.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.cache_read_tokens), (1800, 1200));
    assert_eq!(usage.output_tokens, 60);
}

#[test]
fn a_recorded_command_shows_its_output_and_the_answer_only_once() {
    let (parsed, events) = replay(include_str!("../fixtures/app-server/stream.jsonl"));
    assert_eq!(parsed.summary, "done");
    let texts = events.iter().filter_map(|event| match event {
        LiveEvent::Text { text } => Some(text.as_str()),
        _ => None,
    });
    assert_eq!(texts.collect::<String>(), "done");
    let chunks = events.iter().filter_map(|event| match event {
        LiveEvent::ToolOutput { chunk, .. } => Some(chunk.as_str()),
        _ => None,
    });
    assert_eq!(chunks.collect::<String>(), "line 2\nline 3\n");
    let start = events.iter().find_map(|event| match event {
        LiveEvent::ToolStart { call } => Some(call.arguments["command"].clone()),
        _ => None,
    });
    assert_eq!(
        start.unwrap(),
        "for i in 1 2 3; do echo line $i; sleep 0.4; done"
    );
}

#[test]
fn only_this_turn_is_paid_and_helpers_count_too() {
    let (live, mut events) = unbounded_channel();
    let live = LiveSink::new(live);
    let mut news = News::new("thread-1".into(), "turn-2".into(), &live, false);
    let mut used = |thread: &str, turn: &str, total: u64, last: u64| {
        let tokens =
            |input: u64| json!({"inputTokens": input, "outputTokens": 1, "totalTokens": input + 1});
        let usage =
            json!({"total": tokens(total), "last": tokens(last), "modelContextWindow": 1000});
        let params = json!({"threadId": thread, "turnId": turn, "tokenUsage": usage});
        news.hear("thread/tokenUsage/updated", &params);
    };
    // Codex repeats what the turn before has cost.
    used("thread-1", "turn-1", 500, 500);
    used("thread-1", "turn-2", 600, 100);
    used("helper", "turn-9", 40, 40);
    used("thread-1", "turn-2", 750, 150);
    let parsed = news.finish();
    assert_eq!(parsed.usage.unwrap().input_tokens, 250 + 40);
    let context: Vec<_> = all(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            LiveEvent::Context { used, window } => Some((used, window)),
            _ => None,
        })
        .collect();
    assert_eq!(context, [(101, 1000), (151, 1000)]);
}

#[test]
fn a_turn_that_failed_says_why() {
    let ended = |error: Value| {
        let live = LiveSink::null();
        let mut news = News::new("thread-1".into(), "turn-1".into(), &live, true);
        let turn = json!({"id": "turn-1", "status": "failed", "error": error});
        let other = json!({"threadId": "helper", "turn": turn});
        assert!(!news.hear("turn/completed", &other), "that of a helper");
        assert!(news.hear(
            "turn/completed",
            &json!({"threadId": "thread-1", "turn": turn})
        ));
        news.finish()
    };
    let parsed = ended(json!({"message": "used up", "codexErrorInfo": "usageLimitExceeded"}));
    assert_eq!(parsed.error.as_deref(), Some("used up"));
    assert!(!parsed.auth_failed);
    assert!(ended(json!({"message": "x", "codexErrorInfo": "unauthorized"})).auth_failed);
    let status = |code: u64| json!({"httpConnectionFailed": {"httpStatusCode": code}});
    assert!(ended(json!({"message": "x", "codexErrorInfo": status(401)})).auth_failed);
    assert!(!ended(json!({"message": "x", "codexErrorInfo": status(500)})).auth_failed);
}

/// How a request looks to the user and to the rules: the call, what it touches, and what is said beside it.
fn shown(workspace: &Workspace, method: &str, params: Value, changes: Value) -> String {
    let live = LiveSink::null();
    let mut news = News::new("thread-1".into(), "turn-1".into(), &live, true);
    let item = json!({"type": "fileChange", "id": "call1", "changes": changes});
    news.hear(
        "item/started",
        &json!({"threadId": "thread-1", "item": item}),
    );
    let changes = news.changes(text(&params, "itemId"));
    let root = workspace.root().display().to_string();
    match ask::read(method, &params, changes, workspace) {
        Err(error) => format!("refused: {error}"),
        Ok(Question::Unclear(notice)) => format!("refused: {}", notice.unwrap_or_default()),
        Ok(Question::Know(fields, _)) => {
            let fields = fields.iter().map(|f| format!("{} {:?}", f.text, f.options));
            fields.collect::<Vec<_>>().join("\n")
        }
        Ok(Question::May(act)) => {
            let (call, subjects) = (act.call, act.subjects);
            let told = format!(
                "{} {}\n{subjects:?}\n{}|{}",
                call.name, call.arguments, act.more, act.says
            );
            told.replace(&root, "/work")
        }
    }
}

#[test]
fn every_question_shows_all_that_would_happen() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path()).unwrap();
    let root = workspace.root().display().to_string();
    let command = "item/commandExecution/requestApproval";
    let show = |method: &str, params: Value| shown(&workspace, method, params, json!([]));

    // As codex 0.179.0 sent them.
    let plain = json!({
        "kind": "command", "threadId": "thread-1", "turnId": "turn-1", "itemId": "call1",
        "startedAtMs": 1, "environmentId": "local", "reason": "needs the host",
        "command": "/usr/bin/bash -lc 'sleep 300'", "cwd": root,
        "commandActions": [{"type": "unknown", "command": "sleep 300"}],
        "proposedExecpolicyAmendment": ["sleep", "300"],
        "availableDecisions": ["accept", {"acceptWithExecpolicyAmendment": {}}, "cancel"],
    });
    assert_eq!(
        show(command, plain.clone()),
        "bash {\"command\":\"sleep 300\"}\n[Exec(\"sleep 300\")]\n|needs the host"
    );
    let mut more = plain.clone();
    more["reason"] = Value::Null;
    more["cwd"] = json!(format!("{root}/sub"));
    more["command"] = json!("./bash -lc 'cat .env'");
    more["additionalPermissions"] = json!({
        "network": {"enabled": true},
        "fileSystem": {
            "read": [format!("{root}/.env")], "write": ["/srv/x"],
            "entries": [
                {"path": {"type": "path", "path": format!("{root}/.env")}, "access": "read"},
                {"path": {"type": "special", "value": "root"}, "access": "write"},
            ],
        },
    });
    // The folder it runs in comes first, because the rules read the command from there.
    assert_eq!(
        show(command, more),
        "bash {\"command\":\"./bash -lc 'cat .env'\",\"cwd\":\"sub\"}\n\
        [Read(\"/work/sub\"), Exec(\"./bash -lc 'cat .env'\"), \
        External(\"codex_permissions(use the network, have {\\\"path\\\":{\\\"type\\\":\\\"special\\\",\\\"value\\\":\\\"root\\\"},\\\"access\\\":\\\"write\\\"}, read .env, change anything in /srv/x)\"), \
        Read(\"/work/.env\"), Write(\"/srv/x\")]\n\
        , and to use the network, have {\"path\":{\"type\":\"special\",\"value\":\"root\"},\"access\":\"write\"}, read .env, change anything in /srv/x|"
    );
    // Of a newer codex, or of another place than this computer.
    let mut newer = plain.clone();
    newer["asRoot"] = json!(true);
    newer["environmentId"] = json!("server");
    let newer = show(command, newer);
    assert!(newer.contains(", with asRoot: true") && newer.contains("environmentId: \"server\""));
    let mut input = plain.clone();
    input["kind"] = json!("writeStdin");
    assert!(show(command, input).starts_with("codex_input {\"input\":"));
    let mut host = plain;
    host["networkApprovalContext"] = json!({"host": "x.org", "protocol": "https"});
    assert!(show(command, host).contains("[Network(\"https://x.org\")]"));

    let permissions = "item/permissions/requestApproval";
    let asked = json!({"itemId": "call1", "reason": "to look", "permissions": {"network": {"enabled": true}, "fileSystem": null}, "forEver": true});
    assert_eq!(
        show(permissions, asked),
        "codex_permissions {\"network\":{\"enabled\":true},\"fileSystem\":null}\n[External(\"codex_permissions(use the network)\"), External(\"more than a rule can allow\")]\n until it has answered, with forEver: true|to look"
    );
    assert_eq!(show(permissions, json!({"permissions": {}})), "refused: ");

    let mcp = "mcpServer/elicitation/request";
    let tool = json!({
        "threadId": "thread-1", "turnId": "turn-1", "serverName": "demo", "environmentId": null,
        "mode": "form", "message": "Allow the demo MCP server to run tool \"poke\"?",
        "_meta": {"codex_approval_kind": "mcp_tool_call", "persist": ["session", "always"], "tool_name": "poke",
            "tool_description": "changes something", "tool_params": {"at": 1}, "tool_params_display": []},
        "requestedSchema": {"type": "object", "properties": {}},
    });
    assert_eq!(
        show(mcp, tool),
        "mcp__demo__poke {\"at\":1}\n[External(\"mcp__demo__poke\")]\n|"
    );
    let form = |properties: Value| json!({"serverName": "demo", "mode": "form", "message": "Which one?", "requestedSchema": {"properties": properties}});
    let fields = json!({"color": {"type": "string", "enum": ["red", "blue"]}, "sure": {"type": "boolean", "title": "Are you sure?"}});
    assert_eq!(
        show(mcp, form(fields)),
        "demo: Which one? color [\"red\", \"blue\"]\ndemo: Which one? Are you sure? [\"yes\", \"no\"]"
    );
    assert!(show(mcp, form(json!({"x": {"type": "array"}}))).starts_with("refused: demo asked"));
    let page = json!({"serverName": "demo", "mode": "url", "url": "https://x.org/in"});
    assert!(show(mcp, page).contains("https://x.org/in"));

    let know = "item/tool/requestUserInput";
    let question = |secret: bool| json!({"questions": [{"id": "q", "question": "Which?", "isSecret": secret, "options": [{"label": "A", "description": "fast"}, {"label": "B", "description": ""}]}]});
    assert_eq!(
        show(know, question(false)),
        "Which?\nA: fast [\"A\", \"B\"]"
    );
    assert!(show(know, question(true)).starts_with("refused: asked for a secret"));
}

#[test]
fn a_question_about_files_shows_all_of_them() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path()).unwrap();
    let root = workspace.root().display().to_string();
    let show = |changes: Value| {
        let method = "item/fileChange/requestApproval";
        let params = json!({"threadId": "thread-1", "turnId": "turn-1", "itemId": "call1", "reason": null, "grantRoot": null});
        shown(&workspace, method, params, changes)
    };
    let file = |path: &str, kind: Value, diff: &str| json!({"path": format!("{root}/{path}"), "kind": kind, "diff": diff});
    let update = json!({"type": "update", "move_path": null});
    let changed = file("a.txt", update, "@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n");
    let new = file("new.txt", json!({"type": "add"}), "fresh\n");
    assert_eq!(
        show(json!([new])),
        "write {\"path\":\"new.txt\",\"content\":\"fresh\\n\"}\n[Write(\"/work/new.txt\")]\n|"
    );
    assert_eq!(
        show(json!([changed])),
        "edit {\"path\":\"a.txt\",\"old\":\"one\\ntwo\\n\",\"new\":\"one\\nTWO\\n\"}\n[Write(\"/work/a.txt\")]\n|"
    );
    let far = "@@ -1 +1 @@\n-one\n+ONE\n@@ -40,2 +40,3 @@ fn far()\n four\n+more\n@@ what\n";
    let places = show(json!([file("a.txt", json!({"type": "update"}), far)]));
    let before = r#""old":"line 1:\none\nline 40:\nfour\n@@ what\n""#;
    let after = r#""new":"line 1:\nONE\nline 40:\nfour\nmore\n@@ what\n""#;
    assert!(
        places.contains(before) && places.contains(after),
        "{places}"
    );
    let gone = file("old.txt", json!({"type": "delete"}), "last\n");
    let moved = json!({"type": "update", "move_path": format!("{root}/b/c.txt")});
    let moved = file("c.txt", moved, "");
    let all = show(json!([changed, new, gone, moved]));
    assert!(all.starts_with("edit {\"path\":\"a.txt\""), "{all}");
    for part in [
        "new.txt (new):\\nfresh",
        "old.txt (deleted):\\nlast",
        "c.txt (moved to b/c.txt):",
        "Write(\"/work/b/c.txt\")",
        ", and new.txt, old.txt, c.txt",
    ] {
        assert!(all.contains(part), "{part}\n{all}");
    }
    let outside = json!({"path": "/etc/hosts", "kind": {"type": "add"}, "diff": "x"});
    assert!(show(json!([new, outside])).starts_with("refused: "));
    let newer = file("x", json!({"type": "chmod"}), "");
    assert_eq!(show(json!([new, newer])), "refused: ");
}

#[tokio::test]
async fn an_always_for_a_command_does_not_cover_what_it_asks_for_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let asked = user(&[Approval::Session("bash(make x)".into()), Approval::Once]);
    let consent = consent(dir.path(), DelegateAccess::Ask, &asked);
    let ask = async |more: Value| {
        let method = "item/commandExecution/requestApproval";
        let params = json!({"command": "make x", "additionalPermissions": more});
        let question = ask::read(method, &params, None, &consent.workspace).unwrap();
        assert!(matches!(question.put(&consent).await, Reply::Yes { .. }));
    };
    ask(Value::Null).await;
    ask(Value::Null).await;
    assert_eq!(asked.asked.lock().unwrap().len(), 1);
    ask(json!({"fileSystem": {"write": ["/srv/elsewhere"]}})).await;
    let asked = asked.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert!(
        asked[1].reason.contains("/srv/elsewhere"),
        "{}",
        asked[1].reason
    );
}

#[tokio::test]
async fn an_always_does_not_cover_a_field_that_this_varuna_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let command = "item/commandExecution/requestApproval";
    let rights = "item/permissions/requestApproval";
    let poke = json!({"codex_approval_kind": "mcp_tool_call", "tool_name": "poke"});
    let network = json!({"network": {"enabled": true}});
    for (method, known) in [
        (command, json!({"command": "make x"})),
        (rights, json!({ "permissions": network })),
        (
            "mcpServer/elicitation/request",
            json!({"serverName": "x", "_meta": poke}),
        ),
    ] {
        let asked = user(&[]);
        let consent = consent(dir.path(), DelegateAccess::Ask, &asked);
        let ask = async |answer: Approval, params: &Value| {
            asked.answers.lock().unwrap().push_back(answer);
            let question = ask::read(method, params, None, &consent.workspace).unwrap();
            assert!(matches!(question.put(&consent).await, Reply::Yes { .. }));
            std::mem::take(&mut *asked.asked.lock().unwrap())
        };
        let rule = ask(Approval::Once, &known).await.remove(0).rule;
        assert!(!rule.is_empty(), "{method}");
        ask(Approval::Session(rule), &known).await;
        assert!(ask(Approval::Once, &known).await.is_empty(), "{method}");
        for (field, value) in [("asRoot", json!(true)), ("environmentId", json!("server"))] {
            let mut newer = known.clone();
            newer[field] = value;
            let wishes = ask(Approval::Once, &newer).await;
            let [wish] = &wishes[..] else {
                panic!("{method} {field}: {wishes:?}");
            };
            assert!(wish.more.contains(field), "{method}: {}", wish.more);
            // And then no "always" is offered, because there would be none.
            assert_eq!(wish.rule, "", "{method} {field}");
        }
    }
    let input = json!({"kind": "writeStdin", "command": "rm -r x\n"});
    let asked = user(&[Approval::Once]);
    let consent = consent(dir.path(), DelegateAccess::Ask, &asked);
    let question = ask::read(command, &input, None, &consent.workspace).unwrap();
    assert!(matches!(question.put(&consent).await, Reply::Yes { .. }));
    assert_eq!(asked.asked.lock().unwrap()[0].rule, "");
}

#[tokio::test]
async fn an_always_that_is_taken_back_during_the_turn_does_not_hold_for_the_next_question() {
    let script = r#"
wants 7 'make x'; hear
wants 8 'make x'; hear
while [ ! -e "$0.back" ]; do sleep 0.01; done
wants 9 'make x'; hear
says done; ends completed
"#;
    let always = Approval::Session("bash(make x)".into());
    let stage = Stage::working(script, &[always, Approval::Once]);
    let task = stage.task(DelegateAccess::Ask);
    let policy = task.consent.as_ref().unwrap().policy.clone();
    let taken_back = async {
        while stage.answer(8).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(stage.asked().len(), 1);
        policy.forget("bash(make x)");
        std::fs::write(stage.agent.program.with_extension("back"), "").unwrap();
    };
    let ((result, _), ()) = tokio::join!(stage.try_run(task), taken_back);
    assert_eq!(result.unwrap().status, DelegateStatus::Completed);
    assert_eq!(stage.asked().len(), 2);
}

#[tokio::test]
async fn more_rights_are_a_question_in_every_mode() {
    let dir = tempfile::tempdir().unwrap();
    let here = dir.path().canonicalize().unwrap();
    for access in [DelegateAccess::Ask, DelegateAccess::WorkspaceWrite] {
        for more in [
            json!({"network": {"enabled": true}}),
            json!({"fileSystem": {"write": ["/"]}}),
            json!({"fileSystem": {"write": [here]}}),
            json!({"fileSystem": {"read": [here]}}),
            json!({"fileSystem": {"entries": [{"path": {"type": "path", "path": "/srv"}, "access": "write"}]}}),
        ] {
            let command = "item/commandExecution/requestApproval";
            for (method, params) in [
                (
                    "item/permissions/requestApproval",
                    json!({"permissions": more}),
                ),
                (
                    command,
                    json!({"command": "cargo test", "additionalPermissions": more}),
                ),
            ] {
                let asked = user(&[Approval::Deny(BARE_NO.into())]);
                let consent = consent(dir.path(), access, &asked);
                let question = ask::read(method, &params, None, &consent.workspace).unwrap();
                let reply = question.put(&consent).await;
                assert!(
                    matches!(reply, Reply::No { .. }),
                    "{access:?} {method} {more}"
                );
                assert_eq!(asked.asked.lock().unwrap().len(), 1);
            }
        }
    }
}

/// Folders beside each other, and a link to one of them.
#[cfg(unix)]
fn beside_each_other() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let here = dir.path().canonicalize().unwrap();
    let home = dir.path().canonicalize().unwrap();
    for folder in ["other/sub", "plain"] {
        std::fs::create_dir_all(home.join(folder)).unwrap();
    }
    std::os::unix::fs::symlink(home.join("other"), home.join("link")).unwrap();
    (dir, home)
}

/// Codex wants these one after the other. Its answers, what the user reads and what codex's model reads.
#[cfg(unix)]
async fn wished(
    stage: &mut Stage,
    task: Delegation,
    wishes: &[(&str, &Path)],
) -> (Vec<Value>, String, String) {
    let mut script = format!("{OPENS}{STARTS}");
    for (at, (access, folder)) in wishes.iter().enumerate() {
        let files = json!({"fileSystem": {*access: [folder]}});
        let id = 60 + at;
        script += &format!(
            "tell '{{\"id\":{id},\"method\":\"item/permissions/requestApproval\",\"params\":{{\"threadId\":\"thread-1\",\"turnId\":\"turn-1\",\"itemId\":\"p{id}\",\"cwd\":\"/\",\"permissions\":{files}}}}}'\nhear\n"
        );
    }
    script += "hear\nsays done; ends completed; hear";
    stage.agent = CliAgent {
        cli: stage.agent.cli,
        ..fake(stage.dir.path(), &script)
    };
    let (result, events) = stage.try_run(task).await;
    assert_eq!(result.unwrap().status, DelegateStatus::Completed);
    let steers = stage.requests("turn/steer");
    let steer = steers.first().map(|steer| &steer["params"]["input"][0]);
    let steer = steer.map_or("", |input| input["text"].as_str().unwrap());
    let answers = (60..).take(wishes.len());
    let answers = answers.map(|id| stage.answer(id).unwrap()["result"]["permissions"].clone());
    (
        answers.collect(),
        notices(&events).join("\n"),
        steer.to_owned(),
    )
}

/// Measured with 0.179.0: past a link the user's deny rules do not count any more, and codex follows it anew
/// for each command.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_by_a_link_is_refused_without_a_question() {
    let (_kept, home) = beside_each_other();
    for access in ["read", "write"] {
        for by_link in ["link", "link/sub", "plain/../other"] {
            let mut stage = Stage::new("", &[]);
            let task = stage.task(DelegateAccess::Ask);
            let folder = home.join(by_link);
            let (answers, told, steer) = wished(&mut stage, task, &[(access, &folder)]).await;
            assert_eq!(answers, [json!({})], "{access} {by_link}");
            assert!(stage.asked().is_empty());
            // The user can say which folder it is.
            let other = home.join("other").display().to_string();
            assert!(
                told.contains(&other) && told.contains("by its own path"),
                "{told}"
            );
            // Where a link of theirs leads is their own matter.
            assert!(
                !steer.contains("other") && steer.contains("by its own path"),
                "{steer}"
            );
        }
        let mut stage = Stage::new("", &[Approval::Once]);
        let task = stage.task(DelegateAccess::Ask);
        let folder = home.join("other");
        let (answers, ..) = wished(&mut stage, task, &[(access, &folder)]).await;
        assert_ne!(answers, [json!({})], "{access}");
    }
}

/// Puts a link in the place of the folder while the question is open, and says yes.
#[cfg(unix)]
struct Swaps {
    folder: PathBuf,
    to: PathBuf,
}

#[cfg(unix)]
#[async_trait]
impl Approver for Swaps {
    async fn approve(&self, _: Wish) -> Approval {
        std::fs::remove_dir_all(&self.folder).unwrap();
        std::os::unix::fs::symlink(&self.to, &self.folder).unwrap();
        Approval::Once
    }

    async fn question(&self, _: Option<&str>, _: &str, _: &[String]) -> Option<String> {
        None
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_that_became_a_link_while_the_user_thought_is_not_opened() {
    let (_kept, home) = beside_each_other();
    let folder = home.join("plain");
    let mut stage = Stage::new("", &[]);
    let mut task = stage.task(DelegateAccess::Ask);
    task.consent.as_mut().unwrap().approver = Arc::new(Swaps {
        folder: folder.clone(),
        to: home.join("other"),
    });
    let (answers, told, _) = wished(&mut stage, task, &[("read", &folder)]).await;
    assert_eq!(answers, [json!({})]);
    assert!(told.contains("was refused"), "{told}");
}

#[tokio::test]
async fn an_always_for_more_rights_is_for_exactly_these() {
    let dir = tempfile::tempdir().unwrap();
    let here = dir.path().canonicalize().unwrap();
    let asked = user(&[]);
    let consent = consent(dir.path(), DelegateAccess::WorkspaceWrite, &asked);
    let ask = async |answer: Option<Approval>, more: Value| {
        let expected = usize::from(answer.is_some());
        asked.answers.lock().unwrap().extend(answer);
        let params = json!({"permissions": more, "reason": "npm needs it"});
        let method = "item/permissions/requestApproval";
        let question = ask::read(method, &params, None, &consent.workspace).unwrap();
        let reply = question.put(&consent).await;
        let wishes = std::mem::take(&mut *asked.asked.lock().unwrap());
        assert_eq!(wishes.len(), expected, "{more}");
        (
            matches!(reply, Reply::Yes { .. }),
            wishes.into_iter().next(),
        )
    };
    let network = json!({"network": {"enabled": true}});
    let rule = "codex_permissions(use the network)";
    let always = Approval::Session(rule.into());
    let (yes, wish) = ask(Some(always), network.clone()).await;
    let wish = wish.unwrap();
    assert!(yes);
    assert_eq!(wish.rule, rule);
    let sentence =
        "codex_permissions: use the network until it has answered. It says: npm needs it";
    assert_eq!(wish.told(), sentence);
    // The same again is settled, and anything else is a new question.
    assert!(ask(None, network).await.0);
    let no = || Some(Approval::Deny(BARE_NO.into()));
    let more = json!({"network": {"enabled": true}, "fileSystem": {"write": [here]}});
    let (yes, wish) = ask(no(), more).await;
    assert!(!yes);
    let wish = wish.unwrap().reason;
    assert!(
        wish.contains("use the network, change anything in the whole project"),
        "{wish}"
    );
    // Rules that say no hold, without a question.
    let secret = json!({"fileSystem": {"read": [here.join(".env")]}});
    assert!(!ask(None, secret).await.0);
}

#[tokio::test]
async fn answers_go_back_in_the_form_that_was_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let answer = async |words: Option<&'static str>, method: &str, params: Value| {
        let user = Arc::new(User {
            words,
            ..User::default()
        });
        let consent = consent(dir.path(), DelegateAccess::Ask, &user);
        match ask::read(method, &params, None, &consent.workspace)
            .unwrap()
            .put(&consent)
            .await
        {
            Reply::Yes { answer, .. } => answer,
            Reply::No { .. } => Value::Null,
        }
    };
    let form = |kind: &str| json!({"serverName": "demo", "requestedSchema": {"properties": {"x": {"type": kind}}}});
    let mcp = "mcpServer/elicitation/request";
    for (words, kind, value) in [
        ("yes", "boolean", json!(true)),
        ("no", "boolean", json!(false)),
        ("12", "integer", json!(12)),
        ("1.5", "number", json!(1.5)),
        ("red", "string", json!("red")),
    ] {
        let given = answer(Some(words), mcp, form(kind)).await;
        assert_eq!(given["content"], json!({"x": value}), "{words}");
        assert_eq!(given["action"], "accept");
    }
    assert_eq!(
        answer(Some("maybe"), mcp, form("boolean")).await,
        Value::Null
    );
    assert_eq!(answer(None, mcp, form("string")).await, Value::Null);
    let question = json!({"questions": [{"id": "q", "question": "Which?"}]});
    let given = answer(Some("A"), "item/tool/requestUserInput", question).await;
    assert_eq!(given, json!({"answers": {"q": {"answers": ["A"]}}}));
}
