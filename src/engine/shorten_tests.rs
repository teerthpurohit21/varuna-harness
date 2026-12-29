//! Conversations that get too long, against a model that counts what it is sent.

use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::Semaphore;

use super::tests::{Script, assert_ledger_closed, call, fails, say, test_config};
use super::*;
use crate::BackendErrorKind;
use crate::pending::When;
use crate::permissions::{Approval, DenyAll, Wish};
use crate::session::CostRecord;

/// In the price list, so what it does has a price.
const MODEL: &str = "anthropic/claude-sonnet-5-6";
const BYTES_PER_TOKEN: usize = 3;

/// Counts its input, remembers it as a provider does, and writes a summary when it is asked for one.
struct Counts {
    window: u32,
    local: bool,
    asked: StdMutex<Vec<Request>>,
    /// Its answers, except for summaries.
    script: StdMutex<Vec<Script>>,
    /// What it says in the place of a summary, first come first served.
    instead: StdMutex<Vec<Script>>,
    summaries: AtomicUsize,
    /// Summaries wait for a permit once this is set.
    slow: AtomicBool,
    may_end: Arc<Semaphore>,
}

impl Counts {
    fn new(window: u32, local: bool, script: Vec<Script>) -> Self {
        Self {
            window,
            local,
            asked: StdMutex::default(),
            script: StdMutex::new(script),
            instead: StdMutex::default(),
            summaries: AtomicUsize::new(0),
            slow: AtomicBool::new(false),
            may_end: Arc::new(Semaphore::new(0)),
        }
    }
}

fn is_for_a_summary(request: &Request) -> bool {
    let asks = |text: &str| text.contains("MUST summarize") || text.contains("Update the handoff");
    let last = request.messages.last();
    request.system.iter().any(|block| asks(block))
        || matches!(last, Some(Message::User { text, .. }) if asks(text))
}

fn size(request: &Request) -> usize {
    let tools: usize = request
        .tools
        .iter()
        .map(|tool| tool.description.len() + tool.input_schema.to_string().len())
        .sum();
    let system: usize = request.system.iter().map(String::len).sum();
    (context::bytes(&request.messages) + tools + system) / BYTES_PER_TOKEN
}

#[async_trait]
impl ModelBackend for Counts {
    fn provider(&self) -> &str {
        "anthropic"
    }
    fn model(&self) -> &str {
        "claude-sonnet-5-6"
    }
    fn family(&self) -> &str {
        "anthropic"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            context_window: self.window,
            max_output: 8_000,
            local: self.local,
        }
    }
    async fn stream(&self, request: Request) -> Result<EventStream> {
        let sent = size(&request);
        let before = {
            let mut asked = self.asked.lock().unwrap();
            let last = asked.iter().rfind(|r| !is_for_a_summary(r));
            let read = last.filter(|last| {
                request.messages.starts_with(&last.messages) && request.system == last.system
            });
            let read = read.map_or(0, size);
            asked.push(request.clone());
            read
        };
        if sent + request.max_tokens as usize > self.window as usize {
            return Ok(futures::stream::iter(fails(BackendErrorKind::ContextOverflow)).boxed());
        }
        let used = Usage {
            input_tokens: sent.saturating_sub(before) as u64,
            cache_read_tokens: before as u64,
            output_tokens: 100,
            ..Usage::default()
        };
        let begun = futures::stream::iter([Ok(BackendEvent::Usage(used))]);
        if !is_for_a_summary(&request) {
            let mut script = self.script.lock().unwrap();
            let next = match script.is_empty() {
                true => say("out of script"),
                false => script.remove(0),
            };
            return Ok(begun.chain(futures::stream::iter(next)).boxed());
        }
        let mut instead = self.instead.lock().unwrap();
        let text = match instead.is_empty() {
            true => {
                let count = self.summaries.fetch_add(1, Relaxed) + 1;
                say(&format!("## Objective\n- SUMMARY {count}"))
            }
            false => instead.remove(0),
        };
        let wait = self.slow.load(Relaxed).then(|| self.may_end.clone());
        let written = async move {
            if let Some(may_end) = wait {
                may_end.acquire().await.unwrap().forget();
            }
            futures::stream::iter(text)
        };
        Ok(begun
            .chain(futures::stream::once(written).flatten())
            .boxed())
    }
}

/// Somebody who watches, and says no.
struct Watches;

#[async_trait]
impl Approver for Watches {
    async fn approve(&self, _: Wish) -> Approval {
        Approval::Deny("use the script in tools/ for that".into())
    }
    async fn question(&self, _: Option<&str>, _: &str, _: &[String]) -> Option<String> {
        Some("postgres".into())
    }
}

struct Bench {
    dir: tempfile::TempDir,
    model: Arc<Counts>,
    engine: Engine,
    events: UnboundedReceiver<LiveEvent>,
    config: Config,
}

impl Bench {
    async fn new(window: u32, script: Vec<Script>) -> Self {
        Self::with(window, script, |_| {}).await
    }

    async fn with(window: u32, script: Vec<Script>, set: impl Fn(&mut Config)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config {
            model: Some(MODEL.into()),
            ..test_config()
        };
        set(&mut config);
        let model = Arc::new(Counts::new(window, false, script));
        let (engine, events) = open(dir.path(), &config, &model, None).await;
        Self {
            dir,
            model,
            engine,
            events,
            config,
        }
    }

