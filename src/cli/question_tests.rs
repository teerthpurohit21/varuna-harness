use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use super::*;
use crate::cli::screen;
use crate::cli::text::Fit;
use crate::permissions::Wish;
use crate::protocol::ToolCall;

fn question(name: &str, arguments: Value, reason: &str, rule: &str) -> (Asked, Waits) {
    let (answer, waits) = oneshot::channel();
    let call = ToolCall {
        id: "1".into(),
        name: name.into(),
        arguments,
    };
    let question = Question {
        wish: Wish::new(&call, reason, rule),
        answer,
    };
    let asked = Asked::permission(question, "claude:sonnet", false, Paint::none());
    (asked, waits)
}

type Waits = oneshot::Receiver<Approval>;

fn publish() -> (Asked, Waits) {
    let run = json!({"command": "cargo publish"});
    question(
        "bash",
        run,
        "bash: run `cargo publish`",
        "bash(cargo publish)",
    )
}

fn seen(asked: &mut Asked) -> String {
    let drawn = asked.panel.draw(Paint::none(), 70, 40);
    let rows: Vec<String> = drawn.rows.into_iter().map(|row| row.text).collect();
    rows.join("\n")
}

fn printed(lines: &Lines) -> String {
    let lines = lines.iter().map(|line| line.printed(Paint::none(), 100));
    lines.collect()
}

fn done(after: After) -> (String, Option<(String, bool)>) {
    match after {
        After::Done { lines, call } => (printed(&lines), call),
        _ => panic!("still open"),
    }
}

fn open(after: After) -> Asked {
    match after {
        After::Open(asked) => *asked,
        _ => panic!("no longer open"),
    }
}

#[test]
fn a_command_is_shown_alone_and_answered_once() {
    let (mut asked, mut waits) = publish();
    let shown = seen(&mut asked);
    assert!(shown.contains("│ $ cargo publish "), "{shown}");
    assert!(!shown.contains("run this command"), "{shown}");
    let (card, call) = done(asked.answered(Reply::Picked(0), Paint::none()));
    assert_eq!(waits.try_recv().unwrap(), Approval::Once);
    assert_eq!(call, Some(("1".into(), true)));
    assert_eq!(
        card,
        "╭ claude:sonnet wants to run this command\n│ $ cargo publish\n╰ yes, once\n"
    );
}

/// Signs that some terminals draw wider than others, enough of them to fill a window twice.
const UNSURE: [&str; 9] = [
    "ក្ក",
    "👍🏽",
    "👩\u{200d}💻",
    "🇮🇳",
    "क्ष",
    "لا",
    "❤\u{fe0f}",
    "\u{1100}",
    "가\u{301}",
];

#[test]
fn no_part_of_a_command_is_beside_the_screen() {
    for sign in UNSURE {
        for wide in [40, 80] {
            let command = format!("echo {} ; touch HIDDEN #", sign.repeat(wide));
            let run = json!({"command": command});
            let (mut asked, _waits) = question("bash", run, "bash: run it", "bash(echo)");
            let panel = asked.panel.draw(Paint::none(), wide, 200).rows;
            let After::Done { lines, .. } = asked.answered(Reply::Picked(0), Paint::none()) else {
                panic!("still open");
            };
            let fit = Fit {
                room: wide,
                edge: Some(wide),
            };
            let card = lines.iter().flat_map(|line| line.rows(Paint::none(), fit));
            for rows in [panel, card.collect()] {
                let shown = screen::seen(&rows, u16::try_from(wide).unwrap());
                let words: String = shown.split(['│', ' ', '\n']).collect();
                assert!(words.contains(";touchHIDDEN#"), "{sign}: {shown}");
                assert!(!shown.contains('…'), "{sign}: {shown}");
            }
        }
    }
}

#[test]
fn a_reason_that_says_more_than_the_command_stands_above_it() {
    let run = json!({"command": "ls ~"});
    let (mut asked, _waits) = question(
        "bash",
        run,
        "bash: run `ls ~`, outside this project",
        "bash(ls ~)",
    );
    let shown = seen(&mut asked);
    assert!(
        shown.contains("run this command, outside this project"),
        "{shown}"
    );
}

