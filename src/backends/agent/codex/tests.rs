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
use crate::permissions::{Approval, Approver, Lasts, Policy, Saved, Wish};
use crate::protocol::{
    AgentBackend, Asks, DelegateAccess, DelegateStatus, DelegationResult, LiveEvent, Outcome,
};
use crate::workspace::{Workspace, real_path, slashed};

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

    fn lasts(&self) -> bool {
        true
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
policy="\"$(asked approvalPolicy)\""
inquires=true
case $line in
*'"granular":'*) policy=${line#*'"approvalPolicy":'}; policy=${policy%%'}}'*}'}}';;
*'"approvalPolicy":"never"'*) inquires=false;;
esac
tell "{\"id\":3,\"result\":{\"thread\":{\"id\":\"thread-1\"},\"approvalPolicy\":$policy,\"approvalsReviewer\":\"user\",\"sandbox\":{\"type\":\"$sandbox\",\"networkAccess\":false},\"activePermissionProfile\":{\"id\":\"$(asked default_permissions)\",\"extends\":null}}}"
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
    let (asks, alone) = ("ask for exactly that one", "Nobody can open more");
    for (access, somebody, expected) in [
        (DelegateAccess::Ask, true, asks),
        (DelegateAccess::WorkspaceWrite, true, asks),
        (DelegateAccess::ReadOnly, true, asks),
        (DelegateAccess::ReadOnly, false, alone),
    ] {
        let stage = Stage::working("says done; ends completed; hear", &[]);
        let mut task = stage.task(access);
        task.consent = task.consent.filter(|_| somebody);
        let (result, _) = stage.try_run(task).await;
        assert_eq!(result.unwrap().status, DelegateStatus::Completed);
        let turn = &stage.requests("turn/start")[0]["params"];
        let words = turn["input"][0]["text"].as_str().unwrap();
        assert!(words.contains(expected), "{words}");
        let project = stage.dir.path().display().to_string();
        assert!(!words.contains(&project), "{words}");
    }
}