    /// As after `varuna --resume`.
    async fn restart(&mut self) {
        let id = self.engine.session.id().to_owned();
        let root = self.dir.path();
        // Only one program at a time has a session, so the first one has to go.
        let (other, _) = open(root, &self.config, &self.model, None).await;
        drop(std::mem::replace(&mut self.engine, other));
        (self.engine, self.events) = open(root, &self.config, &self.model, Some(id)).await;
    }

    /// A file of so many bytes, and the call that reads it.
    fn file(&self, name: &str, bytes: usize) -> Script {
        let line = format!("{name} {}\n", "x".repeat(90));
        let text = line.repeat(bytes / line.len());
        std::fs::write(self.dir.path().join(name), text).unwrap();
        call("read", json!({"path": name}))
    }

    fn answer(&self, script: Script) {
        self.model.script.lock().unwrap().push(script);
    }

    async fn turn(&mut self, text: &str) -> TurnOutcome {
        let done = self.engine.turn(text, &CancellationToken::new()).await;
        done.unwrap()
    }

    /// The turn reads files of so many bytes, one after the other, and answers.
    async fn reads(&mut self, text: &str, sizes: &[usize]) {
        for (at, size) in sizes.iter().enumerate() {
            let name = format!("{}-{at}.txt", text.replace([' ', '\n'], "-"));
            let read = self.file(&name, *size);
            self.answer(read);
        }
        self.answer(say(&format!("done with {text}")));
        let done = self.turn(text).await;
        assert_eq!(done.text, format!("done with {text}"));
    }

    fn of(&self, kind: &str) -> Vec<Value> {
        let events = self.engine.session.events().iter();
        events
            .filter(|e| e.kind == kind)
            .map(|e| e.payload.clone())
            .collect()
    }

    /// How many answers the session has paid for that were for summaries.
    fn paid_summaries(&self) -> usize {
        let costs = self.of("cost_recorded");
        costs.iter().filter(|c| c["purpose"] == "summary").count()
    }

    fn requests(&self) -> Vec<Request> {
        self.model.asked.lock().unwrap().clone()
    }

    fn summaries(&self) -> Vec<Request> {
        let mut requests = self.requests();
        requests.retain(is_for_a_summary);
        requests
    }

