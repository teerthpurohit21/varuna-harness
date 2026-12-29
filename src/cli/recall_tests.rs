//! A chat that is opened again looks as it did while it ran.

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::super::chat::tests::{chat, seen};
use super::super::screen::Screen;
use super::*;
use crate::config::{Config, Mode};
use crate::engine::{Compacted, Options};
use crate::eval::tests::{Fake, Script, call, router, say};
use crate::permissions::DenyAll;
use crate::protocol::{LiveSink, Outcome, ToolCall, ToolResult};
use crate::session::SessionStore;
use crate::workspace::Workspace;

fn window() -> Chat {
    let (mut chat, _keys) = chat();
    // High enough for everything.
    chat.screen = Screen::off(100, 300);
    chat
}

async fn engine(
    dir: &Path,
    replies: Vec<Script>,
    live: LiveSink,
    resume: Option<String>,
) -> Engine {
    let mut config = Config {
        model: Some("fake/main".into()),
        mode: Mode::AcceptEdits,
        ..Config::default()
    };
    config.permissions.allow.push("bash".into());
    config.verify.test = Some("grep -q good b.txt || { echo b.txt is not good; false; }".into());
    let workspace = Workspace::at(dir).unwrap();
    std::fs::create_dir_all(workspace.state_dir()).unwrap();
    let options = Options {
        store: SessionStore::new(workspace.state_dir(), Vec::new()),
        workspace,
        config: config.clone(),
        trusted: true,
        resume,
        approver: Arc::new(DenyAll),
        saved: None,
        live,
    };
    let fake = Arc::new(Fake::new(replies));
    Engine::with_router(options, router(config, fake).await)
        .await
        .unwrap()
}

/// As the chat does it.
async fn turn(chat: &mut Chat, engine: &mut Engine, message: &str) {
    chat.echo(message);
    chat.begin_turn(engine.session.events().len());
    let cancel = CancellationToken::new();
    let done = chat.during(&cancel, engine.turn(message, &cancel)).await;
    if let Some(line) = ending(
        chat.paint,
        &engine.workspace,
        &done.unwrap(),
        Some(1),
        chat.view.unchecked(),
    ) {
        chat.say(&line);
    }
}

/// The conversation, without the times that no two runs have in common.
fn conversation(chat: &mut Chat) -> String {
    let all = seen(chat);
    let rows = all.lines().map(|row| {
        let words = row.split(' ').map(|word| {
            let time = word.strip_suffix('s').unwrap_or_default();
            if time.parse::<f64>().is_ok() {
                "_s"
            } else {
                word
            }
        });
        words.collect::<Vec<_>>().join(" ").trim_end().to_owned()
    });
    let rows: Vec<String> = rows.collect();
    rows.join("\n")
}

fn save(engine: &mut Engine, kind: &str, payload: serde_json::Value) {
    engine.session.append(kind, payload).unwrap();
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn it_shows_the_steps_the_changes_and_the_checks_as_it_did_before() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "good\n").unwrap();
    let steps = |text: &str, mut step: Script| {
        step.splice(0..0, say(text).into_iter().take(1));
        step
    };
    let todos = |status: &str| json!({"todos": [{"text": "Change it", "status": status}]});
    let replies = vec![
        steps("I look first.", call("read", json!({"path": "a.txt"}))),
        call("read", json!({"path": "b.txt"})),
        call("todo", todos("in_progress")),
        steps("Then I print.", call("bash", json!({"command": "seq 30"}))),
        call("bash", json!({"command": "seq 40; exit 3"})),
        call("edit", json!({"path": "a.txt", "old": "one", "new": "1"})),
        call(
            "edit",
            json!({"path": "b.txt", "old": "good", "new": "bad"}),
        ),
        say("It is **done**."),
        call(
            "edit",
            json!({"path": "b.txt", "old": "bad", "new": "good"}),
        ),
        say("Now it is."),
        say("You are welcome."),
    ];
    let mut before = window();
    let mut old = engine(dir.path(), replies, before.live(), None).await;
    turn(&mut before, &mut old, "change it").await;
    turn(&mut before, &mut old, "thanks").await;
    let id = old.session.id().to_owned();
    drop(old);

    let new = engine(dir.path(), vec![], LiveSink::null(), Some(id)).await;
    let mut after = window();
    recall(&mut after, &new);
    let (before, after) = (conversation(&mut before), conversation(&mut after));
    for part in [
        "❯ change it",
        "● I look first.",
        "read 2 files",
        "● Then I print.",
        "seq 30  _s",
        "failed _s",
        "31 more",
        "│ -one",
        "│ +1",
        "✗ tests failed",
        "b.txt is not good",
        "✓ tests",
        "● Now it is.",
        "a.txt  checks passed",
        "● You are welcome.",
    ] {
        assert!(before.contains(part), "{part}\n{before}");
    }
    assert_eq!(after, before);
}