#[test]
fn a_reason_is_shown_without_the_paths_in_it() {
    for (why, expected) in [
        (
            "bwrap: Can't create file /home/u/.git: Permission denied",
            "bwrap: Can't create file …: Permission denied",
        ),
        (
            r#"open "/home/u/my work/.env": no permission"#,
            "open …: no permission",
        ),
        (
            "open 'my work/.env' failed: no permission",
            "open …: no permission",
        ),
        ("open `.env`: no permission", "open …: no permission"),
        (
            r"cannot read C:\Users\Me My\keys.txt: Access is denied.",
            "cannot read …: Access is denied.",
        ),
        (
            r#"cannot read "C:\Users\Me My\keys.txt" (os error 5)"#,
            "cannot read …",
        ),
        (r"\\server\share\x: gone", "…: gone"),
        ("no path in here", "no path in here"),
    ] {
        assert_eq!(without_paths(why), expected);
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
            let policy = match (somebody, access) {
                (false, _) => json!("never"),
                // For a plan it may ask for folders to read in, and `beyond` refuses all else.
                (true, DelegateAccess::ReadOnly) => json!({"granular": {
                    "sandbox_approval": false,
                    "rules": false,
                    "skill_approval": false,
                    "request_permissions": true,
                    "mcp_elicitations": false,
                }}),
                (true, _) => json!("on-request"),
            };
            assert_codex_is_held(&settings, access, &policy);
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

/// Without the drive and the backslashes of Windows, which `{:?}` writes twice.
fn as_on_linux(told: String, root: &str) -> String {
    if cfg!(not(windows)) {
        return told.replace(root, "/work");
    }
    let drive = &root[..2];
    let told = told.replace(&root.replace('\\', r"\\"), "/work");
    let told = told.replace(&slashed(Path::new(root)), "/work");
    let told = told.replace(&format!("{drive}/"), "/");
    let told = told.replace(&format!(r#""{drive}\\""#), r#""/""#);
    let in_quotes = told.split('"').map(|part| match part.starts_with("/work") {
        true => part.replace(r"\\", "/"),
        false => part.to_owned(),
    });
    in_quotes.collect::<Vec<_>>().join("\"")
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
            as_on_linux(told, &root)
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
        External(\"codex_permissions(write anywhere on this computer, files with secrets too, use the network, read .env, change anything in /srv/x)\"), \
        Read(\"/work/.env\"), Write(\"/\"), Write(\"/srv/x\"), External(\"more than a rule can allow\")]\n\
        , and to write anywhere on this computer, files with secrets too, use the network, read .env, change anything in /srv/x|"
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
        "codex_permissions {\"network\":{\"enabled\":true},\"fileSystem\":null}\n[External(\"codex_permissions(use the network)\"), External(\"more than a rule can allow\")]\n, with forEver: true|to look"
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
    let outside = tempfile::tempdir().unwrap();
    for access in [DelegateAccess::Ask, DelegateAccess::WorkspaceWrite] {
        for more in [
            json!({"network": {"enabled": true}}),
            json!({"fileSystem": {"read": ["/"]}}),
            json!({"fileSystem": {"write": [dir.path()]}}),
            json!({"fileSystem": {"read": [dir.path()]}}),
            json!({"fileSystem": {"entries": [{"path": {"type": "path", "path": outside.path()}, "access": "write"}]}}),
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

/// Everything that its protocol of 0.179.0 knows, and what it may know later.
#[test]
fn every_place_that_codex_knows_is_asked_for_in_plain_words() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path()).unwrap();
    let show = |access: &str, path: Value| {
        let entries = json!([{"access": access, "path": path}]);
        let asked = json!({"permissions": {"fileSystem": {"entries": entries}}});
        let shown = shown(
            &workspace,
            "item/permissions/requestApproval",
            asked,
            json!([]),
        );
        let (_, subjects) = shown.split_once('\n').unwrap();
        subjects.to_owned()
    };
    let special = |value: Value| json!({"type": "special", "value": value});
    let root = "on this computer, files with secrets too";
    for (access, path, words, is_for_always) in [
        (
            "write",
            special(json!({"kind": "root"})),
            format!("write anywhere {root}"),
            false,
        ),
        (
            "write",
            special(json!("root")),
            format!("write anywhere {root}"),
            false,
        ),
        (
            "write",
            json!({"type": "path", "path": "/"}),
            format!("write anywhere {root}"),
            false,
        ),
        (
            "read",
            special(json!({"kind": "root"})),
            format!("read everything {root}"),
            false,
        ),
        (
            "write",
            special(json!({"kind": "project_roots"})),
            "change anything in the whole project".into(),
            true,
        ),
        (
            "write",
            special(json!({"kind": "project_roots", "subpath": "src"})),
            "change anything in src".into(),
            true,
        ),
        (
            "write",
            special(json!({"kind": "tmpdir"})),
            "change the folder for temporary files".into(),
            true,
        ),
        (
            "write",
            special(json!({"kind": "slash_tmp"})),
            "change anything in /tmp".into(),
            true,
        ),
        (
            "read",
            special(json!({"kind": "minimal"})),
            "read the system's own programs".into(),
            true,
        ),
        (
            "read",
            json!({"type": "glob_pattern", "pattern": "/srv/**/*.sql"}),
            "read everything that matches /srv/\\*\\*/\\*.sql, files with secrets too".into(),
            false,
        ),
    ] {
        let shown = show(access, path.clone());
        let words = format!("External({:?})", format!("codex_permissions({words})"));
        assert!(shown.contains(&words), "{path}: {shown}");
        let is_asked_each_time = shown.contains("more than a rule can allow");
        assert_eq!(is_asked_each_time, !is_for_always, "{path}: {shown}");
    }
    for path in [
        special(json!({"kind": "unknown", "path": "x"})),
        special(json!({"kind": "home"})),
        special(json!({"kind": "root", "of": "server"})),
        special(json!({"kind": "project_roots", "subpath": 5})),
        json!({"type": "path", "path": "/srv", "host": "server"}),
        json!({"type": "path", "path": 5}),
        json!({"type": "disk", "path": "/srv"}),
        json!("/srv"),
    ] {
        let shown = show("write", path.clone());
        let raw = json!({"access": "write", "path": path}).to_string();
        assert!(
            shown.contains(&format!("{:?}", raw).trim_matches('"').replace('*', "\\*")),
            "{raw}: {shown}"
        );
        assert!(shown.contains("more than a rule can allow"), "{shown}");
    }
    assert!(show("own", json!({"type": "path", "path": "/srv"})).contains("have {"));
}

/// Beside each other, with a file with a secret in one of them.
struct Folders {
    home: tempfile::TempDir,
    user: Arc<User>,
}

impl Folders {
    fn new(answers: &[Approval]) -> Self {
        let home = tempfile::tempdir().unwrap();
        for file in [
            "one/a",
            "two/a",
            "other/sub/.env",
            "other/note",
            "plain/note",
        ] {
            let file = home.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "made up").unwrap();
        }
        Self {
            home,
            user: user(answers),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        real_path(self.home.path()).unwrap().join(name)
    }

    fn consent(&self, project: &str, access: DelegateAccess) -> Consent {
        consent(&self.path(project), access, &self.user)
    }

    /// What codex gets, or why not.
    async fn wish(&self, consent: &Consent, files: Value) -> Result<Value, String> {
        let params = json!({"permissions": {"network": null, "fileSystem": files}});
        let method = "item/permissions/requestApproval";
        let question = ask::read(method, &params, None, &consent.workspace).unwrap();
        let holds = question.holds(&[], &consent.workspace);
        holds.map_err(|barred| barred.why)?;
        match question.put(consent).await {
            Reply::Yes { answer, .. } => Ok(answer["permissions"]["fileSystem"].clone()),
            Reply::No { why, .. } => Err(why),
            Reply::Barred(barred) => Err(barred.why.into()),
        }
    }

    fn asked(&self) -> Vec<String> {
        let mut asked = self.user.asked.lock().unwrap();
        let home = slashed(&self.path(""));
        let told = asked.drain(..).map(|wish| wish.told().replace(&home, "~/"));
        told.collect()
    }
}

#[tokio::test]
async fn a_folder_is_opened_without_its_files_that_hold_secrets() {
    let folders = Folders::new(&[Approval::Once, Approval::Once, Approval::Once]);
    let consent = folders.consent("one", DelegateAccess::Ask);
    let other = folders.path("other");
    let got = folders.wish(&consent, json!({"read": [other], "write": null}));
    let got = got.await.unwrap();
    assert_eq!(got["read"], Value::Null);
    let entries = got["entries"].as_array().unwrap();
    let path = |path: &Path| json!({"type": "path", "path": path});
    assert_eq!(entries[0], json!({"access": "read", "path": path(&other)}));
    let env = format!("{}/**/.env", slashed(&other));
    let env = json!({"access": "deny", "path": {"type": "glob_pattern", "pattern": env}});
    assert!(entries.contains(&env), "{got}");
    // Codex tells its model what it got.
    assert!(!got.to_string().contains("sub"), "{got}");
    assert_eq!(
        folders.asked(),
        [
            "codex_permissions: read ~/other, which is outside the project, without its files that hold secrets, until it has answered"
        ]
    );

    // Of several each is named.
    let several = json!({"entries": [
        {"access": "read", "path": path(&folders.path("plain"))},
        {"access": "read", "path": path(&other)},
    ]});
    folders.wish(&consent, several).await.unwrap();
    let asked = folders.asked().remove(0);
    assert!(
        asked.contains("in all to read ~/other, read ~/plain"),
        "{asked}"
    );

    folders
        .wish(&consent, json!({"write": [other]}))
        .await
        .unwrap();
    let asked = folders.asked().remove(0);
    assert!(
        asked.contains("change anything in ~/other, without its files"),
        "{asked}"
    );
}

#[tokio::test]
async fn a_folder_that_cannot_be_opened_in_part_stays_closed_without_a_name() {
    let folders = Folders::new(&[]);
    // A name with a secret that codex knows no pattern for, and one that only a rule closes.
    std::fs::write(folders.path("plain/.env.zebra"), "made up").unwrap();
    std::fs::create_dir_all(folders.path("ruled/quagga")).unwrap();
    std::fs::write(folders.path("ruled/quagga/x"), "made up").unwrap();
    let mut consent = folders.consent("one", DelegateAccess::WorkspaceWrite);
    let rule = format!("read({}/**)", folders.path("ruled/quagga").display());
    consent.policy.rules.deny = vec![rule];
    for folder in [folders.path("plain"), folders.path("ruled")] {
        for access in ["read", "write"] {
            let why = folders.wish(&consent, json!({access: [folder]})).await;
            let why = why.unwrap_err();
            assert!(why.contains("A smaller folder in it"), "{why}");
            assert!(!why.contains("zebra") && !why.contains("quagga"), "{why}");
        }
    }
    assert!(folders.asked().is_empty());
}

/// Measured with 0.179.0: codex follows a link anew for each command, and drops what we close behind it.
#[cfg(unix)]
#[test]
fn only_what_nobody_can_turn_into_a_link_is_opened() {
    let folders = Folders::new(&[]);
    let link = |to: &str, at: &str| {
        std::os::unix::fs::symlink(folders.path(to), folders.path(at)).unwrap();
    };
    link("other", "link");
    std::fs::create_dir(folders.path("one/.git")).unwrap();
    let project = Workspace::at(folders.path("one")).unwrap();
    let holds = |writable: &[&str], files: Value| {
        let params = json!({"permissions": {"fileSystem": files}});
        let method = "item/permissions/requestApproval";
        let question = ask::read(method, &params, None, &project).unwrap();
        let writable: Vec<_> = writable.iter().map(|open| folders.path(open)).collect();
        let held = question.holds(&writable, &project);
        held.err().map(|barred| barred.why)
    };
    let one = |access: &str, path: &str| json!({access: [folders.path(path)]});
    for access in ["read", "write"] {
        for by_link in ["link", "link/sub", "one/../other"] {
            assert_eq!(holds(&[], one(access, by_link)), Some(files::IS_LINK));
        }
        for itself in ["other", "other/sub", "one", "not-there"] {
            assert_eq!(holds(&[], one(access, itself)), None, "{access} {itself}");
        }
    }

    // Codex's own programs could swap these for a link once there is a yes.
    for (open, path, expected) in [
        ("one", "one/a", Some(files::IS_IN_OPEN)),
        ("one", "one/src/deep", Some(files::IS_IN_OPEN)),
        ("other/sub", "other", Some(files::HAS_OPEN)),
        ("other", "other", None),
        ("other", "plain", None),
        // One that begins with the same letters is another folder.
        ("other", "other-too", None),
        // It could make this one itself, as a link.
        ("one", "one/.agents", Some(files::IS_IN_OPEN)),
        ("one", "one/.git/hooks", Some(files::IS_IN_OPEN)),
    ] {
        assert_eq!(
            holds(&[open], one("write", path)),
            expected,
            "{open} {path}"
        );
        // Then codex notices the link itself.
        assert_eq!(holds(&[open], one("read", path)), None, "{open} {path}");
    }
    let is_kept = cfg!(target_os = "linux");
    let git = holds(&["one"], one("write", "one/.git"));
    assert_eq!(git, (!is_kept).then_some(files::IS_IN_OPEN));
    // Both in one wish.
    let both = json!({"write": [folders.path("other/sub"), folders.path("other")]});
    assert_eq!(holds(&[], both), Some(files::IS_IN_OPEN));
}

/// Its answer to the wish of a folder, what the user reads and what codex's model reads.
#[cfg(unix)]
async fn asked_for(folder: &Path, approver: Option<Arc<dyn Approver>>) -> (Value, String, String) {
    let script = r#"
        tell '{"id":60,"method":"item/permissions/requestApproval","params":{"threadId":"thread-1","turnId":"turn-1","itemId":"p","cwd":"/","permissions":{"network":null,"fileSystem":{"read":["FOLDER"],"write":null}}}}'
        hear; hear
        says done; ends completed; hear"#;
    let script = script.replace("FOLDER", folder.to_str().unwrap());
    let stage = Stage::working(&script, &[]);
    let mut task = stage.task(DelegateAccess::Ask);
    if let (Some(approver), Some(consent)) = (approver, &mut task.consent) {
        consent.approver = approver;
    }
    let (result, events) = stage.try_run(task).await;
    assert_eq!(result.unwrap().status, DelegateStatus::Completed);
    let steers = stage.requests("turn/steer");
    let steer = steers[0]["params"]["input"][0]["text"].as_str().unwrap();
    let answer = stage.answer(60).unwrap()["result"].clone();
    (answer, notices(&events).join("\n"), steer.to_owned())
}

#[cfg(unix)]
#[tokio::test]
async fn the_user_reads_what_was_refused_and_why_and_the_model_only_why() {
    let folders = Folders::new(&[]);
    std::os::unix::fs::symlink(folders.path("other"), folders.path("link")).unwrap();
    let (answer, told, steer) = asked_for(&folders.path("link"), None).await;
    assert_eq!(answer, json!({"permissions": {}, "scope": "turn"}));
    let other = folders.path("other").display().to_string();
    let line = format!("codex: `read {other}` was refused. {}", files::IS_LINK);
    assert_eq!(told.lines().next(), Some(line.as_str()));
    // Where the link leads is the user's own matter.
    assert_eq!(
        steer,
        format!("What you asked for was not allowed. {}", files::IS_LINK)
    );
}

/// Swaps the folder while the question is open, and says yes.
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
    let folders = Folders::new(&[]);
    let folder = folders.path("plain");
    let to = folders.path("other");
    let swaps = Arc::new(Swaps {
        folder: folder.clone(),
        to,
    });
    let (answer, told, _) = asked_for(&folder, Some(swaps)).await;
    assert_eq!(answer, json!({"permissions": {}, "scope": "turn"}));
    assert!(
        told.contains("was refused") && told.contains(files::IS_LINK),
        "{told}"
    );
}

/// Only what it is called is looked at here, nothing in it.
#[test]
fn home_and_all_above_it_is_asked_for_every_time() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path()).unwrap();
    let home = crate::workspace::real_path(dirs::home_dir().unwrap()).unwrap();
    for (folder, every_time) in [
        (home.as_path(), true),
        (home.parent().unwrap(), true),
        (Path::new("/"), true),
        (&home.join("no such folder"), false),
    ] {
        for access in ["read", "write"] {
            let shown = shown(
                &workspace,
                "item/permissions/requestApproval",
                json!({"permissions": {"fileSystem": {access: [folder]}}}),
                json!([]),
            );
            let is_asked = shown.contains("more than a rule can allow");
            assert_eq!(is_asked, every_time, "{shown}");
        }
    }
}

/// Measured with 0.179.0: `bwrap: Can't create file /.git`, for each command after it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn what_would_stop_every_command_is_refused() {
    let folders = Folders::new(&[]);
    // Root may write everywhere.
    if files::can_be_written(Path::new("/")) {
        return;
    }
    let consent = folders.consent("one", DelegateAccess::WorkspaceWrite);
    let why = folders.wish(&consent, json!({"write": ["/"]})).await;
    assert!(why.unwrap_err().contains("cannot write there"));
    assert!(folders.asked().is_empty());
}

#[tokio::test]
async fn while_it_plans_codex_may_ask_to_read_a_folder_and_for_nothing_else() {
    let folders = Folders::new(&[Approval::Once]);
    let consent = folders.consent("one", DelegateAccess::ReadOnly);
    let other = folders.path("other");
    assert!(
        folders
            .wish(&consent, json!({"read": [other]}))
            .await
            .is_ok()
    );
    assert_eq!(folders.asked().len(), 1);
    for more in [
        json!({"write": [other]}),
        json!({"read": [other], "write": [folders.path("plain")]}),
        json!({"write": [folders.path("one")]}),
        json!({"read": ["/"]}),
    ] {
        assert!(
            folders.wish(&consent, more.clone()).await.is_err(),
            "{more}"
        );
    }
    assert!(folders.asked().is_empty());
}

#[tokio::test]
async fn an_always_for_a_folder_stays_with_the_project() {
    let folders = Folders::new(&[]);
    let data = folders.path("data");
    let wish = json!({"read": [folders.path("other")]});
    let chat = |project: &str| {
        let mut consent = folders.consent(project, DelegateAccess::Ask);
        consent.saved = Some(Saved::in_folder(&data, &consent.workspace, true));
        consent.load_saved();
        consent
    };
    let answer = |answer: Approval| folders.user.answers.lock().unwrap().push_back(answer);
    let rule = format!("read({})", slashed(&folders.path("other")));
    answer(Approval::Always(rule.clone()));
    folders.wish(&chat("one"), wish.clone()).await.unwrap();
    let asked = folders.user.asked.lock().unwrap().pop().unwrap();
    assert_eq!(asked.rule, rule);
    assert!(matches!(asked.lasts, Lasts::ForGood));

    // A later chat in the same project, and what stays closed stays closed there too.
    let got = folders.wish(&chat("one"), wish.clone()).await.unwrap();
    assert!(got.to_string().contains("/**/.env"), "{got}");
    assert!(folders.asked().is_empty());
    // It is for reading, and for this folder.
    for other in [
        json!({"write": [folders.path("other")]}),
        json!({"read": [folders.path("plain")]}),
    ] {
        answer(Approval::Deny("no".into()));
        assert!(folders.wish(&chat("one"), other).await.is_err());
        assert_eq!(folders.asked().len(), 1);
    }
    answer(Approval::Deny("no".into()));
    assert!(folders.wish(&chat("two"), wish).await.is_err());
    assert_eq!(folders.asked().len(), 1);
}

#[tokio::test]
async fn an_always_for_more_rights_is_for_exactly_these() {
    let dir = tempfile::tempdir().unwrap();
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
        "codex_permissions: use the network, until it has answered. It says: npm needs it";
    assert_eq!(wish.told(), sentence);
    // The same again is settled, and anything else is a new question.
    assert!(ask(None, network).await.0);
    let no = || Some(Approval::Deny(BARE_NO.into()));
    let more = json!({"network": {"enabled": true}, "fileSystem": {"write": [dir.path()]}});
    let (yes, wish) = ask(no(), more).await;
    assert!(!yes);
    let wish = wish.unwrap().reason;
    assert!(
        wish.contains("use the network, change anything in the whole project"),
        "{wish}"
    );
    // Rules that say no hold, without a question.
    let secret = json!({"fileSystem": {"read": [dir.path().join(".env")]}});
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
            Reply::No { .. } | Reply::Barred(_) => Value::Null,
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

#[tokio::test]
async fn pictures_go_along_with_the_task() {
    let stage = Stage::working("says ok\nends completed\nhear", &[]);
    let mut task = stage.task(DelegateAccess::Ask);
    task.enclosed = vec![Enclosed {
        path: "/p/a.png".into(),
        mime: "image/png".into(),
    }];
    stage.try_run(task).await.0.unwrap();
    let [start] = &stage.requests("turn/start")[..] else {
        panic!("{:?}", stage.heard());
    };
    let input = &start["params"]["input"];
    assert_eq!(input[0]["type"], "text");
    assert_eq!(input[1], json!({"type": "localImage", "path": "/p/a.png"}));
}
