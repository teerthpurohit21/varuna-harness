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
use crate::workspace::slashed;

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
    async fn approve(&self, Wish { reason, .. }: Wish) -> Approval {
        self.asked.lock().unwrap().push(reason);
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
    async fn approve(&self, wish: Wish) -> Approval {
        self.0.approve(wish).await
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
        says: "",
    };
    consent.decide(&request).await
}

struct Listens(Mutex<Option<Wish>>);

#[async_trait]
impl Approver for Listens {
    async fn approve(&self, wish: Wish) -> Approval {
        *self.0.lock().unwrap() = Some(wish);
        Approval::Once
    }
}

#[tokio::test]
async fn what_an_agent_says_is_kept_apart_from_what_it_would_do() {
    let user = Arc::new(Listens(Mutex::default()));
    let approver = Arc::clone(&user) as Arc<dyn Approver>;
    let mut desk = Desk::new(approver, PermissionConfig::default());
    let call = ToolCall {
        id: "1".into(),
        name: "bash".into(),
        arguments: json!({"command": "make"}),
    };
    let request = Request {
        call: &call,
        subjects: &[Subject::Exec("make".into())],
        more: ", and to use the network",
        says: "it is safe",
    };
    desk.consent.decide(&request).await.unwrap();
    let wish = user.0.lock().unwrap().take().unwrap();
    assert!(!wish.reason.contains("network") && !wish.reason.contains("safe"));
    assert_eq!(wish.more, ", and to use the network");
    assert_eq!(wish.says, "it is safe");
    // The record has all that the user was told.
    let record = desk.records.try_recv().unwrap();
    let told = record["reason"].as_str().unwrap();
    let end = ", and to use the network. It says: it is safe";
    assert!(told.ends_with(end), "{told}");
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

/// Trusts the project while it is asked, as a chat does, and answers with an "always" of this kind.
struct Trusts(fn(String) -> Approval);

#[async_trait]
impl Approver for Trusts {
    async fn approve(&self, wish: Wish) -> Approval {
        let Lasts::OnceTrusted(project) = wish.lasts else {
            panic!("it says {:?}", wish.lasts)
        };
        assert!(project.trust(project.look()).unwrap());
        (self.0)(wish.rule)
    }

    fn lasts(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn trust_during_the_question_keeps_an_always_and_nothing_less() {
    let approvers = [Trusts(Approval::Session), Trusts(Approval::Always)];
    for (approver, kept) in approvers.into_iter().zip([&[][..], &["bash(make)"]]) {
        let mut desk = Desk::new(Arc::new(approver), PermissionConfig::default());
        let data = tempfile::tempdir().unwrap();
        let project = Saved::in_folder(data.path(), &desk.consent.workspace, false);
        desk.consent.saved = Some(project);
        run(&desk.consent, "make").await.unwrap();
        run(&desk.consent, "make").await.unwrap();
        assert_eq!(desk.kept(), kept);
        assert!(desk.told().is_empty());
    }
}

#[tokio::test]
async fn trust_is_not_offered_where_it_would_not_make_an_always_last() {
    let desk = |approver: Arc<dyn Approver>| {
        let mut desk = Desk::new(approver, PermissionConfig::default());
        let project = desk.consent.workspace.clone();
        let saved = Saved::in_folder(desk._files[1].path(), &project, false);
        desk.consent.saved = Some(saved);
        desk
    };
    let lasts = |desk: &Desk, rule: &str, command: &str| {
        let call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: json!({}),
        };
        let subjects = [Subject::Exec(command.into())];
        let consent = &desk.consent;
        consent.lasts(consent.is_for_later(rule, &call, &subjects))
    };
    let asks_for_good = desk(Arc::new(ForGood(DenyAll)));
    let changes_config = ("bash(cp x .mcp.json)", "cp x .mcp.json");
    let kept = lasts(&asks_for_good, "bash(make)", "make");
    assert!(matches!(kept, Lasts::OnceTrusted(_)), "{kept:?}");
    let kept = lasts(&asks_for_good, changes_config.0, changes_config.1);
    assert!(matches!(kept, Lasts::ThisChat), "{kept:?}");
    // An editor that only knows a yes for the session.
    let kept = lasts(&desk(Arc::new(DenyAll)), "bash(make)", "make");
    assert!(matches!(kept, Lasts::ThisChat), "{kept:?}");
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
async fn nobody_is_told_of_a_rule_that_would_not_help() {
    let desk = Desk::new(Arc::new(DenyAll), PermissionConfig::default());
    let config = Subject::Write(desk.consent.workspace.root().join(".mcp.json"));
    let why = wants(&desk.consent, "edit", config).await.unwrap_err();
    assert!(why.ends_with("This run cannot ask"), "{why}");
    let why = run(&desk.consent, "make").await.unwrap_err();
    assert!(
        why.ends_with("permissions.allow = [\"bash(make)\"]"),
        "{why}"
    );
    // A rule is older than what a repository has in its settings, so it does not answer this.
    let root = desk.consent.workspace.root();
    for args in [&["init", "-q"][..], &["config", "core.fsmonitor", "./x.sh"]] {
        crate::vcs::git::run(root, args).await.unwrap();
    }
    let why = run(&desk.consent, "git status").await.unwrap_err();
    assert!(why.contains("core.fsmonitor = ./x.sh"), "{why}");
    assert!(why.ends_with("This run cannot ask"), "{why}");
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
async fn a_new_mode_leaves_an_open_question_open_and_settles_those_behind_it() {
    let user = User::new(&[Approval::Deny("not that one".into())]);
    let desk = Desk::new(Arc::new(Asks(user.clone())), PermissionConfig::default());
    let write = |file: &str| {
        let file = desk.consent.workspace.root().join(file);
        wants(&desk.consent, "edit", Subject::Write(file))
    };
    let behind = async {
        user.was_asked.notified().await;
        desk.consent.policy.set_mode(Mode::AcceptEdits);
        let answer = async {
            tokio::task::yield_now().await;
            assert_eq!(user.open.load(SeqCst), 1);
            user.may_answer.add_permits(1);
        };
        tokio::join!(write("b.rs"), answer).0
    };
    let (open, behind) = tokio::join!(write("a.rs"), behind);
    assert_eq!(open, Err("not that one".into()));
    assert_eq!(behind, Ok(()));
    assert_eq!(user.asked().len(), 1);
}

#[tokio::test]
async fn a_question_waits_for_the_one_before_it_and_that_answer_can_settle_it() {
    let user = User::new(&[always("bash(make*)"), Approval::Once]);
    let desk = Desk::new(Arc::new(Asks(user.clone())), PermissionConfig::default());
    let named = |who: &str| {
        let live = desk.consent.live.for_agent(who);
        let here = desk.consent.workspace.root();
        desk.consent.for_helper(here, &live).unwrap()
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

fn rules(allow: &[&str], ask: &[&str], deny: &[&str]) -> PermissionConfig {
    let [allow, ask, deny] =
        [allow, ask, deny].map(|rules| rules.iter().map(|rule| rule.to_string()).collect());
    PermissionConfig { allow, ask, deny }
}

/// An agent that works on a copy of the user's files, where another one has a copy too.
struct Helper {
    desk: Desk,
    user: Arc<User>,
    consent: Consent,
    users: std::path::PathBuf,
}

impl Helper {
    fn new(rules: PermissionConfig, answers: &[Approval]) -> Self {
        let user = User::ready(answers);
        let desk = Desk::new(Arc::new(Asks(user.clone())), rules);
        let users = desk.consent.workspace.root().to_path_buf();
        let copies = [".varuna/swarm/s/claude", ".varuna/swarm/s/codex"];
        for place in [""].into_iter().chain(copies) {
            for file in ["a.txt", "private/x.txt", "gen/y.txt", "src/a.rs"] {
                let file = users.join(place).join(file);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "text").unwrap();
            }
        }
        let live = desk.consent.live.for_agent("claude");
        let helper = desk.consent.for_helper(&users.join(copies[0]), &live);
        Self {
            consent: helper.unwrap(),
            desk,
            user,
            users,
        }
    }

    async fn read(&self, file: &str) -> Result<(), String> {
        wants(&self.consent, "read", Subject::Read(self.users.join(file))).await
    }

    /// `~` in it is the user's own folder.
    async fn run(&self, command: &str) -> Result<(), String> {
        let command = command.replace('~', &slashed(&self.users));
        run(&self.consent, &command).await
    }

    async fn search(&self, folder: &str, only: &[&str]) -> Result<(), String> {
        let search = Subject::Search {
            folder: self.users.join(folder),
            only: only.iter().map(|name| name.to_string()).collect(),
        };
        wants(&self.consent, "grep", search).await
    }
}

#[tokio::test]
async fn an_agent_with_a_copy_reads_the_users_files_by_the_same_rules_and_changes_none() {
    let deny = rules(&[], &[], &["read(private/**)"]);
    let helper = Helper::new(deny, &[Approval::Deny("no".into())]);
    assert_eq!(helper.read("a.html").await, Ok(()));
    assert!(helper.read("private/a").await.is_err());
    assert!(helper.read(".env").await.is_err());
    assert!(helper.user.asked().is_empty());
    assert!(helper.read("../elsewhere").await.is_err());
    assert_eq!(helper.user.asked().len(), 1, "that one is outside of both");
    let there = helper.users.join("a.html");
    assert!(helper.consent.workspace.resolve(there).is_err());
}

#[tokio::test]
async fn a_deny_rule_holds_for_commands_of_an_agent_that_name_the_users_files() {
    let allow = ["bash(cat *)", "bash(cp *)", "bash(rm *)", "bash(grep *)"];
    let deny = ["read(private/**)", "edit(gen/**)"];
    let helper = Helper::new(rules(&allow, &[], &deny), &[]);
    for command in [
        "cat ~/private/x.txt",
        "cat ../../../../private/x.txt",
        "cat private/x.txt",
        "cd ~ && cat private/x.txt",
        "grep -r text ~",
        "cat ~/private/*",
        "cp a.txt ~/gen/y.txt",
        "cp a.txt ../../../../gen/y.txt",
        "cp a.txt gen/y.txt",
        "rm -r ~/gen",
    ] {
        assert!(helper.run(command).await.is_err(), "{command}");
    }
    assert!(helper.user.asked().is_empty());
    assert_eq!(helper.run("cat a.txt").await, Ok(()));
    assert_eq!(helper.run("cat ~/a.txt").await, Ok(()));
}

#[tokio::test]
async fn an_ask_rule_holds_for_the_users_files_too() {
    let ask = rules(&["bash(cat *)"], &["read(private/**)"], &[]);
    let helper = Helper::new(ask, &[Approval::Once, Approval::Once]);
    helper.run("cat ~/private/x.txt").await.unwrap();
    helper.read("private/x.txt").await.unwrap();
    assert_eq!(helper.user.asked().len(), 2);
}

#[tokio::test]
async fn config_of_the_user_that_starts_programs_is_asked_about_in_a_copy_too() {
    let helper = Helper::new(rules(&["bash(cp *)"], &[], &[]), &[Approval::Once]);
    helper.run("cp a.txt ~/.mcp.json").await.unwrap();
    assert_eq!(helper.user.asked().len(), 1);
    assert!(helper.run("cp a.txt ~/.git/config").await.is_err());
}

#[tokio::test]
async fn the_copy_of_another_agent_is_not_the_agents_own() {
    let helper = Helper::new(PermissionConfig::default(), &[Approval::Deny("no".into())]);
    let theirs = ".varuna/swarm/s/codex/a.txt";
    assert!(helper.read(theirs).await.is_err());
    assert_eq!(helper.user.asked().len(), 1);
}

#[tokio::test]
async fn a_deny_rule_holds_for_a_file_in_the_copy_of_another_agent() {
    let deny = rules(&["bash(cat *)", "read"], &[], &["read(private/**)"]);
    let helper = Helper::new(deny, &[]);
    let theirs = ".varuna/swarm/s/codex/private/x.txt";
    assert!(helper.read(theirs).await.is_err());
    assert!(helper.run("cat ../codex/private/x.txt").await.is_err());
    let own = &helper.desk.consent;
    assert!(run(own, &format!("cat {theirs}")).await.is_err());
    assert_eq!(run(own, "cat a.txt").await, Ok(()));
}

#[tokio::test]
async fn a_search_is_refused_when_a_denied_or_secret_file_is_in_there() {
    let deny = rules(&[], &[], &["read(private/**)"]);
    let helper = Helper::new(deny, &[]);
    for (folder, only) in [
        ("", &[][..]),
        ("", &["private/**"]),
        ("", &["*.txt"]),
        ("", &["*.{rs,txt}"]),
        ("", &["!*.rs"]),
        ("private", &[]),
        (".varuna/swarm/s/claude", &[]),
    ] {
        let refused = helper.search(folder, only).await.unwrap_err();
        assert!(refused.contains("private"), "{refused}");
    }
    assert_eq!(helper.search("", &["*.rs"]).await, Ok(()));
    assert_eq!(helper.search("src", &[]).await, Ok(()));

    // The same in the user's own folder, where nobody has a copy.
    let search = |folder: &str| Subject::Search {
        folder: helper.users.join(folder),
        only: Vec::new(),
    };
    let own = &helper.desk.consent;
    assert!(wants(own, "grep", search("")).await.is_err());
    assert_eq!(wants(own, "grep", search("src")).await, Ok(()));
    std::fs::write(helper.users.join("src/.env"), "KEY=1").unwrap();
    let refused = wants(own, "grep", search("src")).await.unwrap_err();
    assert!(refused.contains("holds secrets"), "{refused}");
}

/// Says yes, and keeps what it was shown.
#[derive(Default)]
struct Shown(Mutex<Vec<Wish>>);

#[async_trait]
impl Approver for Arc<Shown> {
    async fn approve(&self, wish: Wish) -> Approval {
        self.0.lock().unwrap().push(wish);
        Approval::Once
    }
}

/// What the question about writing this file has in it, when the file is like this now.
async fn replaced(now: Option<&[u8]>) -> Option<Replaced> {
    let user = Arc::new(Shown::default());
    let desk = Desk::new(Arc::new(user.clone()), PermissionConfig::default());
    let path = desk.consent.workspace.root().join("a.txt");
    if let Some(now) = now {
        std::fs::write(&path, now).unwrap();
    }
    let write = Subject::Write(path);
    wants(&desk.consent, "write", write).await.unwrap();
    user.0.lock().unwrap().remove(0).replaces
}

#[tokio::test]
async fn a_question_about_writing_a_file_has_what_it_would_replace() {
    let text = |text: &str| Some(Replaced::Text(text.into()));
    let unseen = |why: &str| Some(Replaced::Unseen(why.into()));
    assert_eq!(replaced(None).await, None);
    assert_eq!(replaced(Some(b"red\n")).await, text("red\n"));
    assert_eq!(replaced(Some(b"")).await, text(""));
    let no_text = replaced(Some(b"\xff\0")).await;
    assert_eq!(no_text, unseen("2 bytes that are no text"));
    let long = replaced(Some(&vec![b'a'; 2_000_000])).await;
    assert_eq!(long, unseen("2000000 bytes, too many to show"));
}
