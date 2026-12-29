//! Commands in the background, with a scripted model and real commands.

use super::tests::*;
use super::*;
use crate::permissions::{Approval, Approver, Wish};
use crate::session::CostRecord;

const NEVER: &str = "sleep 600";
/// Goes on until the test says so, and says something then.
const WAITS: &str = "until [ -e go ]; do sleep 0.05; done; echo built; exit 3";

fn behind(command: &str) -> Vec<Result<BackendEvent>> {
    call("bash", json!({"command": command, "background": true}))
}

/// Takes longer than it may.
fn late(command: &str) -> Vec<Result<BackendEvent>> {
    call("bash", json!({"command": command, "timeout_secs": 1}))
}

/// Commands need no yes.
fn free() -> Config {
    let mut config = test_config();
    config.permissions.allow = vec!["bash".into()];
    config
}

async fn chat(script: Vec<Script>) -> Bench {
    let mut b = bench(free(), script, vec![]).await;
    b.engine.set_client(Client::Chat);
    b
}

async fn turn(b: &mut Bench, input: &str) -> TurnOutcome {
    let never = CancellationToken::new();
    b.engine.turn(input, &never).await.unwrap()
}

/// All that the user's side has said in the last request.
fn read(b: &Bench) -> String {
    let seen = b.seen.lock().unwrap();
    let users = seen.last().unwrap().messages.iter();
    let texts = users.filter_map(|message| match message {
        Message::User { text, .. } => Some(text.as_str()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n---\n")
}

fn results(b: &Bench) -> String {
    let events = b.engine.session.events().iter();
    let results = events.filter(|e| e.kind == "tool_result_recorded");
    results
        .filter_map(|e| text(&e.payload, "content"))
        .collect()
}

async fn go(b: &Bench) {
    std::fs::write(b.dir.path().join("go"), "").unwrap();
    b.engine.commands().news().await;
}

#[tokio::test]
async fn when_a_command_ends_the_model_goes_on_by_itself_and_it_counts_to_the_last_message() {
    let mut b = chat(vec![
        behind(WAITS),
        say("It builds."),
        call("write", json!({"path": "b.txt", "content": "new"})),
        say("The build failed, so I wrote b."),
    ])
    .await;
    assert_eq!(turn(&mut b, "build it").await.text, "It builds.");
    assert_eq!(b.engine.commands().running().len(), 1);
    go(&b).await;
    assert!(b.engine.may_go_on());
    let never = CancellationToken::new();
    let outcome = b.engine.go_on(&never).await.unwrap();
    assert_eq!(outcome.text, "The build failed, so I wrote b.");

    let read = read(&b);
    assert!(
        read.contains("ended in the background: exit code 3"),
        "{read}"
    );
    let said = "<untrusted source=\"command\">\nbuilt\n";
    assert!(read.contains(said), "what it says is data: {read}");
    let events = b.engine.session.events();
    let sources = events.iter().filter(|e| e.kind == "user_message");
    let sources: Vec<_> = sources.map(|e| &e.payload["source"]).collect();
    assert_eq!(sources, ["user", "background"]);
    assert_ledger_closed(&b.engine);

    b.engine.undo(None).await.unwrap();
    assert!(!b.dir.path().join("b.txt").exists());
    let asked = |e: &&Event| e.kind == "user_message" && e.payload["source"] == "user";
    let left = b.engine.session.now().events;
    assert_eq!(
        left.iter().filter(|e| asked(e)).count(),
        0,
        "one message, one undo"
    );
}

#[tokio::test]
async fn a_message_of_the_user_comes_after_what_has_ended_before_it() {
    let mut b = chat(vec![behind(WAITS), say("It builds."), say("Hello.")]).await;
    turn(&mut b, "build it").await;
    go(&b).await;
    turn(&mut b, "hello").await;
    let read = read(&b);
    let (ended, hello) = (read.find("exit code 3"), read.find("hello"));
    assert!(ended.is_some() && ended < hello, "{read}");
    assert!(!b.engine.commands().has_news());
}

#[tokio::test]
async fn a_task_waits_for_a_command_that_only_took_too_long() {
    for client in [Client::Once, Client::Editor] {
        let script = vec![
            late("sleep 1.5; echo all green"),
            say("Still running."),
            say("All green."),
        ];
        let mut b = bench(free(), script, vec![]).await;
        b.engine.set_client(client);
        assert_eq!(turn(&mut b, "test it").await.text, "All green.");
        assert!(read(&b).contains("\nall green\n"), "{}", read(&b));
        assert!(b.engine.ended_with_turn.is_empty());
    }
}

#[tokio::test]
async fn nothing_goes_on_after_a_task_that_nobody_follows() {
    let script = vec![behind(NEVER), say("The page works.")];
    let mut b = bench(free(), script, vec![]).await;
    let (sink, mut events) = tokio::sync::mpsc::unbounded_channel();
    b.engine.live = LiveSink::new(sink);
    let begun = std::time::Instant::now();
    assert_eq!(turn(&mut b, "check the page").await.text, "The page works.");
    assert!(
        begun.elapsed() < Duration::from_secs(60),
        "it was not waited for"
    );
    assert_eq!(b.engine.ended_with_turn, [NEVER]);
    assert!(b.engine.commands().running().is_empty());
    assert!(results(&b).contains("until you have answered"));
    let said: Vec<LiveEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(!format!("{said:?}").contains("Waiting for"), "{said:?}");

    // An editor keeps its session.
    says(&mut b, vec![behind(NEVER), say("It runs.")]);
    b.engine.set_client(Client::Editor);
    turn(&mut b, "start it").await;
    assert_eq!(b.engine.commands().running().len(), 1);
    assert!(b.engine.ended_with_turn.is_empty());
}

#[tokio::test]
async fn stopping_a_task_does_not_wait_for_its_commands() {
    let script = vec![late(NEVER), say("Still running.")];
    let mut b = bench(free(), script, vec![]).await;
    let cancel = CancellationToken::new();
    let (sink, mut events) = tokio::sync::mpsc::unbounded_channel();
    b.engine.live = LiveSink::new(sink);
    let stop = async {
        while let Some(event) = events.recv().await {
            if matches!(&event, LiveEvent::Notice { text } if text.starts_with("Waiting for ")) {
                return cancel.cancel();
            }
        }
    };
    let (outcome, ()) = tokio::join!(b.engine.turn("test it", &cancel), stop);
    assert_eq!(outcome.unwrap().stop, Stop::Cancelled);
    assert!(b.engine.commands().running().is_empty());
}

#[tokio::test]
async fn no_turn_begins_by_itself_without_money_or_for_an_agent() {
    let mut b = chat(vec![]).await;
    assert!(b.engine.may_go_on());
    let spent = CostRecord {
        backend: "fake/main".into(),
        usage: Usage::default(),
        latency_ms: 1,
        cost_usd: Some("2".into()),
        billing: "metered".into(),
        purpose: None,
    };
    b.engine.purse.refill(1.0);
    b.engine.purse.pay(&spent, &LiveSink::null());
    assert!(!b.engine.may_go_on());
    b.engine.purse.refill(1.0);
    assert!(b.engine.may_go_on());
    let agent = router::Target::parse("claude").unwrap();
    b.engine.router.set_main(agent);
    assert!(!b.engine.may_go_on());
}

#[tokio::test]
async fn a_resumed_chat_knows_what_ended_without_it_and_does_not_use_its_name_again() {
    let mut b = chat(vec![behind(NEVER), say("It runs.")]).await;
    turn(&mut b, "start it").await;
    let id = b.engine.session.id().to_owned();
    let Bench { dir, engine, seen } = b;
    drop(engine);
    let script = vec![behind(NEVER), say("It runs again."), say("Fine.")];
    let engine = start(
        dir.path(),
        free(),
        script,
        vec![],
        &seen,
        Some(id.clone()),
        100_000,
    );
    let mut b = Bench {
        engine: engine.await,
        dir,
        seen,
    };
    b.engine.set_client(Client::Chat);
    turn(&mut b, "go on").await;
    let heard = "[b1 `sleep 600` ended in the background: it ended when Varuna was closed.";
    assert_eq!(read(&b).matches(heard).count(), 1, "{}", read(&b));
    assert!(results(&b).contains("in the background as b2"));

    // The same chat in a new engine, as after a yes to the question about trust.
    let commands = b.engine.commands().clone();
    let Bench { dir, engine, seen } = b;
    drop(engine);
    let script = vec![say("Fine.")];
    let engine = start(dir.path(), free(), script, vec![], &seen, Some(id), 100_000);
    let mut b = Bench {
        engine: engine.await,
        dir,
        seen,
    };
    b.engine.set_client(Client::Chat);
    b.engine.take_over(commands);
    turn(&mut b, "and now").await;
    assert_eq!(read(&b).matches("when Varuna was closed").count(), 1);
    assert_eq!(b.engine.commands().running(), [("b2".into(), NEVER.into())]);
}

/// Says no, and remembers what it was asked.
#[derive(Default)]
struct No(Mutex<Vec<String>>);

#[async_trait::async_trait]
impl Approver for No {
    async fn approve(&self, wish: Wish) -> Approval {
        self.0.lock().unwrap().push(wish.call.arguments.to_string());
        Approval::Deny("no".into())
    }
}

#[tokio::test]
async fn a_command_for_the_background_is_asked_about_before_it_starts() {
    let config = Config {
        mode: Mode::Ask,
        ..test_config()
    };
    let script = vec![behind("touch made"), say("Then not.")];
    let mut b = bench(config, script, vec![]).await;
    let asked = Arc::new(No::default());
    b.engine.consent.approver = asked.clone();
    b.engine.set_client(Client::Chat);
    turn(&mut b, "make it").await;
    let asked = asked.0.lock().unwrap().clone();
    assert!(
        asked.len() == 1 && asked[0].contains("\"background\":true"),
        "{asked:?}"
    );
    assert!(b.engine.commands().running().is_empty() && !b.engine.commands().has_news());
    assert!(!b.dir.path().join("made").exists());
}

#[tokio::test]
async fn what_the_model_heard_stays_when_it_could_not_answer() {
    let mut b = chat(vec![
        behind(WAITS),
        say("It builds."),
        fails(crate::BackendErrorKind::InvalidRequest),
        say("It failed."),
    ])
    .await;
    turn(&mut b, "build it").await;
    go(&b).await;
    let never = CancellationToken::new();
    b.engine.go_on(&never).await.unwrap_err();
    turn(&mut b, "what happened?").await;
    assert_eq!(read(&b).matches("exit code 3").count(), 1, "{}", read(&b));
    assert!(read(&b).contains("what happened?"));
}