#[tokio::test]
async fn a_chat_that_was_shortened_still_shows_all_of_it_and_where_that_was() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    let replies = vec![
        call("read", json!({"path": "a.txt"})),
        say("It says one."),
        say("## Objective\nread the file"),
        say("You are welcome."),
    ];
    let mut before = window();
    let mut old = engine(dir.path(), replies, before.live(), None).await;
    turn(&mut before, &mut old, "what does it say?").await;
    let cancel = CancellationToken::new();
    let work = old.compact("the names", &cancel);
    let done = before.during(&cancel, work).await.unwrap();
    assert_eq!(done, Compacted::Done);
    turn(&mut before, &mut old, "thanks").await;
    let id = old.session.id().to_owned();
    drop(old);

    let new = engine(dir.path(), vec![], LiveSink::null(), Some(id)).await;
    let mut after = window();
    recall(&mut after, &new);
    let (before, after) = (conversation(&mut before), conversation(&mut after));
    let at = |part: &str| {
        after
            .find(part)
            .unwrap_or_else(|| panic!("{part}: {after}"))
    };
    assert!(at("❯ what does it say?") < at("● It says one."));
    assert!(at("● It says one.") < at("conversation shortened"));
    assert!(at("conversation shortened") < at("❯ thanks"));
    assert!(!after.contains("Objective"), "{after}");
    assert_eq!(after, before);
}

#[tokio::test]
async fn two_answers_with_nothing_to_see_between_them_are_two() {
    let mut chat = window();
    for text in ["Three steps.", "All done."] {
        chat.take(&LiveEvent::Text { text: text.into() });
        let call = ToolCall {
            id: "1".into(),
            name: "todo".into(),
            arguments: json!({"todos": []}),
        };
        chat.take(&LiveEvent::ToolStart { call });
        let result = ToolResult {
            call_id: "1".into(),
            outcome: Outcome::Success,
            content: String::new(),
            diff: None,
            data: json!({}),
            attachments: Vec::new(),
        };
        chat.take(&LiveEvent::ToolEnd { result });
    }
    let now = seen(&mut chat);
    assert!(now.contains("● Three steps.\n\n● All done."), "{now}");
}

/// The saved form is what an older Varuna wrote, or one whose power was cut.
#[tokio::test]
async fn a_chat_that_broke_off_shows_what_was_done_until_then_and_that_it_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut old = engine(dir.path(), vec![], LiveSink::null(), None).await;
    save(
        &mut old,
        "user_message",
        json!({"text": "first", "source": "user"}),
    );
    save(
        &mut old,
        "routing",
        json!({"role": "edit", "backend": "claude", "trigger": "default"}),
    );
    let call = |id: &str, command: &str| {
        json!({
            "type": "tool_start",
            "call": {"id": id, "name": "Bash", "arguments": {"command": command}},
        })
    };
    save(
        &mut old,
        "agent_report",
        json!({"type": "text", "text": "I run it."}),
    );
    save(&mut old, "agent_report", call("1", "make all"));
    let codex = json!({"type": "agent", "agent": "codex", "event": call("1", "make docs")});
    save(&mut old, "agent_report", codex);
    save(
        &mut old,
        "agent_report",
        json!({"type": "from_a_later_version"}),
    );
    save(
        &mut old,
        "user_message",
        json!({"text": "second", "source": "user"}),
    );
    save(&mut old, "assistant_message", json!({"text": "Yes."}));

    let mut chat = window();
    recall(&mut chat, &old);
    let now = seen(&mut chat);
    let at = |text: &str| now.find(text).unwrap_or_else(|| panic!("{text}\n{now}"));
    assert!(at("I run it.") < at("make all  stopped"), "{now}");
    assert!(
        at("make all") < at("❯ second") && at("❯ second") < at("● Yes."),
        "{now}"
    );
    assert!(at("codex  stopped") < at("❯ second"), "{now}");
    assert!(
        !chat.busy
            && chat
                .view
                .busy(std::time::Instant::now(), (80, 24))
                .is_empty()
    );
}

#[tokio::test]
async fn what_the_user_said_in_the_middle_stands_there_again_and_can_be_taken_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut old = engine(dir.path(), vec![], LiveSink::null(), None).await;
    save(
        &mut old,
        "user_message",
        json!({"text": "a skill's text", "typed": "/paint", "source": "user"}),
    );
    save(
        &mut old,
        "assistant_message",
        json!({"text": "It is red.", "calls": []}),
    );
    let correction = json!({"text": "no, blue", "source": "user", "mid_turn": true});
    save(&mut old, "user_message", correction);
    save(
        &mut old,
        "assistant_message",
        json!({"text": "It is red. It is blue.", "shown": "It is blue.", "calls": []}),
    );
    save(
        &mut old,
        "user_message",
        json!({"text": "checks failed", "source": "verify"}),
    );
    save(&mut old, "error", json!({"message": "no money left"}));

    let mut chat = window();
    recall(&mut chat, &old);
    let now = seen(&mut chat);
    let told = "❯ /paint\n\n● It is red.\n\n❯ no, blue\n\n● It is blue.\n\n  no money left\n";
    let rows: Vec<&str> = now.lines().map(str::trim_end).collect();
    assert!(rows.join("\n").contains(told), "{now}");
    assert!(chat.page.cut(3).is_some(), "from the correction on");
    assert!(!seen(&mut chat).contains("no, blue"));
}