    fn told(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .filter_map(|event| match event {
                LiveEvent::Notice { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    /// The packet at the beginning, which a summary is in.
    fn packet(&self) -> &str {
        match &self.engine.messages[0] {
            Message::User { text, .. } => text,
            other => panic!("{other:?}"),
        }
    }

    async fn compact(&mut self, wish: &str) -> Compacted {
        let never = CancellationToken::new();
        self.engine.compact(wish, &never).await.unwrap()
    }

    /// Wait until a summary has been asked for beside the work.
    async fn until(&self, summaries: usize) {
        let there = async {
            while self.summaries().len() < summaries {
                tokio::task::yield_now().await;
            }
        };
        let limit = Duration::from_secs(20);
        tokio::time::timeout(limit, there)
            .await
            .expect("no summary")
    }

    /// Wait until the one beside the work has ended.
    async fn until_ready(&mut self) -> String {
        let told = async {
            loop {
                if let Some(LiveEvent::Notice { text }) = self.events.recv().await {
                    return text;
                }
            }
        };
        let limit = Duration::from_secs(20);
        tokio::time::timeout(limit, told).await.expect("no word")
    }
}

async fn open(
    root: &std::path::Path,
    config: &Config,
    model: &Arc<Counts>,
    resume: Option<String>,
) -> (Engine, UnboundedReceiver<LiveEvent>) {
    let mut router = Router::new(config.clone()).await.unwrap();
    router.insert(MODEL, model.clone());
    let workspace = Workspace::at(root).unwrap();
    let store = SessionStore::new(workspace.state_dir(), Vec::new());
    let (live, events) = tokio::sync::mpsc::unbounded_channel();
    let options = Options {
        workspace,
        config: config.clone(),
        trusted: true,
        store,
        resume,
        approver: Arc::new(Watches),
        saved: None,
        live: LiveSink::new(live),
    };
    let engine = Engine::with_router(options, router).await.unwrap();
    (engine, events)
}

fn calls_of(messages: &[Message]) -> usize {
    let calls = messages.iter().map(|m| match m {
        Message::Assistant { calls, .. } => calls.len(),
        _ => 0,
    });
    calls.sum()
}

#[tokio::test]
async fn the_newest_part_stays_word_for_word_and_the_rest_becomes_a_summary() {
    let mut b = Bench::new(SMALL, vec![]).await;
    b.reads("look around", &[22_000, 22_000]).await;
    let before = b.engine.messages.clone();
    b.reads("look further", &[22_000, 22_000]).await;

    assert_eq!(b.summaries().len(), 1);
    assert_eq!(b.of("context_reset").len(), 1);
    let packet = b.packet();
    assert!(packet.contains("SUMMARY 1") && packet.contains("## Current request\nlook further"));
    let kept = &b.engine.messages[1..];
    assert!(matches!(&kept[0], Message::Assistant { calls, .. } if calls.len() == 1));
    let Message::Tool { results } = &kept[1] else {
        panic!("a call needs its result")
    };
    assert!(results[0].content.len() > 20_000, "it stays whole");
    assert!(kept.len() < before.len() + 4);
    assert_ledger_closed(&b.engine);
}

#[tokio::test]
async fn a_chat_that_was_shortened_is_the_same_after_a_restart() {
    let mut b = Bench::new(SMALL, vec![]).await;
    b.reads("look around", &[22_000; 2]).await;
    b.reads("look further", &[22_000; 5]).await;
    assert!(b.of("context_reset").len() > 1);
    let before = (b.engine.messages.clone(), b.engine.measured);
    b.restart().await;
    assert_eq!((b.engine.messages.clone(), b.engine.measured), before);
}

#[tokio::test]
async fn old_output_goes_before_anything_is_summed_up_but_never_the_newest() {
    let mut b = Bench::new(SMALL, vec![]).await;
    b.reads("look around", &[11_000; 6]).await;
    b.reads("look further", &[4_000; 6]).await;
    assert_eq!(b.of("context_evicted").len(), 1);
    assert!(b.of("context_reset").is_empty() && b.summaries().is_empty());
    let before = (b.engine.messages.clone(), b.engine.measured);
    b.restart().await;
    assert_eq!((b.engine.messages.clone(), b.engine.measured), before);
}

#[tokio::test]
async fn what_a_provider_has_counted_counts_after_a_restart() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("look around", &[29_000]).await;
    let measured = b.engine.measured.unwrap();
    assert_eq!(measured.tokens, size(b.requests().last().unwrap()));
    b.restart().await;
    assert_eq!(b.engine.measured, Some(measured));
}

#[tokio::test]
async fn an_agents_own_bill_is_not_the_size_of_this_chat() {
    let mut b = Bench::new(200_000, vec![]).await;
    let used = Usage {
        input_tokens: 150_000,
        ..Usage::default()
    };
    b.engine.push_user("hello", "user").unwrap();
    b.engine.bill_agent("claude", used, Duration::ZERO).unwrap();
    b.engine.push_answer("hi", "").unwrap();
    b.restart().await;
    assert_eq!(b.engine.measured, None);
}

#[tokio::test]
async fn the_bill_of_a_summary_does_not_hide_that_of_the_answer_beside_it() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.engine.push_user("hello", "user").unwrap();
    let bill = |tokens, purpose: Option<&str>| CostRecord {
        backend: MODEL.into(),
        usage: Usage {
            input_tokens: tokens,
            ..Usage::default()
        },
        latency_ms: 0,
        cost_usd: None,
        billing: "metered".into(),
        purpose: purpose.map(String::from),
    };
    b.engine.charge(&bill(9_000, None)).unwrap();
    b.engine.charge(&bill(100_000, Some(SUMMARY))).unwrap();
    b.engine.push_answer("hi", "").unwrap();
    b.restart().await;
    assert_eq!(b.engine.measured, Some(Measured::anew(1, 9_000)));
}

#[tokio::test]
async fn only_what_came_after_the_count_is_counted_as_dense_text() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("look around", &[29_000]).await;
    let counted = b.engine.measured.unwrap();
    let new = context::bytes(&b.engine.messages[counted.messages..]);
    b.engine.push_user(&"1".repeat(10_000), "user").unwrap();
    let expected = counted.tokens + (new + 10_000).div_ceil(2);
    assert_eq!(b.engine.context_size(), expected);
}

#[tokio::test]
async fn shortening_after_a_restart_keeps_the_list_of_tasks() {
    let mut b = Bench::new(64_000, vec![]).await;
    let todos = json!({"todos": [{"text": "port the lexer", "status": "in_progress"}]});
    b.answer(call("todo", todos));
    b.reads("look around", &[29_000, 29_000]).await;
    b.restart().await;
    b.reads("look further", &[29_000; 3]).await;
    assert_eq!(b.of("context_reset").len(), 1);
    assert!(
        b.packet()
            .contains("## Task list\n- [in_progress] port the lexer"),
        "{}",
        b.packet()
    );
}

#[tokio::test]
async fn what_the_user_said_and_decided_needs_no_summary() {
    let mut b = Bench::with(200_000, vec![], |config| {
        config.permissions.ask = vec!["bash".into()];
    })
    .await;
    b.engine.approve_plan("1. move the parser").unwrap();
    b.answer(call("bash", json!({"command": "rm -r build"})));
    b.answer(call("ask", json!({"question": "Which database?"})));
    b.reads("never touch the\nold migrations", &[4_000]).await;
    b.reads("go on", &[29_000; 2]).await;
    b.reads("and on", &[]).await;
    assert_eq!(b.compact("").await, Compacted::Done);
    let packet = b.packet();
    for part in [
        "## Plan the user approved\n1. move the parser",
        "\n- never touch the\n  old migrations\n- go on",
        "\n- no to bash {\"command\":\"rm -r build\"}: use the script in tools/ for that",
        "\n- asked \"Which database?\": postgres",
        "\n- go-on-0.txt\n- never-touch-the-old-migrations-0.txt",
    ] {
        assert!(packet.contains(part), "{part}\n\nis not in\n\n{packet}");
    }
    assert!(!packet.contains("- and on"), "it stays in the conversation");
    assert!(!packet.contains("Current request"), "nothing is asked for");
}

/// A PDF with so many pages, for the next message.
async fn attach(b: &mut Bench, name: &str, pages: usize) {
    let path = b.dir.path().join(name);
    let text = format!("%PDF-1.4\n% {name}\n{}", "<</Type /Page>>\n".repeat(pages));
    std::fs::write(&path, text).unwrap();
    let never = CancellationToken::new();
    b.engine.attach_files(&[path], &never).await.unwrap();
}

fn attached(messages: &[Message]) -> Vec<&str> {
    media::all(messages).map(|one| one.name.as_str()).collect()
}

#[tokio::test]
async fn what_the_user_attached_goes_on_as_far_as_there_is_room_and_can_be_seen_again() {
    let mut b = Bench::new(SMALL, vec![]).await;
    for (name, pages) in [("first.pdf", 2), ("second.pdf", 3), ("third.pdf", 3)] {
        attach(&mut b, name, pages).await;
        b.reads(&format!("look at {name}"), &[400]).await;
    }
    b.told();
    b.reads("look further", &[22_000]).await;
    assert_eq!(b.compact("the names").await, Compacted::Done);
    assert_eq!(attached(&b.engine.messages), ["first.pdf", "third.pdf"]);
    let packet = b.packet().to_owned();
    let line = |name: &str| {
        let line = packet
            .lines()
            .find(|line| line.starts_with(&format!("- {name}: ")));
        line.unwrap_or_else(|| panic!("{name} is not in {packet}"))
            .to_owned()
    };
    assert!(line("first.pdf").contains("comes with this message"));
    let left_out = line("second.pdf");
    let told = b.told();
    let gone = told.iter().filter(|text| text.contains("no longer sees"));
    assert_eq!(
        gone.collect::<Vec<_>>(),
        ["The model no longer sees second.pdf, to save room."]
    );

    let before = (b.engine.messages.clone(), b.engine.measured);
    b.restart().await;
    assert_eq!((b.engine.messages.clone(), b.engine.measured), before);
    // The place that the model is told is open to it.
    let (_, path) = left_out.rsplit_once(": ").unwrap();
    b.answer(call("read", json!({"path": path})));
    b.answer(say("seen"));
    b.turn("the second one again").await;
    let shown = b.requests().pop().unwrap();
    let Some(Message::Tool { results }) = shown.messages.last() else {
        panic!("no result")
    };
    assert_eq!(results[0].attachments.len(), 1, "{results:?}");

    // A second summary knows them too, although the first took the place of the messages.
    b.reads("and more", &[22_000]).await;
    assert_eq!(b.compact("the names").await, Compacted::Done);
    for name in ["first.pdf", "second.pdf", "third.pdf"] {
        assert!(
            b.packet().contains(&format!("- {name}: ")),
            "{}",
            b.packet()
        );
    }
}

#[tokio::test]
async fn a_picture_that_the_provider_refuses_does_not_stop_the_summary() {
    let mut b = Bench::new(SMALL, vec![]).await;
    let picture = b.dir.path().join("1.png");
    std::fs::write(&picture, crate::picture::tests::png(40, 30)).unwrap();
    let never = CancellationToken::new();
    b.engine.attach_files(&[picture], &never).await.unwrap();
    b.reads("look at it", &[400]).await;
    let refusal = fails(BackendErrorKind::InvalidRequest);
    b.model.instead.lock().unwrap().push(refusal);
    assert_eq!(b.compact("all").await, Compacted::Done);
    let sent: Vec<usize> = b.summaries().iter().map(|r| r.media.len()).collect();
    assert_eq!(sent, [1, 0]);
    assert_eq!(attached(&b.engine.messages), ["1.png"]);
}

#[tokio::test]
async fn what_the_user_added_during_the_work_is_told_once_after_a_summary() {
    let mut b = Bench::new(SMALL, vec![]).await;
    let added = "and keep the names";
    b.engine.pending.add(added, When::NextStep);
    b.reads("look around", &[22_000; 4]).await;
    assert!(!b.of("context_reset").is_empty());
    let all = format!("{:?}", b.engine.messages);
    assert_eq!(all.matches(added).count(), 1, "{all}");
}

#[tokio::test]
async fn a_file_whose_message_was_given_back_is_not_in_the_summary() {
    let mut b = Bench::new(SMALL, vec![]).await;
    b.reads("look around", &[400]).await;
    attach(&mut b, "secret.pdf", 1).await;
    b.answer(fails(BackendErrorKind::InvalidRequest));
    b.answer(fails(BackendErrorKind::InvalidRequest));
    let never = CancellationToken::new();
    assert!(b.engine.turn("never answered", &never).await.is_err());
    b.model.script.lock().unwrap().clear();
    b.reads("look further", &[400]).await;
    assert_eq!(b.compact("all").await, Compacted::Done);
    assert!(attached(&b.engine.messages).is_empty());
    let packet = b.packet();
    assert!(packet.contains("look further"), "{packet}");
    assert!(
        !packet.contains("secret.pdf") && !packet.contains("never answered"),
        "{packet}"
    );
}

#[tokio::test]
async fn instructions_that_were_told_in_the_chat_hold_after_a_summary() {
    let mut b = Bench::new(SMALL, vec![]).await;
    b.reads("look around", &[4_000]).await;
    let rules = b.dir.path().join("AGENTS.md");
    std::fs::write(&rules, "use tabs").unwrap();
    b.reads("look further", &[22_000]).await;
    assert!(
        !b.requests()
            .pop()
            .unwrap()
            .system
            .concat()
            .contains("use tabs")
    );
    assert_eq!(b.compact("the names").await, Compacted::Done);

    let last = async |b: &mut Bench| {
        b.reads("go on", &[400]).await;
        let last = b.requests().pop().unwrap();
        (last.system.concat(), format!("{:?}", last.messages))
    };
    let (system, messages) = last(&mut b).await;
    assert_eq!(system.matches("use tabs").count(), 1);
    assert!(!messages.contains("use tabs"), "{messages}");
    b.restart().await;
    let (system, messages) = last(&mut b).await;
    assert_eq!(system.matches("use tabs").count(), 1);
    assert!(!messages.contains("use tabs"), "{messages}");
}

#[tokio::test]
async fn news_of_the_instructions_beside_a_summary_moves_nothing_after_a_restart() {
    let mut b = Bench::new(SMALL, vec![]).await;
    b.reads("look around", &[22_000]).await;
    // They change between two steps, so the news of it stand alone between a result and an answer.
    let rules = json!({"path": "AGENTS.md", "content": "use tabs\n"});
    b.answer(call("write", rules));
    b.reads("write the rules", &[4_000]).await;
    assert_eq!(b.compact("").await, Compacted::Done);
    let is_news = |message: &Message| matches!(message, Message::User { text, .. } if text.starts_with("Instructions from"));
    let mut before = b.engine.messages.clone();
    assert_eq!(
        before.iter().filter(|m| is_news(m)).count(),
        1,
        "{before:?}"
    );
    before.retain(|message| !is_news(message));
    b.restart().await;
    assert_eq!(b.engine.messages, before);
    let known = b.engine.measured.unwrap().messages;
    assert!(known <= before.len(), "{known} of {}", before.len());
    assert!(
        b.engine
            .prompt
            .instructions
            .as_deref()
            .unwrap()
            .contains("use tabs")
    );
}

#[tokio::test]
async fn a_file_is_read_again_before_an_edit_unless_its_text_stayed() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("old", &[29_000; 3]).await;
    b.reads("new", &[3_000]).await;
    assert_eq!(b.compact("").await, Compacted::Done);
    let path = |name: &str| b.engine.workspace.resolve(name).unwrap();
    let state = b.engine.state.lock().unwrap();
    assert!(state.seen.contains_key(&path("new-0.txt")));
    assert!(!state.seen.contains_key(&path("old-0.txt")));
    drop(state);
    let packet = b.packet();
    let files = "\n- new-0.txt (its text is below)\n- old-2.txt (its text is below)\n- old-1.txt\n- old-0.txt";
    assert!(packet.contains(files), "{packet}");
}