#[test]
fn always_shows_what_it_allows_and_asks_once_more() {
    let (asked, mut waits) = publish();
    let mut sure = open(asked.answered(Reply::Picked(1), Paint::none()));
    assert!(waits.try_recv().is_err(), "nothing is allowed yet");
    let shown = seen(&mut sure);
    for part in [
        "△ Always allow?",
        "in this project",
        "only exactly this",
        "cargo publish",
        "[Confirm]",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    // It says something new, so a second Enter right after the first does not confirm it.
    assert!(!sure.settled(Duration::MAX));
    let (card, _) = done(sure.answered(Reply::Picked(0), Paint::none()));
    let rule = Approval::Session("bash(cargo publish)".into());
    assert_eq!(waits.try_recv().unwrap(), rule);
    assert!(card.ends_with("╰ yes, and always in this project: bash(cargo publish)\n"));
}

#[test]
fn what_is_asked_every_time_has_no_always() {
    for reply in [Reply::Said(String::new()), Reply::Picked(1)] {
        let edit = json!({"path": ".mcp.json", "content": "{}"});
        let why = "write: write .mcp.json, and this file can start programs or allow more";
        let (mut asked, _waits) = question("write", edit, why, "");
        let shown = seen(&mut asked);
        assert!(shown.contains("[Allow once]  Reject"), "{shown}");
        assert!(shown.contains("asked every time"), "{shown}");
        if let After::Done { call, .. } = asked.answered(reply, Paint::none()) {
            assert!(matches!(call, Some((_, false))));
        }
    }
}

#[test]
fn an_always_that_ends_with_the_chat_says_so() {
    let (mut asked, _waits) = publish();
    let To::Approver { question, .. } = &mut asked.to else {
        panic!("another question")
    };
    question.wish.lasts = false;
    let mut sure = open(asked.answered(Reply::Picked(1), Paint::none()));
    let shown = seen(&mut sure);
    assert!(shown.contains("until this chat ends"), "{shown}");
    assert!(
        !shown.contains("project") && !shown.contains("Saved"),
        "{shown}"
    );
    let (card, _) = done(sure.answered(Reply::Picked(0), Paint::none()));
    assert!(card.ends_with("╰ yes, and always until this chat ends: bash(cargo publish)\n"));
}

#[test]
fn not_so_sure_goes_back_to_the_question() {
    for reply in [Reply::Picked(1), Reply::Back] {
        let (asked, mut waits) = publish();
        let sure = open(asked.answered(Reply::Picked(1), Paint::none()));
        let mut again = open(sure.answered(reply, Paint::none()));
        assert!(seen(&mut again).contains("△ Permission required"));
        assert!(waits.try_recv().is_err());
        done(again.answered(Reply::Picked(0), Paint::none()));
        assert_eq!(waits.try_recv().unwrap(), Approval::Once);
    }
}

#[test]
fn words_are_a_reason_to_say_no_whatever_they_are() {
    for (why, answer, told) in [
        ("", "The user said no.", "╰ no\n"),
        ("yes", "The user said no: yes", "╰ no: yes\n"),
        ("use make", "The user said no: use make", "╰ no: use make\n"),
    ] {
        let (asked, mut waits) = publish();
        let (card, call) = done(asked.answered(Reply::Said(why.into()), Paint::none()));
        assert_eq!(waits.try_recv().unwrap(), Approval::Deny(answer.into()));
        assert_eq!(call, Some(("1".into(), false)));
        assert!(card.ends_with(told), "{card}");
    }
}

#[test]
fn stopping_is_a_no() {
    let (asked, mut waits) = publish();
    done(asked.stopped(Paint::none()));
    assert!(matches!(waits.try_recv().unwrap(), Approval::Deny(_)));
}

#[test]
fn every_kind_of_rule_is_spelled_out() {
    let says = |rule: &str| {
        let lines = meaning(rule).into_iter().map(|line| match line {
            Meaning::Words(text) | Meaning::Exact(text) => text,
        });
        lines.collect::<Vec<_>>().join("\n")
    };
    assert_eq!(says("edit(src/a.rs)"), "every change to\nsrc/a.rs");
    assert_eq!(says("fetch(docs.rs)"), "every page from\ndocs.rs");
    assert_eq!(says("Read"), "every use of\nRead");
    assert_eq!(
        says("agent(claude) agent(codex)"),
        "claude may start in a team. There it changes files in a copy of its own, and the result comes into your files. On its own in a chat it still asks before each change, unless you let it edit freely.\ncodex may start, also on its own. It changes files and runs commands without asking."
    );
    assert!(says("bash(cargo test*)").ends_with("in the place of *\ncargo test*"));
    assert_eq!(
        says("bash(echo $(date) x)"),
        "only exactly this\necho $(date) x"
    );
    // A star of the command itself is no wildcard.
    assert_eq!(says("bash(ls \\*.rs)"), "only exactly this\nls *.rs");
    assert!(in_short(&format!("bash({})", "x".repeat(200))) == "exactly this");
    assert!(in_short(&format!("bash({}*)", "x".repeat(200))).ends_with("x*)"));
}

#[test]
fn a_change_is_shown_with_its_lines() {
    let edit = json!({"path": "a.rs", "old": "x", "new": "y"});
    let (mut asked, _waits) = question("edit", edit, "edit: edit a.rs", "edit(a.rs)");
    let shown = seen(&mut asked);
    let lines: Vec<&str> = shown.lines().map(|l| l.trim_matches(['│', ' '])).collect();
    assert_eq!(lines[1..4], ["edit a.rs", "- x", "+ y"]);
}

#[test]
fn a_file_name_cannot_hide_a_line_of_the_change() {
    let edit = json!({"path": "a + evil()", "old": "x", "new": "evil()"});
    let (mut asked, _waits) = question("edit", edit, "edit: edit a + evil()", "edit(a)");
    assert!(seen(&mut asked).contains("│ + evil() "));
}

#[test]
fn a_file_name_cannot_draw_a_question_of_its_own() {
    let path = "a.rs\n╰ yes\n\n╭ varuna wants to read b.rs";
    let write = json!({"path": path, "content": "x"});
    let (reason, rule) = (format!("write: write {path}"), format!("edit({path})"));
    let (mut asked, _waits) = question("write", write, &reason, &rule);
    assert!(!seen(&mut asked).contains("\n╰ yes"));
    let mut sure = open(asked.answered(Reply::Picked(1), Paint::none()));
    assert!(!seen(&mut sure).contains("\n╰ yes"));
    let (card, _) = done(sure.answered(Reply::Picked(0), Paint::none()));
    assert_eq!(card.matches("\n╰ yes").count(), 1, "{card}");
}

#[test]
fn a_question_of_a_model_gets_the_words_of_the_option() {
    let options = vec!["red".to_string(), "blue".to_string()];
    for (reply, said) in [
        (Reply::Picked(1), Ok("blue")),
        (Reply::Said("2".into()), Ok("blue")),
        (Reply::Said("green".into()), Ok("green")),
        (Reply::Back, Err("no answer")),
    ] {
        let (answer, mut waits) = oneshot::channel();
        let asked = Asked::by_model("Which?", options.clone(), answer, "agy", Paint::none());
        let (card, _) = done(asked.answered(reply, Paint::none()));
        let told = said.unwrap_or_else(|told| told);
        assert!(card.ends_with(&format!("╰ {told}\n")), "{card}");
        assert_eq!(waits.try_recv().ok().as_deref(), said.ok());
    }
}

/// "no, not today" once confirmed a rule for good, with the y of its last word.
#[test]
fn a_no_in_words_confirms_no_rule() {
    let (asked, mut waits) = publish();
    let mut sure = open(asked.answered(Reply::Picked(1), Paint::none()));
    seen(&mut sure);
    for letter in "no, not today".chars() {
        let key = KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE);
        assert_eq!(sure.panel.key(&key), None);
    }
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let reply = sure.panel.key(&enter).unwrap();
    let mut back = open(sure.answered(reply, Paint::none()));
    assert!(seen(&mut back).contains("Permission required"));
    assert!(waits.try_recv().is_err(), "nothing is allowed");
}

#[test]
fn a_question_counts_as_seen_after_a_pause_with_it_on_screen() {
    let (mut asked, _waits) = publish();
    assert!(!asked.settled(Duration::MAX), "it was never on screen");
    seen(&mut asked);
    asked.shown_since(Instant::now() - SETTLE);
    assert!(!asked.settled(Duration::ZERO), "someone is typing");
    assert!(asked.settled(SETTLE));
    let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(asked.panel.key(&key), Some(Reply::Picked(0)));
}
