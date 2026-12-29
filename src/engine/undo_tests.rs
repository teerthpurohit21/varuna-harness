//! Going back in a conversation and forward again: the files, the chat and everybody who reads it.

use std::sync::Mutex as StdMutex;

use super::tests::{
    Bench, Script, assert_ledger_closed, bench, call, fails, order, say, start, test_config, warned,
};
use super::*;
use crate::BackendErrorKind;
use crate::permissions::{Approval, Wish};
use crate::protocol::{AgentBackend, Delegation, DelegationResult};
use tokio::sync::mpsc::unbounded_channel;

fn write(path: &str, content: &str) -> Script {
    call("write", json!({"path": path, "content": content}))
}

async fn turns(b: &mut Bench, messages: &[&str]) {
    for message in messages {
        let done = b.engine.turn(message, &CancellationToken::new()).await;
        done.unwrap();
    }
}

fn read(b: &Bench, file: &str) -> String {
    std::fs::read_to_string(b.dir.path().join(file)).unwrap_or_default()
}

/// Everything the model is sent next.
fn chat(engine: &Engine) -> String {
    context::transcript(&engine.messages, 100_000)
}

/// The same session, opened again.
async fn reopened(b: Bench, script: Vec<Script>) -> Bench {
    let Bench { dir, engine, seen } = b;
    let id = Some(engine.session.id().to_owned());
    drop(engine);
    let engine = start(
        dir.path(),
        test_config(),
        script,
        vec![],
        &seen,
        id,
        100_000,
    )
    .await;
    Bench { dir, engine, seen }
}