#[tokio::test]
async fn a_file_that_somebody_else_changed_is_marked() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("old", &[29_000; 3]).await;
    b.reads("new", &[3_000]).await;
    std::fs::write(b.dir.path().join("old-0.txt"), "other").unwrap();
    b.compact("").await;
    let mark = "\n- old-0.txt (somebody else changed it since)";
    assert!(b.packet().contains(mark), "{}", b.packet());
}

#[tokio::test]
async fn a_summary_is_asked_for_with_what_the_provider_has_in_its_cache() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("old", &[29_000; 3]).await;
    let last = b.requests().pop().unwrap();
    b.compact("").await;
    let [asked] = &b.summaries()[..] else {
        panic!("one summary")
    };
    assert_eq!(
        (&asked.system, asked.tools.len()),
        (&last.system, last.tools.len())
    );
    assert!(asked.messages.starts_with(&last.messages));
    let costs = b.of("cost_recorded");
    let cost = costs.last().unwrap();
    assert_eq!(cost["purpose"], "summary");
    assert!(
        cost["usage"]["cache_read_tokens"].as_u64() > Some(20_000),
        "{cost}"
    );
}

#[tokio::test]
async fn a_conversation_too_long_for_its_own_summary_is_told_as_text() {
    let mut b = Bench::new(24_000, vec![]).await;
    b.reads("look around", &[9_000, 9_000, 9_000, 9_000, 9_000])
        .await;
    let summaries = b.summaries();
    assert!(!summaries.is_empty());
    for asked in &summaries {
        assert!(asked.tools.is_empty());
        assert!(size(asked) + asked.max_tokens as usize <= 24_000);
    }
    assert_eq!(b.packet().matches("SUMMARY").count(), 1);
}

