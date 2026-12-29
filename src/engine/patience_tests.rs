//! Waiting out a lost network and busy servers. The clock is tokio's and stands still, so an hour of
//! waiting takes no time.

use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicU32, Ordering};

use futures::StreamExt;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::Instant;

use super::tests::{assert_ledger_closed, call, say, start, test_config};
use super::*;
use crate::BackendErrorKind::{self, *};
use crate::permissions::{Approval, Wish};

type Script = Vec<Result<BackendEvent>>;
/// What a provider answers to its nth request, so long after the clock was stopped.
type Answer = Box<dyn Fn(usize, Duration) -> Script + Send + Sync>;

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

struct Provider {
    local: bool,
    begun: Instant,
    answer: Answer,
    /// When each request came.
    asked: StdMutex<Vec<Duration>>,
    longest: AtomicU32,
    /// How long an answer each request asked for.
    rooms: StdMutex<Vec<u32>>,
}

#[async_trait::async_trait]
impl ModelBackend for Provider {
    fn provider(&self) -> &str {
        "fake"
    }
    fn model(&self) -> &str {
        "main"
    }
    fn family(&self) -> &str {
        "fake"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            context_window: 100_000,
            max_output: self.longest.load(Ordering::Relaxed),
            local: self.local,
        }
    }
    async fn stream(&self, request: Request) -> Result<EventStream> {
        self.rooms.lock().unwrap().push(request.max_tokens);
        let since = self.begun.elapsed();
        let nth = {
            let mut asked = self.asked.lock().unwrap();
            asked.push(since);
            asked.len() - 1
        };
        Ok(futures::stream::iter((self.answer)(nth, since)).boxed())
    }
}

impl Provider {
    fn new(local: bool, answer: Answer) -> Arc<Self> {
        Arc::new(Self {
            local,
            begun: Instant::now(),
            answer,
            asked: StdMutex::default(),
            longest: 1_000.into(),
            rooms: StdMutex::default(),
        })
    }

    fn asked(&self) -> Vec<Duration> {
        self.asked.lock().unwrap().clone()
    }
}

/// Somebody who watches, and is never asked anything here.
struct Watching;

#[async_trait::async_trait]
impl Approver for Watching {
    async fn approve(&self, _: Wish) -> Approval {
        unreachable!("nothing here needs a yes")
    }
}

struct Bench {
    dir: tempfile::TempDir,
    engine: Engine,
    main: Arc<Provider>,
    live: UnboundedReceiver<LiveEvent>,
}

impl Bench {
    /// `person`: somebody watches this run.
    async fn new(config: Config, person: bool, answer: Answer) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        std::fs::create_dir(dir.path().join(".varuna")).unwrap();
        let workspace = Workspace::at(dir.path()).unwrap();
        let store = SessionStore::new(workspace.state_dir(), Vec::new());
        let (sender, live) = unbounded_channel();
        let approver: Arc<dyn Approver> = match person {
            true => Arc::new(Watching),
            false => Arc::new(crate::permissions::DenyAll),
        };
        let options = Options {
            workspace,
            config: config.clone(),
            trusted: true,
            store,
            resume: None,
            approver,
            saved: None,
            live: LiveSink::new(sender),
        };
        let router = Router::new(config).await.unwrap();
        let mut engine = Engine::with_router(options, router).await.unwrap();
        // Only now: starting an engine also runs other programs, and their time is real.
        tokio::time::pause();
        let main = Provider::new(false, answer);
        engine.router.insert("fake/main", main.clone());
        Self {
            dir,
            engine,
            main,
            live,
        }
    }

    async fn turn(&mut self) -> Result<TurnOutcome> {
        self.engine.turn("hello", &CancellationToken::new()).await
    }

    fn count(&self, kind: &str) -> usize {
        let events = self.engine.session.events().iter();
        events.filter(|e| e.kind == kind).count()
    }

    fn seen(&mut self) -> Vec<LiveEvent> {
        std::iter::from_fn(|| self.live.try_recv().ok()).collect()
    }
}

