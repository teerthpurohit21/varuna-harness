use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use async_trait::async_trait;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::{Notify, Semaphore};

use super::*;
use crate::config::{Mode, PermissionConfig};
use crate::permissions::{DenyAll, ForGood};
use crate::protocol::LiveEvent;

const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Answers in turn, each one as soon as there is a permit for it.
struct User {
    answers: Mutex<VecDeque<Approval>>,
    may_answer: Semaphore,
    asked: Mutex<Vec<String>>,
    was_asked: Notify,
    open: AtomicUsize,
}

impl User {
    fn new(answers: &[Approval]) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.iter().cloned().collect()),
            may_answer: Semaphore::new(0),
            asked: Mutex::default(),
            was_asked: Notify::new(),
            open: AtomicUsize::new(0),
        })
    }

    fn ready(answers: &[Approval]) -> Arc<Self> {
        let user = Self::new(answers);
        user.may_answer.add_permits(answers.len());
        user
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl Approver for User {
    async fn approve(&self, _: &ToolCall, reason: &str, _: &str) -> Approval {
        self.asked.lock().unwrap().push(reason.into());
        assert_eq!(self.open.fetch_add(1, SeqCst), 0, "two questions at once");
        self.was_asked.notify_one();
        let answer = tokio::time::timeout(LIMIT, self.may_answer.acquire()).await;
        answer.expect("one question too many").unwrap().forget();
        self.open.fetch_sub(1, SeqCst);
        self.answers.lock().unwrap().pop_front().unwrap()
    }
}

/// Lets a test hold on to the user it asks.
struct Asks(Arc<User>);

#[async_trait]
impl Approver for Asks {
    async fn approve(&self, call: &ToolCall, reason: &str, rule: &str) -> Approval {
        self.0.approve(call, reason, rule).await
    }
}

struct Desk {
    _files: [tempfile::TempDir; 2],
    consent: Consent,
    records: UnboundedReceiver<Value>,
    events: UnboundedReceiver<LiveEvent>,
}

impl Desk {
    fn new(approver: Arc<dyn Approver>, rules: PermissionConfig) -> Self {
        let files = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let workspace = Workspace::at(files[0].path()).unwrap();
        let (records, decided) = unbounded_channel();
        let (live, events) = unbounded_channel();
        let consent = Consent {
            policy: Policy::new(Mode::Ask, rules, false),
            saved: Some(Saved::in_folder(files[1].path(), &workspace, true)),
            workspace,
            original: None,
            who: None,
            approver,
            turn: Arc::default(),
            records,
            live: LiveSink::new(live),
        };
        Self {
            _files: files,
            consent,
            records: decided,
            events,
        }
    }

    fn kept(&self) -> Vec<String> {
        self.consent.saved.as_ref().unwrap().rules().unwrap()
    }

    fn told(&mut self) -> Vec<String> {
        let mut told = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if let LiveEvent::Notice { text } = event {
                told.push(text);
            }
        }
        told
    }
}

async fn run(consent: &Consent, command: &str) -> Result<(), String> {
    wants(consent, "bash", Subject::Exec(command.into())).await
}

async fn wants(consent: &Consent, tool: &str, subject: Subject) -> Result<(), String> {
    let call = ToolCall {
        id: "1".into(),
        name: tool.into(),
        arguments: json!({}),
    };
    let request = Request {
        call: &call,
        subjects: &[subject],
        more: "",
    };
    consent.decide(&request).await
}

fn always(rule: &str) -> Approval {
    Approval::Session(rule.into())
}

#[tokio::test]
async fn always_is_kept_only_when_the_user_was_asked_about_later_chats() {
    let answers = [always("bash(make*)")];
    let user = User::ready(&answers);
    let desk = Desk::new(Arc::new(Asks(user.clone())), PermissionConfig::default());
    run(&desk.consent, "make").await.unwrap();
    run(&desk.consent, "make install").await.unwrap();
    assert_eq!(user.asked().len(), 1);
    assert!(desk.kept().is_empty());

    let user = Arc::new(ForGood(Asks(User::ready(&answers))));
    let desk = Desk::new(user, PermissionConfig::default());
    run(&desk.consent, "make").await.unwrap();
    assert_eq!(desk.kept(), ["bash(make*)"]);
}

#[tokio::test]
async fn once_and_no_are_never_kept() {
    let user = User::ready(&[Approval::Once, Approval::Deny("use tabs".into())]);
    let mut desk = Desk::new(Arc::new(ForGood(Asks(user))), PermissionConfig::default());
    assert_eq!(run(&desk.consent, "make").await, Ok(()));
    assert_eq!(run(&desk.consent, "make").await, Err("use tabs".into()));
    assert!(desk.kept().is_empty());
    let decisions = [(); 2].map(|()| desk.records.try_recv().unwrap()["decision"].clone());
    assert_eq!(decisions, ["approved_once", "denied_by_user"]);
}