#[tokio::test]
async fn a_summary_that_the_provider_finds_too_long_is_tried_with_less() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("old", &[29_000; 5]).await;
    b.reads("new", &[3_000]).await;
    let too_long = || fails(BackendErrorKind::ContextOverflow);
    *b.model.instead.lock().unwrap() = vec![too_long(), too_long(), too_long()];
    b.compact("").await;
    let sizes: Vec<usize> = b.summaries().iter().map(size).collect();
    assert_eq!(sizes.len(), 4);
    assert!(sizes.is_sorted_by(|a, b| a > b), "{sizes:?}");
    assert!(b.packet().contains("SUMMARY 1"));
}

#[tokio::test]
async fn an_answer_that_is_no_summary_gets_one_reminder() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("old", &[29_000; 3]).await;
    b.reads("new", &[3_000]).await;
    let other = || say("Sure, I go on with the parser.");
    *b.model.instead.lock().unwrap() = vec![other()];
    assert_eq!(b.compact("").await, Compacted::Done);
    assert_eq!(b.summaries().len(), 2);

    b.reads("newer", &[29_000; 3]).await;
    *b.model.instead.lock().unwrap() = vec![other(), other()];
    let before = b.engine.messages.clone();
    let failed = b.engine.compact("", &CancellationToken::new()).await;
    assert!(failed.unwrap_err().to_string().contains("no summary"));
    assert_eq!(b.engine.messages, before, "everything stays as it was");
    assert_eq!(b.paid_summaries(), 4, "all of them were paid for");
}

