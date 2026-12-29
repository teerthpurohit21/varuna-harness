//! Files named with `@`, against real files and a scripted model.

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::super::shown::{Moment, Shown, shown};
use super::super::tests::{Bench, bench, call, fails, say, test_config};
use super::super::undo::typed;
use super::super::{Engine, Stop, rebuild};
use super::*;
use crate::BackendErrorKind;
use crate::pending::When;
use crate::protocol::{LiveEvent, LiveSink, Message};

fn in_folder(files: &[&str]) -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    for file in files {
        let file = dir.path().join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "x").unwrap();
    }
    let workspace = Workspace::at(dir.path()).unwrap();
    (dir, workspace)
}

fn found(message: &str) -> Vec<String> {
    let files = [
        "src/a.rs",
        "my notes.md",
        "claude",
        "c#7",
        "openai/client.py",
    ];
    let (_dir, workspace) = in_folder(&files);
    let files = files_in(message, &workspace);
    files.iter().map(Named::to_string).collect()
}

fn files_in(message: &str, workspace: &Workspace) -> Vec<Named> {
    super::files(message, workspace, &Config::default())
}

#[test]
fn a_file_is_named_with_or_without_lines_and_in_quotes() {
    for (message, is) in [
        ("fix @src/a.rs please", "src/a.rs"),
        ("@src/a.rs#20-45", "src/a.rs, lines 20-45"),
        ("@src/a.rs#20", "src/a.rs, line 20"),
        ("@src/a.rs#20-", "src/a.rs, from line 20 on"),
        ("@src/a.rs:20-45", "src/a.rs, lines 20-45"),
        ("(see @src/a.rs#3), then", "src/a.rs, line 3"),
        ("what is in @src/?", "src/"),
        ("read @\"my notes.md\"#2 now", "my notes.md, line 2"),
        ("read @\"my notes.md\".", "my notes.md"),
        ("@c#7", "c#7"),
        ("@openai/client.py:12", "openai/client.py, line 12"),
    ] {
        assert_eq!(found(message), [is], "{message}");
    }
    assert_eq!(found("@src/a.rs and @src/a.rs"), ["src/a.rs"]);
}

#[test]
fn what_only_looks_like_a_file_is_none() {
    for message in [
        "mail me@src/a.rs",
        "@nowhere.rs",
        "@claude look",
        "@../outside",
        "@/etc/hostname",
        "@",
        "@\"my notes.md",
        "<untrusted source=\"x\">\n@src/a.rs\n</untrusted>",
    ] {
        assert!(found(message).is_empty(), "{message}");
    }
    assert_eq!(found("@src/a.rs#45-20"), [""; 0]);
}

fn first_message(b: &Bench) -> String {
    let seen = b.seen.lock().unwrap();
    let Some(Message::User { text, .. }) = seen[0].messages.last() else {
        panic!("{:?}", seen[0].messages)
    };
    text.clone()
}

fn notices(events: &mut UnboundedReceiver<LiveEvent>) -> Vec<String> {
    let mut all = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Notice { text } = event {
            all.push(text);
        }
    }
    all
}

fn listen(engine: &mut Engine) -> UnboundedReceiver<LiveEvent> {
    let (live, events) = unbounded_channel();
    engine.live = LiveSink::new(live);
    events
}