#[tokio::test]
async fn what_is_asked_every_time_is_not_kept_and_that_is_said() {
    let ask = PermissionConfig {
        ask: vec!["bash(git push*)".into()],
        ..PermissionConfig::default()
    };
    let user = User::ready(&[always("edit(.mcp.json)"), always("bash(git push*)")]);
    let mut desk = Desk::new(Arc::new(ForGood(Asks(user))), ask);
    let config = desk.consent.workspace.root().join(".mcp.json");
    let write = Subject::Write(config);
    wants(&desk.consent, "edit", write).await.unwrap();
    run(&desk.consent, "git push").await.unwrap();
    assert!(desk.kept().is_empty());
    let told = desk.told();
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told.iter().all(|t| t.contains("asked every time")));
}

#[tokio::test]
async fn an_exact_command_that_changes_such_config_counts_for_this_chat_only() {
    let command = "cp x .mcp.json";
    let user = User::ready(&[always("bash(cp x .mcp.json)")]);
    let mut desk = Desk::new(Arc::new(ForGood(Asks(user))), PermissionConfig::default());
    run(&desk.consent, command).await.unwrap();
    run(&desk.consent, command).await.unwrap();
    assert!(desk.kept().is_empty());
    assert!(desk.told()[0].contains("later chat asks"));
}

#[tokio::test]
async fn a_question_waits_for_the_one_before_it_and_that_answer_can_settle_it() {
    let user = User::new(&[always("bash(make*)"), Approval::Once]);
    let desk = Desk::new(Arc::new(Asks(user.clone())), PermissionConfig::default());
    let named = |who: &str| {
        let (here, live) = (desk.consent.workspace.root(), &desk.consent.live);
        desk.consent.for_helper(who.into(), here, live).unwrap()
    };
    let (claude, model) = (named("claude"), named("local/one"));
    let first = run(&claude, "make");
    let others = async {
        user.was_asked.notified().await;
        let answer = async { user.may_answer.add_permits(2) };
        tokio::join!(run(&model, "make test"), run(&model, "touch x"), answer)
    };
    let (first, (second, third, ())) = tokio::join!(first, others);
    assert_eq!((first, second, third), (Ok(()), Ok(()), Ok(())));
    assert_eq!(
        user.asked(),
        [
            "claude wants to run `make`",
            "local/one wants to run `touch x`"
        ]
    );
}

#[tokio::test]
async fn a_question_that_is_taken_back_lets_the_next_one_through() {
    let user = User::new(&[Approval::Once]);
    let desk = Desk::new(Arc::new(Asks(user.clone())), PermissionConfig::default());
    tokio::select! {
        _ = run(&desk.consent, "make") => panic!("nobody answered"),
        () = user.was_asked.notified() => {}
    }
    user.open.store(0, SeqCst);
    user.may_answer.add_permits(1);
    assert_eq!(run(&desk.consent, "touch x").await, Ok(()));
}

#[tokio::test]
async fn nobody_to_answer_means_no() {
    let desk = Desk::new(Arc::new(DenyAll), PermissionConfig::default());
    assert!(run(&desk.consent, "make").await.is_err());
    assert!(desk.kept().is_empty());
}

#[tokio::test]
async fn an_agent_with_a_copy_reads_the_users_files_by_the_same_rules_and_changes_none() {
    let rules = PermissionConfig {
        deny: vec!["read(private/**)".into()],
        ..PermissionConfig::default()
    };
    let user = User::ready(&[Approval::Deny("no".into())]);
    let desk = Desk::new(Arc::new(Asks(user.clone())), rules);
    let users = desk.consent.workspace.clone();
    let copy = users.root().join(".varuna/copy");
    std::fs::create_dir_all(&copy).unwrap();
    let helper = desk
        .consent
        .for_helper("claude".into(), &copy, &desk.consent.live)
        .unwrap();
    let read = |path: &str| wants(&helper, "Read", Subject::Read(users.root().join(path)));
    assert_eq!(read("a.html").await, Ok(()));
    assert!(read("private/a").await.is_err());
    assert!(read(".env").await.is_err());
    assert!(user.asked().is_empty());
    assert!(read("../elsewhere").await.is_err());
    assert_eq!(user.asked().len(), 1, "that one is outside of both");
    let there = users.root().join("a.html").display().to_string();
    assert!(helper.workspace.resolve(there).is_err());
}