#[tokio::test]
async fn a_second_summary_builds_on_the_first() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("one", &[29_000; 3]).await;
    b.reads("two", &[3_000]).await;
    b.compact("").await;
    b.reads("three", &[29_000; 3]).await;
    b.reads("four", &[3_000]).await;
    b.compact("").await;
    let last = b.summaries().pop().unwrap();
    let Some(Message::User { text, .. }) = last.messages.last() else {
        panic!()
    };
    assert!(text.contains("Update the handoff"));
    assert!(matches!(&last.messages[0], Message::User { text, .. } if text.contains("SUMMARY 1")));
    assert!(b.packet().contains("SUMMARY 2") && !b.packet().contains("SUMMARY 1"));
    assert!(b.packet().contains("\n- one\n- two\n- three"));
}

#[tokio::test]
async fn the_user_can_say_what_to_keep_and_is_told_the_price() {
    let mut b = Bench::new(200_000, vec![]).await;
    assert_eq!(b.compact("").await, Compacted::Nothing);
    b.reads("one", &[29_000; 3]).await;
    b.reads("two", &[3_000]).await;
    b.told();
    assert_eq!(
        b.compact("the names of the endpoints").await,
        Compacted::Done
    );
    let told = b.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0], "conversation shortened, under $0.01");
    let asked = b.summaries().pop().unwrap();
    assert!(
        matches!(asked.messages.last(), Some(Message::User { text, .. }) if text.contains("the names of the endpoints"))
    );

    assert_eq!(b.compact("").await, Compacted::Nothing);
    assert_eq!(b.summaries().len(), 1);
    assert_eq!(b.compact("only the endpoints").await, Compacted::Done);
}

#[tokio::test]
async fn going_back_past_a_shortening_brings_the_whole_conversation_again() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("one", &[29_000; 3]).await;
    b.reads("two", &[3_000]).await;
    let whole = b.engine.messages.clone();
    b.reads("three", &[3_000]).await;
    b.compact("").await;
    let shortened = b.engine.messages.clone();
    b.engine.undo(None).await.unwrap();
    assert_eq!(b.engine.messages, whole);
    b.engine.redo().await.unwrap();
    assert_eq!(b.engine.messages, shortened);
}

/// Too small for a summary ahead: the limit is at 32,000, and 8,000 stay word for word.
const SMALL: u32 = 40_000;
/// 200,000 tokens: the limit is at 170,000, and a summary is begun ahead at about 112,000.
const LARGE: u32 = 200_000;
/// Brings the conversation there, in files that each fit into one answer of the tool.
const NEARLY: [usize; 13] = [29_000; 13];

#[tokio::test]
async fn a_summary_is_written_ahead_and_takes_the_place_when_it_is_needed() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.reads("one", &NEARLY).await;
    b.until(1).await;
    let ready = b.until_ready().await;
    assert!(ready.starts_with("a summary is ready"), "{ready}");
    assert!(ready.contains(", $0."), "{ready}");
    assert!(b.of("context_reset").is_empty(), "it is not needed yet");
    let asked = b.summaries().pop().unwrap();
    let steps: Vec<Request> = b.requests();
    let steps = steps.iter().filter(|r| !is_for_a_summary(r));
    let known = steps.filter(|r| asked.messages.starts_with(&r.messages));
    assert!(known.count() > 8, "the provider has it in its cache");

    b.reads("two", &[29_000; 6]).await;
    assert_eq!(b.of("context_reset").len(), 1);
    assert_eq!(b.summaries().len(), 1, "nobody waited for another one");
    assert!(b.packet().contains("SUMMARY 1"));
    let told = b.told();
    assert!(
        told.contains(&"conversation shortened".to_owned()),
        "{told:?}"
    );
    // What came after the part it covers is all there, with older outputs cut.
    let kept = &b.engine.messages[1..];
    assert!(calls_of(kept) >= 6, "{}", calls_of(kept));
    let kept = &b.of("context_reset")[0]["kept"];
    let kept = kept.as_array().unwrap();
    assert!(kept.contains(&json!(1_250)) && kept.ends_with(&[Value::Null, Value::Null]));
    assert_ledger_closed(&b.engine);
    let before = b.engine.messages.clone();
    b.restart().await;
    assert_eq!(b.engine.messages, before);
}

#[tokio::test]
async fn what_a_summary_written_ahead_costs_is_in_the_session_as_what_it_is() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.reads("one", &NEARLY).await;
    b.until_ready().await;
    b.engine.settle().unwrap();
    b.engine.settle().unwrap();
    let costs = b.of("cost_recorded");
    let summaries: Vec<_> = costs.iter().filter(|c| c["purpose"] == "summary").collect();
    assert_eq!(summaries.len(), 1, "once");
    assert_eq!(summaries[0]["billing"], "metered");
}

#[tokio::test]
async fn compact_uses_what_was_written_ahead_unless_the_user_has_a_wish() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.reads("one", &NEARLY).await;
    b.until_ready().await;
    assert_eq!(b.compact("").await, Compacted::Done);
    assert_eq!(b.summaries().len(), 1);

    let mut b = Bench::new(LARGE, vec![]).await;
    b.reads("one", &NEARLY).await;
    b.until_ready().await;
    assert_eq!(b.compact("the endpoints").await, Compacted::Done);
    assert_eq!(b.summaries().len(), 2);
}