fn down(kind: BackendErrorKind, asked: Option<Duration>) -> Script {
    vec![Err(Error::Backend {
        provider: "fake".into(),
        kind,
        message: "scripted".into(),
        retry_after: asked,
    })]
}

/// Fails with `kind` until `end`, and answers from then on.
fn until(end: Duration, kind: BackendErrorKind) -> Answer {
    Box::new(move |_, now| if now < end { down(kind, None) } else { paid() })
}

fn paid() -> Script {
    paid_for(10)
}

fn paid_for(input_tokens: u64) -> Script {
    let mut script = say("fine");
    script.insert(
        0,
        Ok(BackendEvent::Usage(Usage {
            input_tokens,
            ..Usage::default()
        })),
    );
    script
}

#[tokio::test]
async fn the_answer_goes_on_when_the_network_is_back() {
    let mut b = Bench::new(test_config(), true, until(50 * MINUTE, Offline)).await;
    assert_eq!(b.turn().await.unwrap().text, "fine");
    let last = *b.main.asked().last().unwrap();
    assert!(last >= 50 * MINUTE && last <= 50 * MINUTE + Duration::from_secs(30));

    // It was no failed attempt, and nothing was paid for twice.
    for kind in ["attempt_failed", "escalated", "error"] {
        assert_eq!(b.count(kind), 0, "{kind}");
    }
    assert!(!b.dir.path().join(".varuna/lessons.jsonl").exists());
    assert_eq!(b.count("cost_recorded"), 1);

    let waits = b.main.asked().len() - 1;
    let shown: Vec<_> = b
        .seen()
        .into_iter()
        .filter_map(|event| match event {
            LiveEvent::Waiting {
                reason,
                seconds,
                attempt,
            } => Some((reason, seconds, attempt)),
            LiveEvent::Recovery { action } => panic!("said twice: {action}"),
            _ => None,
        })
        .collect();
    assert_eq!(shown.len(), waits);
    for (n, (reason, seconds, attempt)) in shown.iter().enumerate() {
        assert_eq!(reason, "fake: scripted");
        assert!((1..=30).contains(seconds), "{seconds}");
        assert_eq!(*attempt as usize, n + 1);
    }
}

#[tokio::test]
async fn esc_ends_a_wait_at_once() {
    let mut b = Bench::new(test_config(), true, until(HOUR, Offline)).await;
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(100 * Duration::from_millis(1001)).await;
        later.cancel();
    });
    let begun = Instant::now();
    let outcome = b.engine.turn("hello", &cancel).await.unwrap();
    assert_eq!(outcome.stop, Stop::Cancelled);
    assert_eq!(begun.elapsed().as_secs(), 100);
}

#[tokio::test]
async fn a_server_is_not_asked_before_the_time_it_gave() {
    let asked = Duration::from_secs(45);
    let answer = move |nth, _| match nth {
        0 => down(RateLimit, Some(asked)),
        _ => paid(),
    };
    let mut b = Bench::new(test_config(), true, Box::new(answer)).await;
    b.turn().await.unwrap();
    let times = b.main.asked();
    assert_eq!(times.len(), 2);
    assert!(times[1] >= asked && times[1] < asked + Duration::from_secs(1));
}