/// Three messages, of which the first two wrote a file and the last one only got an answer.
async fn three() -> Bench {
    let script = vec![
        write("b.txt", "one"),
        say("wrote ONE"),
        call("edit", json!({"path": "b.txt", "old": "one", "new": "two"})),
        say("wrote TWO"),
        say("just THREE"),
        say("and on"),
        say("and on"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    turns(&mut b, &["first", "second", "third"]).await;
    b
}

#[tokio::test]
async fn undo_takes_back_the_last_message_with_its_files_and_returns_it() {
    let mut b = three().await;
    let undone = b.engine.undo(None).await.unwrap();
    assert_eq!(
        undone.message.as_ref().map(|m| m.said.as_str()),
        Some("third")
    );
    assert_eq!(read(&b, "b.txt"), "two");
    let undone = b.engine.undo(None).await.unwrap();
    assert_eq!(
        undone.message.as_ref().map(|m| m.said.as_str()),
        Some("second")
    );
    assert_eq!(read(&b, "b.txt"), "one");
    let left = chat(&b.engine);
    assert!(left.contains("wrote ONE"), "{left}");
    assert!(!left.contains("second") && !left.contains("TWO") && !left.contains("undid"));

    // Nobody who reads the chat later knows of it either.
    let mut b = reopened(b, vec![say("fine")]).await;
    assert_eq!(chat(&b.engine), left);
    turns(&mut b, &["other"]).await;
    let request = b.seen.lock().unwrap().last().unwrap().clone();
    let sent = context::transcript(&request.messages, 100_000);
    assert!(sent.contains("other") && !sent.contains("TWO"), "{sent}");
    assert_ledger_closed(&b.engine);

    b.engine.undo(None).await.unwrap();
    let undone = b.engine.undo(None).await.unwrap();
    assert_eq!(
        undone.message.as_ref().map(|m| m.said.as_str()),
        Some("first")
    );
    assert!(!b.dir.path().join("b.txt").exists());
    assert!(b.engine.messages.is_empty());
    let nothing = b.engine.undo(None).await.unwrap_err().to_string();
    assert!(nothing.contains("no message"), "{nothing}");
}

#[tokio::test]
async fn redo_goes_forward_step_by_step_until_something_new_is_sent() {
    let mut b = three().await;
    let whole = chat(&b.engine);
    for _ in 0..3 {
        b.engine.undo(None).await.unwrap();
    }
    assert!(!b.dir.path().join("b.txt").exists());
    b.engine.redo().await.unwrap();
    assert_eq!(read(&b, "b.txt"), "one");
    // It also works after a restart.
    let mut b = reopened(b, vec![say("new way")]).await;
    b.engine.redo().await.unwrap();
    b.engine.redo().await.unwrap();
    assert_eq!(read(&b, "b.txt"), "two");
    assert_eq!(chat(&b.engine), whole);
    assert!(b.engine.redo().await.is_err());

    b.engine.undo(None).await.unwrap();
    turns(&mut b, &["something new"]).await;
    let error = b.engine.redo().await.unwrap_err().to_string();
    assert!(error.contains("nothing to bring back"), "{error}");
    assert!(!chat(&b.engine).contains("THREE"));
}

#[tokio::test]
async fn an_earlier_message_can_be_picked_with_its_files_or_without() {
    let mut b = three().await;
    let list = b.engine.earlier();
    let said: Vec<_> = list.iter().map(|m| (m.said.as_str(), m.changed)).collect();
    assert_eq!(said, [("first", true), ("second", true), ("third", false)]);

    let undone = b.engine.back_to(list[1].at, false).await.unwrap();
    assert_eq!(
        undone.message.as_ref().map(|m| m.said.as_str()),
        Some("second")
    );
    assert_eq!((undone.messages, read(&b, "b.txt").as_str()), (2, "two"));
    assert_eq!(b.engine.earlier().len(), 1);
    b.engine.redo().await.unwrap();
    assert_eq!(
        (b.engine.earlier().len(), read(&b, "b.txt").as_str()),
        (3, "two")
    );

    b.engine.back_to(list[0].at, true).await.unwrap();
    assert!(!b.dir.path().join("b.txt").exists());
    // One step went back over all three.
    b.engine.redo().await.unwrap();
    assert_eq!(
        (b.engine.earlier().len(), read(&b, "b.txt").as_str()),
        (3, "two")
    );

    let gone = list[2].at;
    b.engine.undo(None).await.unwrap();
    assert!(b.engine.back_to(gone, true).await.is_err());
}

#[tokio::test]
async fn the_users_own_later_edits_stay_and_are_named_both_ways() {
    let script = vec![
        write("b.txt", "by the model"),
        write("c.txt", "by the model"),
        say("ok"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    turns(&mut b, &["write"]).await;
    let put = |file: &str, text: &str| std::fs::write(b.dir.path().join(file), text).unwrap();
    put("b.txt", "mine");
    put("mine.txt", "mine");
    let undone = b.engine.undo(None).await.unwrap().told("undo");
    assert_eq!(read(&b, "b.txt"), "mine");
    assert_eq!(read(&b, "mine.txt"), "mine");
    assert!(!b.dir.path().join("c.txt").exists());
    assert!(
        undone.contains("b.txt") && undone.contains("since"),
        "{undone}"
    );
    assert!(!undone.contains("mine.txt"), "{undone}");

    put("c.txt", "mine too");
    let again = b.engine.redo().await.unwrap().told("undo");
    assert_eq!(read(&b, "c.txt"), "mine too");
    assert!(
        again.contains("c.txt") && !again.contains("b.txt"),
        "{again}"
    );
    assert!(chat(&b.engine).contains("write"));
}

#[tokio::test]
async fn what_was_taken_back_is_still_paid_for() {
    let mut paid = say("ok");
    let usage = Usage {
        input_tokens: 10,
        ..Usage::default()
    };
    paid.insert(0, Ok(BackendEvent::Usage(usage)));
    let mut b = bench(test_config(), vec![paid], vec![]).await;
    turns(&mut b, &["hello"]).await;
    let costs = |b: &Bench| {
        let events = b.engine.session.events().iter();
        events.filter(|e| e.kind == "cost_recorded").count()
    };
    assert_eq!(costs(&b), 1);
    let total = b.engine.session.total_cost_usd();
    b.engine.undo(None).await.unwrap();
    assert_eq!((costs(&b), b.engine.session.total_cost_usd()), (1, total));
}

#[tokio::test]
async fn the_list_of_tasks_is_as_it_was_then() {
    let todo = |text: &str| {
        let item = json!({"text": text, "status": "pending"});
        call("todo", json!({"todos": [item]}))
    };
    let script = vec![todo("old"), say("ok"), todo("new"), say("ok")];
    let mut b = bench(test_config(), script, vec![]).await;
    turns(&mut b, &["first", "second"]).await;
    let list = |b: &Bench| {
        let todos = b.engine.todos().into_iter();
        todos.map(|todo| todo.text).collect::<Vec<_>>()
    };
    b.engine.undo(None).await.unwrap();
    assert_eq!(list(&b), ["old"]);
    b.engine.redo().await.unwrap();
    assert_eq!(list(&b), ["new"]);
    let mut b = reopened(b, vec![]).await;
    assert_eq!(list(&b), ["new"], "a session that is opened again");
    b.engine.undo(None).await.unwrap();
    b.engine.undo(None).await.unwrap();
    assert!(list(&b).is_empty());
}

#[tokio::test]
async fn a_message_that_was_stopped_can_be_taken_back() {
    struct Stops(CancellationToken);
    #[async_trait::async_trait]
    impl Approver for Stops {
        async fn approve(&self, _: crate::permissions::Wish) -> crate::permissions::Approval {
            unreachable!("only a question is asked here")
        }
        async fn question(&self, _: Option<&str>, _: &str, _: &[String]) -> Option<String> {
            self.0.cancel();
            std::future::pending().await
        }
    }
    let ask = call(
        "ask",
        json!({"question": "Go on?", "options": ["yes", "no"]}),
    );
    let mut b = bench(test_config(), vec![write("b.txt", "half"), ask], vec![]).await;
    let cancel = CancellationToken::new();
    b.engine.consent.approver = Arc::new(Stops(cancel.clone()));
    let done = b.engine.turn("write", &cancel).await.unwrap();
    assert_eq!(done.stop, Stop::Cancelled);
    assert_eq!(read(&b, "b.txt"), "half");
    let undone = b.engine.undo(None).await.unwrap();
    assert_eq!(
        undone.message.as_ref().map(|m| m.said.as_str()),
        Some("write")
    );
    assert!(!b.dir.path().join("b.txt").exists());
    assert!(b.engine.messages.is_empty());
    assert_ledger_closed(&b.engine);
}

#[tokio::test]
async fn a_message_that_failed_is_not_in_the_way() {
    let script = vec![say("ok"), fails(BackendErrorKind::InvalidRequest)];
    let mut b = bench(test_config(), script, vec![]).await;
    turns(&mut b, &["first"]).await;
    let never = CancellationToken::new();
    b.engine.turn("second", &never).await.unwrap_err();
    let undone = b.engine.undo(None).await.unwrap();
    assert_eq!(
        undone.message.as_ref().map(|m| m.said.as_str()),
        Some("first")
    );
}

#[tokio::test]
async fn a_question_of_varuna_that_was_dropped_is_no_message_of_the_user() {
    let mut b = three().await;
    let dropped = json!({"text": "Did that fail before your change?"});
    b.engine.session.append("message_dropped", dropped).unwrap();
    let said = b.engine.earlier();
    let said: Vec<&str> = said.iter().map(|m| m.said.as_str()).collect();
    assert_eq!(said, ["first", "second", "third"]);
}

#[tokio::test]
async fn a_file_that_only_the_undone_part_has_read_is_read_again_before_it_is_changed() {
    let edit = || {
        call(
            "edit",
            json!({"path": "a.txt", "old": "hello", "new": "bye"}),
        )
    };
    let script = vec![
        call("read", json!({"path": "a.txt"})),
        say("ok"),
        edit(),
        say("ok"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    std::fs::write(b.dir.path().join("a.txt"), "hello").unwrap();
    turns(&mut b, &["read it"]).await;
    b.engine.undo(None).await.unwrap();
    turns(&mut b, &["change it"]).await;
    assert_eq!(read(&b, "a.txt"), "hello");
    assert!(chat(&b.engine).contains("Read a.txt before changing it."));
}

#[tokio::test]
async fn files_without_an_undo_point_are_said_to_stay() {
    let mut b = bench(test_config(), vec![write("b.txt", "b"), say("ok")], vec![]).await;
    // Git cannot make its repository there.
    std::fs::write(b.dir.path().join(".varuna/checkpoints"), "").unwrap();
    turns(&mut b, &["write"]).await;
    let undone = b.engine.undo(None).await.unwrap().told("undo");
    assert_eq!(read(&b, "b.txt"), "b");
    assert!(undone.contains("no undo point"), "{undone}");
    assert!(b.engine.messages.is_empty());
}

#[tokio::test]
async fn what_the_user_typed_comes_back_and_not_what_was_made_of_it() {
    let mut b = bench(test_config(), vec![say("ok"), say("ok")], vec![]).await;
    b.engine.pending_context = Some("from a hook".into());
    b.engine.typed("/tidy up");
    let never = CancellationToken::new();
    b.engine
        .follow("A long text of a skill", &never)
        .await
        .unwrap();
    assert!(chat(&b.engine).contains("from a hook"));
    let undone = b.engine.undo(None).await.unwrap();
    assert_eq!(
        undone.message.as_ref().map(|m| m.said.as_str()),
        Some("/tidy up")
    );
    // The next message is the first one again, and that is the one which gets it.
    turns(&mut b, &["hello"]).await;
    assert!(chat(&b.engine).contains("from a hook"));
    let undone = b.engine.undo(None).await.unwrap();
    assert_eq!(
        undone.message.as_ref().map(|m| m.said.as_str()),
        Some("hello")
    );
}

#[tokio::test]
async fn a_plan_waits_for_its_yes_again() {
    let mut config = test_config();
    config.require_plan = true;
    let script = vec![say("1. write b"), write("b.txt", "b"), say("done")];
    let mut b = bench(config, script, vec![]).await;
    turns(&mut b, &["plan it"]).await;
    let plan = b.engine.open_plan();
    assert_eq!(plan.as_deref(), Some("1. write b"));
    b.engine.approve_plan(&plan.unwrap()).unwrap();
    assert_eq!(b.engine.open_plan(), None);
    turns(&mut b, &["carry it out"]).await;
    assert_eq!(read(&b, "b.txt"), "b");

    b.engine.undo(None).await.unwrap();
    assert!(b.engine.policy.plan_pending);
    assert_eq!(b.engine.open_plan().as_deref(), Some("1. write b"));
    b.engine.redo().await.unwrap();
    assert!(!b.engine.policy.plan_pending);
    b.engine.undo(None).await.unwrap();
    b.engine.undo(None).await.unwrap();
    assert_eq!(b.engine.open_plan(), None);
}

#[tokio::test]
async fn a_yes_to_a_plan_that_came_with_the_project_is_asked_for_again() {
    let mut config = test_config();
    config.require_plan = true;
    let mut b = bench(config.clone(), vec![say("1. write b")], vec![]).await;
    turns(&mut b, &["plan it"]).await;
    b.engine.approve_plan("1. write b").unwrap();
    let Bench { dir, engine, seen } = b;
    let id = engine.session.id().to_owned();
    drop(engine);
    for args in [
        &["init", "--quiet"][..],
        &["add", "--force", ".varuna/sessions"],
    ] {
        crate::vcs::git::run(dir.path(), args).await.unwrap();
    }

    let script = vec![say("fine")];
    let resume = Some(id);
    let engine = start(dir.path(), config, script, vec![], &seen, resume, 100_000).await;
    let mut b = Bench { dir, engine, seen };
    assert!(b.engine.policy.plan_pending);
    assert_eq!(b.engine.open_plan().as_deref(), Some("1. write b"));
    b.engine.approve_plan("1. write b").unwrap();
    assert_eq!(b.engine.open_plan(), None);
    // The user's own yes is found again when they go back and forward.
    turns(&mut b, &["carry it out"]).await;
    b.engine.undo(None).await.unwrap();
    b.engine.redo().await.unwrap();
    assert!(!b.engine.policy.plan_pending);
}

/// A user who goes on writing in a file of their own before each yes.
struct Busy(PathBuf);

#[async_trait::async_trait]
impl Approver for Busy {
    async fn approve(&self, _: Wish) -> Approval {
        let text = std::fs::read_to_string(&self.0).unwrap_or_default();
        std::fs::write(&self.0, text + "mine").unwrap();
        Approval::Once
    }
}

#[tokio::test]
async fn undo_takes_no_change_back_that_was_not_told_when_somebody_else_may_have_made_it() {
    let command = call("bash", json!({"command": "sh -c 'echo made > made.txt'"}));
    let cases = [
        (write("b.txt", "b"), &["mine.txt"][..]),
        (command, &["made.txt", "mine.txt"]),
    ];
    for (step, told) in cases {
        // What the user wrote before the first change is not taken back at all.
        let script = vec![write("c.txt", "c"), step, say("done")];
        let mut b = bench(test_config(), script, vec![]).await;
        b.engine.set_mode(Mode::Ask);
        b.engine.consent.approver = Arc::new(Busy(b.dir.path().join("mine.txt")));
        let (sender, mut events) = unbounded_channel();
        b.engine.live = LiveSink::new(sender);
        turns(&mut b, &["do it"]).await;
        assert_eq!(warned(&mut events), told);
        b.engine.undo(None).await.unwrap();
        assert_eq!(read(&b, "mine.txt"), "mine");
    }
}

/// Changes `b.txt`, and says so with an event that ends like this.
struct Editor(Option<Outcome>);

#[async_trait::async_trait]
impl AgentBackend for Editor {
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
        let file = task.workdir.join("b.txt");
        std::fs::write(&file, "b").unwrap();
        if let Some(outcome) = self.0 {
            live.send(LiveEvent::ToolStart {
                call: ToolCall {
                    id: "1".into(),
                    name: "Edit".into(),
                    arguments: json!({"file_path": file}),
                },
            });
            let result = synthetic("1", outcome, "");
            live.send(LiveEvent::ToolEnd { result });
        }
        Ok(DelegationResult {
            agent: "claude".into(),
            status: DelegateStatus::Completed,
            summary: "done".into(),
            session_ref: None,
            usage: None,
            exit_code: Some(0),
            lost: false,
            trace_path: None,
        })
    }
}

#[tokio::test]
async fn a_file_that_an_agent_does_not_say_it_changed_may_be_the_users() {
    // After a no, the user may have made the change themselves.
    let cases = [
        (Some(Outcome::Success), &[][..]),
        (Some(Outcome::Denied), &["b.txt"]),
        (None, &["b.txt"]),
    ];
    for (outcome, told) in cases {
        let mut config = test_config();
        config.permissions.allow = vec!["agent".into()];
        let mut b = bench(config, vec![], vec![]).await;
        let (sender, mut events) = unbounded_channel();
        b.engine.live = LiveSink::new(sender);
        let (agent, never) = (Arc::new(Editor(outcome)), CancellationToken::new());
        let turn = b.engine.work_of(agent, order("claude", "do it"), &never);
        turn.await.unwrap();
        b.engine.note_changes().await.unwrap();
        b.engine.warn_of_others();
        assert_eq!(warned(&mut events), told, "{outcome:?}");
    }
}

/// Answers and keeps what it was given.
#[derive(Default)]
struct Agent(StdMutex<Vec<Delegation>>);

#[async_trait::async_trait]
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
        task: Delegation,
        _: LiveSink,
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        std::fs::write(task.workdir.join("b.txt"), &task.objective).unwrap();
        let mut tasks = self.0.lock().unwrap();
        tasks.push(task);
        Ok(DelegationResult {
            agent: "claude".into(),
            status: DelegateStatus::Completed,
            summary: format!("answer {}", tasks.len()),
            session_ref: Some(format!("s{}", tasks.len())),
            lost: false,
            usage: None,
            exit_code: Some(0),
            trace_path: None,
        })
    }
}

#[tokio::test]
async fn a_vendors_agent_does_not_remember_what_was_taken_back() {
    let mut config = test_config();
    config.permissions.allow = vec!["agent".into()];
    let mut b = bench(config, vec![], vec![]).await;
    let agent = Arc::new(Agent::default());
    let never = CancellationToken::new();
    for objective in ["fix the settings page", "second"] {
        b.engine.goal = objective.into();
        let turn = b
            .engine
            .work_of(agent.clone(), order("claude", objective), &never);
        turn.await.unwrap();
        b.engine.session.append("turn_ended", json!({})).unwrap();
        b.engine.note_changes().await.unwrap();
        b.engine.checkpoint = None;
    }
    let last = |what: &dyn Fn(&Delegation) -> String| what(agent.0.lock().unwrap().last().unwrap());
    assert_eq!(last(&|task| format!("{:?}", task.resume)), "Some(\"s1\")");

    b.engine.undo(None).await.unwrap();
    assert_eq!(read(&b, "b.txt"), "fix the settings page");
    for restarted in [false, true] {
        if restarted {
            b = reopened(b, vec![]).await;
            b.engine.policy.rules.allow = vec!["agent".into()];
        }
        b.engine.goal = "other".into();
        let (sessions, chat) = (
            &b.engine.agent_sessions,
            b.engine.chat_since(Some("claude")),
        );
        assert!(sessions.is_empty(), "{sessions:?}");
        let chat = chat.unwrap();
        assert!(chat.contains("fix the settings page") && chat.contains("answer 1"));
        assert!(
            !chat.contains("second") && !chat.contains("answer 2"),
            "{chat}"
        );
        // The rules that it had read are for the whole chat.
        assert_eq!(b.engine.skills_for("claude").1, ["frontend"]);
    }

    // As long as nothing new was said, it can go on where it was.
    b.engine.redo().await.unwrap();
    assert_eq!(b.engine.agent_sessions["claude"], "s2");
    b.engine.undo(None).await.unwrap();
    let turn = b
        .engine
        .work_of(agent.clone(), order("claude", "other"), &never);
    turn.await.unwrap();
    assert_eq!(last(&|task| format!("{:?}", task.resume)), "None");
    assert_eq!(b.engine.agent_sessions["claude"], "s3");
    let b = reopened(b, vec![]).await;
    assert_eq!(b.engine.agent_sessions["claude"], "s3");
}

#[tokio::test]
async fn a_change_whose_end_could_not_be_saved_stays_and_is_named() {
    let mut config = test_config();
    config.permissions.allow = vec!["agent".into()];
    let mut b = bench(config, vec![], vec![]).await;
    let never = CancellationToken::new();
    let agent = Arc::new(Agent::default());
    let turn = b.engine.work_of(agent, order("claude", "write"), &never);
    turn.await.unwrap();
    let state = b.dir.path().join(".varuna");
    let (there, away) = (state.join("checkpoints"), state.join("away"));
    std::fs::rename(&there, &away).unwrap();
    std::fs::write(&there, "").unwrap();
    b.engine.note_changes().await.unwrap();
    b.engine.session.append("turn_ended", json!({})).unwrap();
    std::fs::remove_file(&there).unwrap();
    std::fs::rename(&away, &there).unwrap();

    let undone = b.engine.undo(None).await.unwrap().told("undo");
    assert_eq!(read(&b, "b.txt"), "write");
    assert!(undone.contains("They stay: b.txt"), "{undone}");
}

#[tokio::test]
async fn a_change_that_the_model_took_back_itself_is_none() {
    let mut config = test_config();
    config.permissions.allow.push("bash".into());
    config.verify.test = Some("test ! -e b.txt".into());
    let script = vec![
        write("b.txt", "b"),
        say("done"),
        call("bash", json!({"command": "rm b.txt"})),
        say("done"),
    ];
    let mut b = bench(config, script, vec![]).await;
    turns(&mut b, &["try it"]).await;
    let [message] = &b.engine.earlier()[..] else {
        panic!("{:?}", b.engine.earlier())
    };
    assert!(!message.changed);
}