#[tokio::test]
async fn nothing_is_written_ahead_where_it_would_cost_too_much_or_serve_nobody() {
    let begun = async |b: &mut Bench| {
        b.reads("one", &NEARLY).await;
        let run = b.engine.is_ahead();
        b.engine.stop_ahead().unwrap();
        run
    };
    let mut b = Bench::new(LARGE, vec![]).await;
    assert!(begun(&mut b).await);

    // The turn has cost most of this already.
    let mut b = Bench::with(LARGE, vec![], |config| config.max_turn_usd = 0.38).await;
    assert!(!begun(&mut b).await);
}

#[tokio::test]
async fn where_nobody_watches_no_summary_goes_on_after_the_last_answer() {
    // Enough only with the last request.
    let enough = &NEARLY[..11];
    for watched in [true, false] {
        let mut b = Bench::new(LARGE, vec![]).await;
        if !watched {
            b.engine.consent.approver = Arc::new(DenyAll);
        }
        b.reads("one", enough).await;
        assert_eq!(b.engine.is_ahead(), watched);
    }
    // One that was begun while the work went on.
    let mut b = Bench::new(LARGE, vec![]).await;
    b.engine.consent.approver = Arc::new(DenyAll);
    b.model.slow.store(true, Relaxed);
    b.reads("one", &NEARLY).await;
    assert!(!b.engine.is_ahead());
}

#[tokio::test]
async fn a_model_on_this_computer_writes_no_summary_ahead() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.model = Arc::new(Counts::new(LARGE, true, vec![]));
    b.engine.router.insert(MODEL, b.model.clone());
    b.reads("one", &NEARLY).await;
    assert!(!b.engine.is_ahead());
}

#[tokio::test]
async fn going_back_drops_a_summary_of_what_is_gone_and_its_cost_stays() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.reads("one", &NEARLY).await;
    b.until_ready().await;
    b.engine.undo(None).await.unwrap();
    assert!(!b.engine.is_ahead());
    assert_eq!(b.paid_summaries(), 1);
}

#[tokio::test]
async fn a_stopped_turn_stops_the_summary_beside_it_and_what_it_used_is_paid() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.model.slow.store(true, Relaxed);
    b.reads("one", &NEARLY).await;
    b.until(1).await;
    let stop = CancellationToken::new();
    stop.cancel();
    b.told();
    b.engine.turn("two", &stop).await.unwrap();
    assert!(!b.engine.is_ahead());
    assert_eq!(
        b.told(),
        ["stopped a summary that was being written, $0.01"]
    );
    assert_eq!(b.paid_summaries(), 1);

    // One that is ready stays.
    let mut b = Bench::new(LARGE, vec![]).await;
    b.reads("one", &NEARLY).await;
    b.until_ready().await;
    b.engine.turn("two", &stop).await.unwrap();
    assert!(b.engine.is_ahead());
}

#[tokio::test]
async fn leaving_the_chat_ends_the_summary_beside_it_and_writes_down_its_cost() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.model.slow.store(true, Relaxed);
    b.reads("one", &NEARLY).await;
    b.until(1).await;
    assert_eq!(b.paid_summaries(), 0);
    // It ends the first engine and opens the session again.
    b.restart().await;
    assert_eq!(b.paid_summaries(), 1);
    // The runtime drops a stopped task at its next turn.
    extend::eventually(|| Arc::strong_count(&b.model.may_end) == 1).await;
}

#[tokio::test]
async fn work_that_needs_the_summary_now_waits_for_the_one_that_is_being_written() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.model.slow.store(true, Relaxed);
    b.reads("one", &NEARLY).await;
    let may_end = b.model.may_end.clone();
    let release = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        may_end.add_permits(1);
    };
    tokio::join!(b.reads("two", &[29_000; 6]), release);
    assert_eq!(b.summaries().len(), 1);
    assert_eq!(b.of("context_reset").len(), 1);

    // And stops waiting when the user stops it.
    let mut b = Bench::new(LARGE, vec![]).await;
    b.model.slow.store(true, Relaxed);
    b.reads("one", &NEARLY).await;
    b.until(1).await;
    let stop = CancellationToken::new();
    let later = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.cancel();
    };
    let (done, ()) = tokio::join!(b.engine.compact("", &stop), later);
    assert!(matches!(done, Err(Error::Cancelled)));
    assert!(!b.engine.is_ahead());
    assert!(b.of("context_reset").is_empty());
}

#[tokio::test]
async fn a_summary_that_fell_far_behind_is_written_anew() {
    // The limit is at 108,800, and the first one is begun at about 58,000.
    let mut b = Bench::new(128_000, vec![]).await;
    b.reads("one", &[29_000, 29_000, 29_000, 29_000, 29_000, 12_000])
        .await;
    b.until_ready().await;
    // More than two fifths of the limit, in what the user says, which nothing cuts.
    for _ in 0..7 {
        b.answer(say("I see"));
        b.turn(&"line of log\n".repeat(1_625)).await;
    }
    b.until(2).await;
    assert_eq!(b.paid_summaries(), 1);
    assert!(b.of("context_reset").is_empty());
    let measured = b.engine.measured;
    b.restart().await;
    assert_eq!(b.engine.measured, measured);
}