#[tokio::test]
async fn what_waiting_cannot_solve_is_said_at_once() {
    let hours = Some(3 * HOUR);
    for (kind, asked) in [
        (Auth, None),
        (NoAccess, None),
        (Spent, None),
        (InvalidRequest, None),
        (Unavailable, None),
        (RateLimit, hours),
    ] {
        let answer = move |_, _| down(kind, asked);
        let mut b = Bench::new(test_config(), true, Box::new(answer)).await;
        let error = b.turn().await.unwrap_err();
        assert!(error.to_string().contains("scripted"), "{error}");
        assert_eq!(matches!(error, Error::Credential(_)), kind == Auth);
        assert_eq!(b.main.asked(), [Duration::ZERO], "{kind:?}");
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_request_that_is_too_large_is_made_smaller_and_not_waited_for() {
    let answer = |_, _| down(ContextOverflow, None);
    let mut b = Bench::new(test_config(), true, Box::new(answer)).await;
    b.turn().await.unwrap_err();
    assert!(b.main.asked().iter().all(Duration::is_zero));
}

#[tokio::test]
async fn too_little_credit_for_a_long_answer_buys_a_shorter_one() {
    let answer = |nth, _| match nth {
        0 => down(TooDear, None),
        _ => paid(),
    };
    let mut b = Bench::new(test_config(), true, Box::new(answer)).await;
    b.main.longest.store(40_000, Ordering::Relaxed);
    assert_eq!(b.turn().await.unwrap().text, "fine");
    assert_eq!(*b.main.rooms.lock().unwrap(), [40_000, 10_000]);
    assert_eq!(b.count("routing"), 1, "the same model");
}

#[tokio::test]
async fn too_little_credit_for_a_shorter_answer_too_is_said_after_one_more_try() {
    let answer = |_, _| down(TooDear, None);
    let mut b = Bench::new(test_config(), true, Box::new(answer)).await;
    b.main.longest.store(40_000, Ordering::Relaxed);
    let error = b.turn().await.unwrap_err();
    assert!(error.to_string().contains("scripted"), "{error}");
    assert_eq!(*b.main.rooms.lock().unwrap(), [40_000, 10_000]);
    assert!(b.main.asked().iter().all(Duration::is_zero));
}

#[tokio::test]
async fn the_provider_that_takes_over_may_give_a_long_answer_again() {
    let (mut b, other) = with_others(TooDear, true, false).await;
    for provider in [&b.main, &other] {
        provider.longest.store(40_000, Ordering::Relaxed);
    }
    assert_eq!(b.turn().await.unwrap().text, "the other one");
    assert_eq!(*b.main.rooms.lock().unwrap(), [40_000, 10_000]);
    assert_eq!(*other.rooms.lock().unwrap(), [40_000]);
}

#[tokio::test]
async fn a_measured_prompt_leaves_the_rest_of_the_window_to_the_answer() {
    let answer = |_, _| paid_for(50_000);
    let mut b = Bench::new(test_config(), true, Box::new(answer)).await;
    b.main.longest.store(100_000, Ordering::Relaxed);
    b.turn().await.unwrap();
    b.turn().await.unwrap();
    let second = b.main.rooms.lock().unwrap()[1];
    // 1,024 and a few words less than the half that is left.
    assert!((48_900..=48_976).contains(&second), "{second}");
}

#[tokio::test]
async fn a_run_without_a_person_ends_after_its_limit() {
    for (person, limit, ends) in [
        (false, None, 10 * MINUTE),
        (true, None, HOUR),
        (false, Some(90), Duration::from_secs(90)),
        (true, Some(90), Duration::from_secs(90)),
        (true, Some(0), Duration::ZERO),
    ] {
        let config = Config {
            max_wait_secs: limit,
            ..test_config()
        };
        let mut b = Bench::new(config, person, until(24 * HOUR, Offline)).await;
        let error = b.turn().await.unwrap_err();
        assert!(
            matches!(error, Error::Backend { kind: Offline, .. }),
            "{error}"
        );
        let said = error.to_string().contains("max_wait_secs");
        assert_eq!(said, ends > Duration::ZERO, "{error}");
        let over = b.main.asked().last().unwrap().saturating_sub(ends);
        assert!(over < Duration::from_secs(1), "{limit:?}: {over:?}");
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_helper_waits_as_long_as_the_one_it_works_for() {
    let b = Bench::new(test_config(), true, until(HOUR, Offline)).await;
    assert_eq!(b.engine.config.max_wait_secs, Some(3600));
}

#[tokio::test]
async fn a_reply_that_breaks_off_stays_readable_and_its_tools_never_run() {
    let edit = || {
        call(
            "edit",
            json!({"path": "a.txt", "old": "one", "new": "one one"}),
        )
    };
    let answer = move |nth, _| match nth {
        0 => {
            let mut half = edit();
            half.pop();
            half.insert(0, Ok(BackendEvent::Text("The first half".into())));
            half.extend(down(Transport, None));
            half
        }
        1 => {
            // Now other programs run, and their time is real.
            tokio::time::resume();
            call("read", json!({"path": "a.txt"}))
        }
        2 => edit(),
        _ => say("done"),
    };
    let mut b = Bench::new(test_config(), true, Box::new(answer)).await;
    assert_eq!(b.turn().await.unwrap().text, "done");
    let text = std::fs::read_to_string(b.dir.path().join("a.txt")).unwrap();
    assert_eq!(text, "one one\n", "a second edit would double it again");
    assert_eq!(b.count("tool_call_emitted"), 2, "one read and one edit");
    assert_ledger_closed(&b.engine);

    let events = b.engine.session.events().iter();
    let mut kept = events.filter(|e| e.kind == "partial_reply");
    assert_eq!(kept.next().unwrap().payload["text"], "The first half");
    let seen = b.seen();
    let text = seen
        .iter()
        .position(|e| matches!(e, LiveEvent::Text { text } if text == "The first half"));
    let wait = seen
        .iter()
        .position(|e| matches!(e, LiveEvent::Waiting { .. }));
    assert!(text.unwrap() < wait.unwrap());
}

/// Two more providers that could answer: one in the cloud and one on this computer.
async fn with_others(kind: BackendErrorKind, named: bool, local: bool) -> (Bench, Arc<Provider>) {
    let mut config = test_config();
    if named {
        config.providers.insert("other".into(), Default::default());
    }
    let mut b = Bench::new(config, true, until(5 * MINUTE, kind)).await;
    let other = Provider::new(local, Box::new(|_, _| say("the other one")));
    b.engine.router.insert("other/x", other.clone());
    b.engine.router.usable = vec!["fake/main".into(), "other/x".into()];
    (b, other)
}

#[tokio::test]
async fn another_provider_takes_over_only_where_the_user_set_one_up() {
    for kind in [RateLimit, Transport] {
        let (mut b, other) = with_others(kind, true, false).await;
        assert_eq!(b.turn().await.unwrap().text, "the other one");
        assert_eq!((b.main.asked().len(), other.asked().len()), (5, 1));
        assert!(other.asked()[0] < MINUTE);
        tokio::time::resume();

        let (mut b, other) = with_others(kind, false, false).await;
        b.turn().await.unwrap_err();
        assert_eq!((b.main.asked().len(), other.asked().len()), (11, 0));
        tokio::time::resume();
    }
}

#[tokio::test]
async fn when_a_budget_is_spent_the_provider_that_the_user_set_up_takes_over() {
    let (mut b, _) = with_others(Spent, true, false).await;
    assert_eq!(b.turn().await.unwrap().text, "the other one");
    tokio::time::resume();

    let (mut b, other) = with_others(Spent, false, false).await;
    b.turn().await.unwrap_err();
    assert_eq!(other.asked().len(), 0);
}

#[tokio::test]
async fn without_a_network_only_a_model_on_this_computer_takes_over() {
    let (mut b, other) = with_others(Offline, true, false).await;
    assert_eq!(b.turn().await.unwrap().text, "fine");
    assert_eq!(other.asked().len(), 0, "it needs the same network");
    tokio::time::resume();

    let (mut b, _) = with_others(Offline, false, true).await;
    assert_eq!(b.turn().await.unwrap().text, "the other one");
}

#[tokio::test]
async fn a_summary_waits_for_the_network_too() {
    let dir = tempfile::tempdir().unwrap();
    let seen = Arc::default();
    let mut engine = start(
        dir.path(),
        test_config(),
        vec![],
        vec![],
        &seen,
        None,
        100_000,
    )
    .await;
    tokio::time::pause();
    let answer = |_, now| match now < 5 * MINUTE {
        true => down(Offline, None),
        false => say("## Objective\nthe summary"),
    };
    let main = Provider::new(false, Box::new(answer));
    engine.router.insert("fake/main", main.clone());
    let long = "line of log\n".repeat(40_000);
    engine.turn(&long, &CancellationToken::new()).await.unwrap();
    let Message::User { text, .. } = &engine.messages[0] else {
        panic!()
    };
    assert!(text.contains("the summary"), "{}", &text[..200]);
}