#[tokio::test]
async fn the_model_gets_the_lines_and_the_chat_shows_what_was_typed() {
    let mut b = bench(test_config(), vec![say("I see.")], vec![]).await;
    std::fs::write(b.dir.path().join("n.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    let mut events = listen(&mut b.engine);
    let never = CancellationToken::new();
    let message = "explain @n.txt#2-3";
    b.engine.turn(message, &never).await.unwrap();

    let sent = first_message(&b);
    assert!(sent.starts_with(message), "{sent}");
    assert!(
        sent.contains("<untrusted source=\"n.txt\">") && sent.contains("2\ttwo"),
        "{sent}"
    );
    assert!(sent.contains("3\tthree") && !sent.contains("1\tone") && !sent.contains("4\tfour"));
    assert_eq!(notices(&mut events), ["Attached: n.txt, lines 2-3"]);

    let said = b
        .engine
        .session
        .events()
        .iter()
        .find(|e| e.kind == "user_message");
    assert_eq!(typed(said.unwrap()).as_deref(), Some(message));
    let again = shown(&b.engine.session.now().events);
    let asked = |moment: &Moment| matches!(&moment.what, Shown::Asked(text, _) if text == message);
    assert!(again.iter().any(asked));
    let Message::User { text, .. } = &rebuild(&b.engine.session.now().events)[0] else {
        panic!("the user began")
    };
    assert_eq!(*text, sent);
}

#[tokio::test]
async fn a_folder_is_listed_and_an_attached_file_can_be_changed_at_once() {
    let edit = call("edit", json!({"path": "a.txt", "old": "one", "new": "two"}));
    let mut b = bench(test_config(), vec![edit, say("Done.")], vec![]).await;
    std::fs::create_dir(b.dir.path().join("lib")).unwrap();
    std::fs::write(b.dir.path().join("lib/x.rs"), "").unwrap();
    let never = CancellationToken::new();
    b.engine
        .turn("change @a.txt like @lib/", &never)
        .await
        .unwrap();
    assert!(first_message(&b).contains("x.rs"));
    let changed = std::fs::read_to_string(b.dir.path().join("a.txt")).unwrap();
    assert_eq!(changed, "two\n");
}

#[tokio::test]
async fn what_the_model_may_not_read_is_not_attached_either() {
    let mut config = test_config();
    config.permissions.deny = vec!["read(private/**)".into()];
    config.permissions.ask = vec!["read(a.txt)".into()];
    let mut b = bench(config, vec![say("ok")], vec![]).await;
    std::fs::create_dir(b.dir.path().join("private")).unwrap();
    for file in ["private/x", ".env"] {
        std::fs::write(b.dir.path().join(file), "KEY=hidden").unwrap();
    }
    let mut events = listen(&mut b.engine);
    let never = CancellationToken::new();
    let message = "read @private/x @.env @a.txt";
    b.engine.turn(message, &never).await.unwrap();
    assert_eq!(first_message(&b), message);
    let told = notices(&mut events);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told[0].starts_with("private/x was not attached: "),
        "{told:?}"
    );
    assert!(told[1].starts_with(".env was not attached: "), "{told:?}");
}

#[tokio::test]
async fn too_much_at_once_stays_a_name() {
    let mut b = bench(test_config(), vec![say("ok")], vec![]).await;
    for name in ["x", "y", "z"] {
        let line = name.repeat(99) + "\n";
        std::fs::write(b.dir.path().join(name), line.repeat(400)).unwrap();
    }
    let mut events = listen(&mut b.engine);
    let never = CancellationToken::new();
    b.engine.turn("compare @x @y @z", &never).await.unwrap();
    let sent = first_message(&b);
    assert!(sent.len() < MAX_BYTES + 1_000, "{}", sent.len());
    assert!(
        sent.contains("continue with offset"),
        "a long file says where it goes on"
    );
    let told = notices(&mut events);
    assert!(
        told[0].starts_with("z was not attached: together"),
        "{told:?}"
    );
    assert_eq!(told[1], "Attached: x; y");
}

#[tokio::test]
async fn the_rules_of_its_folder_come_with_a_file() {
    let mut b = bench(test_config(), vec![say("ok")], vec![]).await;
    std::fs::create_dir(b.dir.path().join("lib")).unwrap();
    std::fs::write(b.dir.path().join("lib/AGENTS.md"), "Use tabs.").unwrap();
    std::fs::write(b.dir.path().join("lib/x.rs"), "fn x() {}").unwrap();
    let never = CancellationToken::new();
    b.engine.turn("look at @lib/x.rs", &never).await.unwrap();
    assert!(first_message(&b).contains("Use tabs."));
}

#[tokio::test]
async fn a_message_in_the_middle_of_a_turn_brings_its_files_too() {
    let read = call("ls", json!({}));
    let mut b = bench(test_config(), vec![read, say("ok")], vec![]).await;
    b.engine.pending.add("and @a.txt", When::NextStep);
    let never = CancellationToken::new();
    let done = b.engine.turn("look around", &never).await.unwrap();
    assert_eq!(done.stop, Stop::Done);
    let mut events = b.engine.session.events().iter();
    let said = events.rfind(|e| e.kind == "user_message").unwrap();
    assert_eq!(typed(said).as_deref(), Some("and @a.txt"));
    assert!(said.payload["text"].as_str().unwrap().contains("1\tone"));
}

#[tokio::test]
async fn a_message_that_nobody_read_waits_again_without_its_files() {
    let script = vec![fails(BackendErrorKind::Auth)];
    let mut b = bench(test_config(), script, vec![]).await;
    b.engine.pending.add("and @a.txt", When::NextStep);
    let never = CancellationToken::new();
    assert!(b.engine.turn("look around", &never).await.is_err());
    let waiting: Vec<_> = b
        .engine
        .pending
        .all()
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    assert_eq!(waiting, ["and @a.txt"]);
    let left = format!("{:?}", b.engine.messages);
    assert!(!left.contains("The user attached"), "{left}");
}

#[tokio::test]
async fn a_plan_that_names_a_file_attaches_nothing() {
    let mut b = bench(test_config(), vec![say("ok")], vec![]).await;
    let never = CancellationToken::new();
    b.engine.follow("change @a.txt", &never).await.unwrap();
    assert_eq!(first_message(&b), "change @a.txt");
}

#[tokio::test]
async fn a_picture_that_is_named_goes_along_as_one() {
    let mut b = bench(test_config(), vec![say("ok")], vec![]).await;
    for (name, width) in [("one.png", 40), ("my two.PNG", 50)] {
        let picture = crate::picture::tests::png(width, 30);
        std::fs::write(b.dir.path().join(name), picture).unwrap();
    }
    let mut events = listen(&mut b.engine);
    b.engine.pending.add("and @\"my two.PNG\"", When::NextStep);
    let never = CancellationToken::new();
    let done = b.engine.turn("what is on @one.png? And @one.png?", &never);
    assert_eq!(done.await.unwrap().stop, Stop::Done);

    assert_eq!(b.seen.lock().unwrap()[0].media.len(), 2);
    let said = b.engine.session.events().iter();
    let said: Vec<_> = said.filter(|e| e.kind == "user_message").collect();
    for (said, name) in said.iter().zip(["one.png", "my two.PNG"]) {
        let text = said.payload["text"].as_str().unwrap();
        assert!(
            text.contains(name) && !text.contains("The user attached"),
            "{text}"
        );
        assert_eq!(said.payload["attachments"][0]["name"], name);
    }
    assert_eq!(said.len(), 2);
    assert_eq!(
        notices(&mut events),
        ["Attached: one.png", "Attached: my two.PNG"]
    );
}

#[tokio::test]
async fn a_named_picture_that_cannot_be_read_stays_a_name() {
    let mut b = bench(test_config(), vec![say("ok")], vec![]).await;
    std::fs::write(b.dir.path().join("half.png"), b"\x89PNG\r\n\x1a\nno").unwrap();
    let mut events = listen(&mut b.engine);
    let never = CancellationToken::new();
    b.engine.turn("see @half.png", &never).await.unwrap();
    assert_eq!(first_message(&b), "see @half.png");
    let told = notices(&mut events).join("\n");
    assert!(told.starts_with("half.png was not attached: "), "{told}");
}

#[tokio::test]
async fn lines_go_into_the_text_and_a_picture_goes_beside_it() {
    let mut b = bench(test_config(), vec![say("ok")], vec![]).await;
    let picture = b.dir.path().join("shop.png");
    std::fs::write(&picture, crate::picture::tests::png(40, 30)).unwrap();
    std::fs::write(b.dir.path().join("a.txt"), "one\ntwo\n").unwrap();
    let never = CancellationToken::new();
    b.engine.attach_files(&[picture], &never).await.unwrap();
    b.engine
        .turn("like @shop.png? see @a.txt#2", &never)
        .await
        .unwrap();

    let events = b.engine.session.now().events;
    let [Message::User { text, attachments }, ..] = &rebuild(&events)[..] else {
        panic!("{events:?}");
    };
    assert_eq!(attachments.len(), 1);
    assert!(
        text.contains("attached a.txt, line 2") && text.contains("2\ttwo"),
        "{text}"
    );
    assert!(!text.contains("attached shop.png"), "{text}");
    let seen = b.seen.lock().unwrap();
    assert_eq!(seen[0].media.len(), 1);
}