#[tokio::test]
async fn after_two_that_failed_no_other_is_written_ahead() {
    let mut b = Bench::new(LARGE, vec![]).await;
    let refused = || fails(BackendErrorKind::InvalidRequest);
    *b.model.instead.lock().unwrap() = vec![refused(), refused()];
    b.reads("one", &NEARLY).await;
    b.reads("two", &[400; 4]).await;
    assert_eq!(b.summaries().len(), 2);
    assert!(!b.engine.is_ahead() && b.of("context_reset").is_empty());
}

#[tokio::test]
async fn a_failed_one_is_written_again_when_it_is_needed() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.reads("one", &NEARLY).await;
    b.until_ready().await;
    b.engine.forget_ahead().unwrap();
    *b.model.instead.lock().unwrap() = vec![fails(BackendErrorKind::InvalidRequest)];
    b.reads("two", &[400]).await;
    b.until(2).await;
    assert_eq!(b.compact("").await, Compacted::Done);
    assert_eq!(b.summaries().len(), 3);
}

#[tokio::test]
async fn helpers_write_no_summary_ahead() {
    let mut b = Bench::new(LARGE, vec![]).await;
    b.engine.helper = true;
    b.reads("one", &NEARLY).await;
    assert!(b.summaries().is_empty());
}

#[tokio::test]
async fn a_provider_that_knows_better_is_believed() {
    let mut b = Bench::new(200_000, vec![]).await;
    b.reads("one", &[29_000; 4]).await;
    // Before the summary it tries a shorter answer, and without old output.
    for _ in 0..4 {
        b.answer(fails(BackendErrorKind::ContextOverflow));
    }
    b.reads("two", &[]).await;
    assert_eq!(b.of("context_evicted").len(), 1);
    assert_eq!(b.of("context_reset").len(), 1);
    let asked = b.summaries();
    assert!(
        asked.iter().all(|r| r.tools.is_empty()),
        "not sent again as it is"
    );
    // Two bytes a token are the least that a text has, so what stays surely fits.
    let kept = context::bytes(&b.engine.messages[1..]);
    assert!(kept <= 30_000 + 100, "{kept}");
}

#[tokio::test]
async fn another_model_for_summaries_gets_the_conversation_as_text() {
    const OTHER: &str = "anthropic/claude-haiku-5-5";
    let mut b = Bench::with(LARGE, vec![], |config| {
        config.roles.insert(Role::Compact, OTHER.into());
    })
    .await;
    let other = Arc::new(Counts::new(LARGE, false, vec![]));
    b.engine.router.insert(OTHER, other.clone());
    b.reads("old", &[29_000; 3]).await;
    b.reads("new", &[3_000]).await;
    assert_eq!(b.compact("").await, Compacted::Done);
    assert!(b.summaries().is_empty());
    let asked = other.asked.lock().unwrap();
    let [asked] = &asked[..] else {
        panic!("one summary")
    };
    assert!(asked.tools.is_empty());
    assert!(
        matches!(&asked.messages[..], [Message::User { text, .. }] if text.contains("USER: old"))
    );
}

/// A vendor's agent, which may be able to shorten its own conversation.
struct Vendor {
    shortens: bool,
    asked: StdMutex<Vec<Delegation>>,
}

#[async_trait]
impl AgentBackend for Vendor {
    fn id(&self) -> &str {
        "claude"
    }
    fn family(&self) -> &str {
        "anthropic"
    }
    fn available(&self) -> bool {
        true
    }
    fn shortens(&self) -> bool {
        self.shortens
    }
    async fn run(
        &self,
        task: Delegation,
        _: LiveSink,
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        self.asked.lock().unwrap().push(task);
        Ok(DelegationResult {
            agent: "claude".into(),
            status: DelegateStatus::Completed,
            summary: String::new(),
            session_ref: Some("after".into()),
            usage: None,
            exit_code: Some(0),
            trace_path: None,
            lost: false,
        })
    }
}

#[tokio::test]
async fn an_agent_with_a_conversation_of_its_own_is_asked_only_if_it_can_shorten_it() {
    let mut b = Bench::new(LARGE, vec![]).await;
    let ask = async |b: &mut Bench, shortens| {
        let agent = Arc::new(Vendor {
            shortens,
            asked: StdMutex::default(),
        });
        let never = CancellationToken::new();
        let done = b
            .engine
            .compact_agent(agent.clone(), "claude:opus", "the names", &never);
        let done = done.await.unwrap();
        let mut asked = agent.asked.lock().unwrap();
        (done, asked.pop())
    };
    let (done, asked) = ask(&mut b, false).await;
    assert_eq!(done, Compacted::Alone("claude".into()));
    assert!(asked.is_none());
    let (done, asked) = ask(&mut b, true).await;
    assert_eq!(done, Compacted::Nothing, "it has no conversation yet");
    assert!(asked.is_none());

    b.engine
        .agent_sessions
        .insert("claude".into(), "before".into());
    let (done, asked) = ask(&mut b, true).await;
    assert_eq!(done, Compacted::Done);
    let asked = asked.unwrap();
    assert_eq!(asked.objective, "/compact the names");
    assert_eq!(asked.resume.as_deref(), Some("before"));
    assert_eq!(asked.model.as_deref(), Some("opus"));
    assert!(matches!(asked.access, DelegateAccess::ReadOnly));
    b.restart().await;
    assert_eq!(b.engine.agent_sessions["claude"], "after");
}
