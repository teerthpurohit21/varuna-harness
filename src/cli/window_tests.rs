use crossterm::event::KeyCode::{
    self, Down, End, Enter, Esc, Home, Left, PageDown, PageUp, Right, Up,
};
use crossterm::event::{Event, KeyEvent, KeyModifiers};
use tokio::sync::mpsc::UnboundedSender;

use super::*;
use crate::cli::chat::tests::{
    ask, catch_up, chat, from, press, route, rows, seen, team, text, wait, with_tasks, write,
};
use crate::cli::logo::Colours;
use crate::cli::screen::Screen;
use crate::pending::When;
use crate::protocol::LiveEvent;

/// A turn that goes on, in which these things have happened.
async fn working(chat: &mut Chat, events: Vec<LiveEvent>) {
    chat.busy = true;
    tell(chat, events).await;
}

async fn tell(chat: &mut Chat, events: Vec<LiveEvent>) {
    for event in events {
        chat.live().send(event);
    }
    catch_up(chat).await;
}

fn answer(agent: &str, text: &str) -> LiveEvent {
    LiveEvent::Answer {
        agent: agent.into(),
        text: text.into(),
    }
}

fn numbered(name: &str, lines: std::ops::RangeInclusive<usize>) -> String {
    lines.map(|n| format!("{name} line {n}\n")).collect()
}

async fn key(chat: &mut Chat, keys: &UnboundedSender<Event>, code: KeyCode) -> String {
    press(keys, code);
    catch_up(chat).await;
    seen(chat)
}

fn at(shown: &str, text: &str) -> usize {
    shown
        .find(text)
        .unwrap_or_else(|| panic!("no {text:?} in:\n{shown}"))
}

#[tokio::test]
async fn the_box_stays_at_the_bottom_whatever_is_above_it() {
    let (mut chat, _keys) = chat();
    for lines in [0, 3, 500] {
        chat.say(&numbered("some", 1..=lines));
        let rows = rows(&mut chat);
        assert_eq!(rows.len(), 30, "the whole window, and no row more");
        let bottom: Vec<&str> = rows[27..].iter().map(|row| row.text.as_str()).collect();
        assert!(
            bottom[0].starts_with('╭') && bottom[1].contains('❯'),
            "{bottom:#?}"
        );
        assert!(bottom[2].starts_with('╰'), "{bottom:#?}");
    }
    assert!(seen(&mut chat).contains("some line 500"));
}

#[tokio::test]
async fn a_long_message_says_how_much_of_it_is_out_of_sight() {
    let (mut chat, keys) = chat();
    keys.send(Event::Paste(numbered("my", 1..=12).trim_end().into()))
        .unwrap();
    catch_up(&mut chat).await;
    let shown = seen(&mut chat);
    assert!(shown.contains("… 5 more lines above"), "{shown}");
    assert!(
        shown.contains("my line 6\n") || shown.contains("my line 6 "),
        "{shown}"
    );
    assert!(
        !shown.contains("my line 5") && !shown.contains("below"),
        "{shown}"
    );

    // The one with the cursor is never the one that is replaced.
    for up in 1..12 {
        let shown = key(&mut chat, &keys, Up).await;
        let line = format!("my line {} ", 12 - up);
        assert!(shown.contains(&line), "{line}: {shown}");
        let rows = rows(&mut chat).len();
        assert_eq!(rows, 30);
    }
    let shown = seen(&mut chat);
    assert!(shown.contains("… 5 more lines below"), "{shown}");
    assert!(
        !shown.contains("above") && !shown.contains("my line 8"),
        "{shown}"
    );
}

#[tokio::test]
async fn it_opens_with_the_logo_and_the_first_message_takes_its_place() {
    let (mut chat, _keys) = chat();
    chat.opening = Some(Opening::new(Words {
        facts: vec!["claude  codex".into()],
        tip: "a tip".into(),
    }));
    chat.say("codex is signed out");
    let shown = seen(&mut chat);
    assert!(at(&shown, "a tip") < at(&shown, "codex is signed out"));
    assert!(at(&shown, "codex is signed out") < at(&shown, "what shall we make?"));
    chat.echo("hello");
    let shown = seen(&mut chat);
    assert!(
        !shown.contains("a tip") && shown.contains("hello"),
        "{shown}"
    );
    assert!(shown.contains("codex is signed out"), "what was said stays");
}

#[tokio::test]
async fn the_reader_stays_where_they_are_while_text_arrives() {
    let (mut chat, keys) = chat();
    working(
        &mut chat,
        vec![route("claude"), text(&numbered("old", 1..=100))],
    )
    .await;
    assert!(seen(&mut chat).contains("old line 100"));
    let before = key(&mut chat, &keys, PageUp).await;
    assert!(!before.contains("old line 100") && before.contains("more lines   end goes back"));
    let page = |shown: &str| {
        let lines = shown.lines().filter(|line| line.contains("old line"));
        lines.map(String::from).collect::<Vec<_>>()
    };

    tell(&mut chat, vec![text(&numbered("new", 1..=50))]).await;
    let after = seen(&mut chat);
    assert_eq!(page(&after), page(&before), "nothing moved");
    let more = |shown: &str| -> usize {
        let line = shown
            .lines()
            .find(|line| line.contains("more lines"))
            .unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    };
    assert_eq!(more(&after), more(&before) + 50);

    let end = key(&mut chat, &keys, End).await;
    assert!(
        end.contains("new line 50") && !end.contains("more lines"),
        "{end}"
    );
    tell(&mut chat, vec![text("the last one\n")]).await;
    assert!(seen(&mut chat).contains("the last one"), "it follows again");
}

#[tokio::test]
async fn home_shows_the_beginning_and_escape_or_page_down_lead_back() {
    let (mut chat, keys) = chat();
    chat.say(&numbered("some", 1..=60));
    seen(&mut chat);
    assert!(key(&mut chat, &keys, Home).await.contains("some line 1\n"));
    assert!(key(&mut chat, &keys, Esc).await.contains("some line 60"));
    key(&mut chat, &keys, Home).await;
    for _ in 0..3 {
        press(&keys, PageDown);
    }
    catch_up(&mut chat).await;
    chat.say("later");
    assert!(
        seen(&mut chat).contains("later"),
        "at the end it follows again"
    );
}

#[tokio::test]
async fn every_answer_of_an_earlier_chat_is_marked_as_one() {
    let (mut chat, _keys) = chat();
    for n in 1..=2 {
        chat.echo("question");
        chat.answer(&format!("answer {n}"));
    }
    let shown = seen(&mut chat);
    assert!(
        shown.contains("● answer 1") && shown.contains("● answer 2"),
        "{shown}"
    );
}

#[tokio::test]
async fn sending_a_message_goes_back_to_the_end() {
    let (mut chat, keys) = chat();
    chat.say(&numbered("some", 1..=60));
    seen(&mut chat);
    key(&mut chat, &keys, Home).await;
    chat.echo("next");
    assert!(seen(&mut chat).contains("next"));
}

#[tokio::test]
async fn another_size_breaks_the_conversation_anew_and_loses_nothing() {
    let (mut chat, _keys) = chat();
    let words: Vec<String> = (0..40).map(|n| format!("word{n}")).collect();
    chat.echo("the question");
    chat.answer(&words.join(" "));
    for (columns, high) in [(30, 40), (200, 50), (24, 60), (100, 30)] {
        chat.screen = Screen::off(columns, high);
        let rows = rows(&mut chat);
        assert_eq!(rows.len(), high);
        assert!(rows.iter().all(|row| text::width(&row.text) < columns));
        let shown: Vec<&str> = rows
            .iter()
            .flat_map(|r| r.text.split_whitespace())
            .collect();
        let shown: Vec<&str> = shown
            .into_iter()
            .filter(|w| w.starts_with("word"))
            .collect();
        assert_eq!(shown, words, "{columns} columns");
    }
}

/// Every state of the window has to hold at every size.
#[tokio::test]
async fn nothing_is_ever_wider_or_higher_than_the_window() {
    let (mut chat, keys) = chat();
    chat.opening = Some(Opening::new(Words {
        facts: vec!["claude  codex  agy".into(), "/work/shop".into()],
        tip: "one two ".repeat(20),
    }));
    fits(&mut chat);
    chat.echo(&"a long message ".repeat(20));
    let code = format!(
        "# Title\n| a | b |\n|---|---|\n| {} | 2 |\n```\n{}\n",
        "x ".repeat(60),
        "y".repeat(300)
    );
    working(&mut chat, vec![route("claude:opus"), text(&code)]).await;
    fits(&mut chat);
    (0..5).for_each(|n| chat.pending.add(&format!("message {n}"), When::NextStep));
    fits(&mut chat);
    press(&keys, PageUp);
    catch_up(&mut chat).await;
    fits(&mut chat);
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    fits(&mut chat);
    wait(&mut chat);
    write(&keys, "because ");
    catch_up(&mut chat).await;
    fits(&mut chat);
    answer.abort();
    catch_up(&mut chat).await;
    let names = team("claude + codex + agy");
    let events = vec![names, from("claude", &code), from("codex", &code)];
    working(&mut chat, events).await;
    fits(&mut chat);
    chat.screen = Screen::off(100, 30);
    press(&keys, Down);
    catch_up(&mut chat).await;
    fits(&mut chat);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    fits(&mut chat);
}

fn fits(chat: &mut Chat) {
    for (columns, high) in [
        (1, 1),
        (8, 3),
        (20, 6),
        (34, 10),
        (60, 16),
        (100, 30),
        (240, 70),
    ] {
        chat.screen = Screen::off(columns, high);
        let (rows, cursor) = chat.compose();
        let shown: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(rows.len(), high, "{columns}x{high}: {shown:#?}");
        // The edge of the box needs a few columns.
        let wide = columns.saturating_sub(1).max(8);
        let fits = |row: &&str| text::width(row) <= wide.max(columns);
        assert!(shown.iter().all(fits), "{columns}x{high}: {shown:#?}");
        if high >= 6
            && let Some((row, column)) = cursor
        {
            assert!(row < high && column < columns.max(8), "{columns}x{high}");
        }
    }
}

#[tokio::test]
async fn two_agents_that_write_at_the_same_time_each_have_their_place() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex + agy")]).await;
    for n in 1..=20 {
        let line = |name: &str| from(name, &format!("{name} line {n}\n"));
        tell(&mut chat, vec![line("codex"), line("claude")]).await;
    }
    tell(&mut chat, vec![from("claude", "half a li")]).await;
    let shown = seen(&mut chat);
    // In the order they were named, whoever was first to speak.
    assert!(
        at(&shown, "● claude") < at(&shown, "│   half a li"),
        "{shown}"
    );
    assert!(at(&shown, "│   half a li") < at(&shown, "● codex"));
    assert!(at(&shown, "● codex") < at(&shown, "│   codex line 20"));
    assert!(at(&shown, "│   codex line 20") < at(&shown, "● agy"));
    assert!(!shown.contains("codex line 2\n"), "only the last lines");
}

/// Whether they may work at all is asked before they begin, so it stands above what they say.
#[tokio::test]
async fn a_question_about_a_team_stands_above_its_sections() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    assert!(!seen(&mut chat).contains("● claude"));
    answer.abort();
    catch_up(&mut chat).await;
    tell(&mut chat, vec![became("codex", "started on codex")]).await;
    let shown = seen(&mut chat);
    assert!(
        at(&shown, "╰ not needed") < at(&shown, "● claude  waiting"),
        "{shown}"
    );
    assert!(at(&shown, "● claude  waiting") < at(&shown, "● codex  nothing"));
}

fn became(agent: &str, state: &str) -> LiveEvent {
    LiveEvent::Task {
        id: agent.into(),
        state: state.into(),
    }
}

#[tokio::test]
async fn what_a_stopped_agent_wrote_stays_above_the_reason() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    let events = vec![
        from("claude", "The first half."),
        became("claude", "Cancelled"),
        answer("claude", "It was stopped before it was finished."),
        from("codex", "Another half."),
        became("codex", "AgentFailed"),
        answer("codex", "It did not finish: out of quota\n\nAnother half."),
    ];
    tell(&mut chat, events).await;
    let shown = seen(&mut chat);
    assert!(
        at(&shown, "│   The first half.") < at(&shown, "It was stopped before"),
        "{shown}"
    );
    let twice = shown.matches("Another half.").count();
    assert_eq!(twice, 1, "its answer has it already: {shown}");
    let reasons = shown.matches("It was stopped before").count();
    assert_eq!(reasons, 1, "{shown}");
}

/// One that only reports whole messages is not made to look as if it wrote.
#[tokio::test]
async fn an_agent_that_has_said_nothing_yet_says_why() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    tell(&mut chat, vec![became("claude", "started on claude")]).await;
    let shown = seen(&mut chat);
    assert!(shown.contains("● claude  nothing written yet"), "{shown}");
    assert!(shown.contains("├ claude  starting"), "{shown}");
    assert!(shown.contains("● codex  waiting for its turn"), "{shown}");
}

#[tokio::test]
async fn what_became_of_an_agent_stands_beside_its_name() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex + agy")]).await;
    let events = vec![
        from("claude", "a guess"),
        became("claude", "AgentFailed"),
        answer("claude", "It could not go on."),
        became("codex", "Cancelled"),
        answer("codex", "It was stopped."),
        became("agy", "NoChange"),
        answer("agy", "All fine."),
    ];
    tell(&mut chat, events).await;
    let shown = seen(&mut chat);
    assert!(
        at(&shown, "● claude  failed") < at(&shown, "It could not go on."),
        "{shown}"
    );
    assert!(
        at(&shown, "● codex  stopped") < at(&shown, "It was stopped."),
        "{shown}"
    );
    assert!(shown.contains("● agy\n"), "{shown}");
}

/// Growing sections would push each other around.
#[tokio::test]
async fn a_section_keeps_its_height_while_its_agent_writes() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    let both = |lines: std::ops::RangeInclusive<usize>| {
        let of = |name: &str| from(name, &numbered(name, lines.clone()));
        vec![of("claude"), of("codex")]
    };
    tell(&mut chat, both(1..=10)).await;
    let codex = |shown: &str| shown.lines().position(|line| line.starts_with("● codex"));
    let before = codex(&seen(&mut chat));
    tell(&mut chat, both(11..=90)).await;
    assert!(before.is_some());
    assert_eq!(codex(&seen(&mut chat)), before);
}

#[tokio::test]
async fn a_final_answer_takes_the_place_of_what_was_streamed() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    let events = vec![
        from("claude", "a draft of it\n"),
        from("codex", "still busy\n"),
    ];
    tell(&mut chat, events).await;
    tell(&mut chat, vec![answer("claude", "The **final** one.")]).await;
    let shown = seen(&mut chat);
    assert!(!shown.contains("a draft"), "{shown}");
    assert_eq!(shown.matches("The final one.").count(), 1, "{shown}");
    assert!(at(&shown, "● claude") < at(&shown, "The final one."));
    assert!(at(&shown, "The final one.") < at(&shown, "● codex"));
    assert!(shown.contains("still busy"), "the other goes on");
}

#[tokio::test]
async fn what_an_agent_wrote_stays_until_its_answer_is_there() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    let ended = LiveEvent::Agent {
        agent: "claude".into(),
        event: Box::new(LiveEvent::TurnEnd),
    };
    tell(&mut chat, vec![from("claude", "All of it is fine."), ended]).await;
    let shown = seen(&mut chat);
    assert!(
        at(&shown, "● claude  done") < at(&shown, "│   All of it is fine."),
        "{shown}"
    );
}

/// The one that gave out the work answers itself, so a finished helper is only a line.
#[tokio::test]
async fn a_helper_that_has_finished_is_one_line_that_can_be_opened() {
    let (mut chat, _keys) = chat();
    let ended = LiveEvent::Agent {
        agent: "codex".into(),
        event: Box::new(LiveEvent::TurnEnd),
    };
    working(
        &mut chat,
        vec![route("claude"), from("codex", "All fine."), ended],
    )
    .await;
    let shown = seen(&mut chat);
    assert!(
        shown.contains("● codex  done") && !shown.contains("All fine."),
        "{shown}"
    );
    chat.open_agent(0);
    assert!(seen(&mut chat).contains("All fine."));
}

#[tokio::test]
async fn no_answer_appears_twice() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    let events = vec![
        from("claude", "Found it."),
        answer("claude", "Found it."),
        answer("codex", "Me too."),
    ];
    tell(&mut chat, events).await;
    let end = chat.view.end(Instant::now());
    chat.show(end);
    let shown = seen(&mut chat);
    assert_eq!(shown.matches("Found it.").count(), 1, "{shown}");
    assert_eq!(shown.matches("Me too.").count(), 1, "{shown}");
}

#[tokio::test]
async fn an_agent_can_be_opened_while_it_works_and_read_from_the_beginning() {
    let (mut chat, keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    let events = vec![
        from("claude", &numbered("claude", 1..=80)),
        from("codex", &numbered("codex", 1..=80)),
    ];
    tell(&mut chat, events).await;
    key(&mut chat, &keys, Down).await;
    key(&mut chat, &keys, Down).await;
    let shown = key(&mut chat, &keys, Enter).await;
    assert!(shown.starts_with("● codex  writing"), "{shown}");
    assert!(
        shown.contains("codex line 80") && !shown.contains("claude line"),
        "{shown}"
    );
    let shown = key(&mut chat, &keys, Home).await;
    assert!(shown.contains("codex line 1\n"), "all of it: {shown}");

    tell(&mut chat, vec![from("codex", "one more\n")]).await;
    let shown = seen(&mut chat);
    assert!(
        shown.contains("codex line 1\n") && !shown.contains("one more"),
        "it stays there"
    );
    let shown = key(&mut chat, &keys, End).await;
    assert!(shown.contains("one more"), "{shown}");

    let shown = key(&mut chat, &keys, Left).await;
    assert!(
        shown.starts_with("● claude") && shown.contains("claude line 80"),
        "{shown}"
    );
    assert!(key(&mut chat, &keys, Right).await.starts_with("● codex"));
    let shown = key(&mut chat, &keys, Esc).await;
    assert!(
        shown.contains("● claude") && shown.contains("● codex"),
        "back: {shown}"
    );
}

#[tokio::test]
async fn an_agent_can_still_be_opened_when_it_has_finished() {
    let (mut chat, keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    let step = "I looked at everything first.\n";
    tell(
        &mut chat,
        vec![from("claude", step), answer("claude", "All good.")],
    )
    .await;
    let end = chat.view.end(Instant::now());
    chat.show(end);
    chat.busy = false;
    let shown = key(&mut chat, &keys, Down).await;
    assert!(shown.contains("›├ claude"), "{shown}");
    let shown = key(&mut chat, &keys, Enter).await;
    assert!(shown.starts_with("● claude  done"), "{shown}");
    assert!(shown.contains("All good."), "{shown}");
}

#[tokio::test]
async fn pointing_at_an_agent_ends_with_typing() {
    let (mut chat, keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    key(&mut chat, &keys, Down).await;
    assert!(chat.pointed.is_some());
    key(&mut chat, &keys, Up).await;
    assert!(chat.pointed.is_none());
    key(&mut chat, &keys, Down).await;
    write(&keys, "hi");
    catch_up(&mut chat).await;
    assert_eq!((chat.pointed, chat.input.text()), (None, "hi"));
}

#[tokio::test]
async fn an_agent_that_is_stopped_is_not_called_done() {
    let (mut chat, _keys) = chat();
    working(&mut chat, vec![team("claude + codex")]).await;
    tell(&mut chat, vec![from("claude", "I was just")]).await;
    let end = chat.view.end(Instant::now());
    chat.show(end);
    let shown = seen(&mut chat);
    assert!(shown.contains("● claude  stopped"), "{shown}");
    assert!(
        shown.contains("I was just"),
        "what it said is still there: {shown}"
    );
}

#[tokio::test]
async fn ctrl_end_leads_back_in_the_middle_of_a_message() {
    let (mut chat, keys) = chat();
    chat.say(&numbered("some", 1..=60));
    write(&keys, "draft");
    catch_up(&mut chat).await;
    assert!(
        key(&mut chat, &keys, PageUp)
            .await
            .contains("ctrl-end goes back")
    );
    keys.send(Event::Key(KeyEvent::new(End, KeyModifiers::CONTROL)))
        .unwrap();
    catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("some line 60"));
    assert_eq!(chat.input.text(), "draft");
}

#[tokio::test]
async fn an_empty_row_keeps_the_picture_off_the_tasks() {
    let (mut chat, _keys) = chat();
    chat.view.colours = Colours::True;
    with_tasks(&mut chat);
    let rows = rows(&mut chat);
    let last = rows.iter().rposition(|row| row.text.contains("[ ] task 4"));
    let last = last.expect("the list is shown");
    assert_eq!(rows[last + 1].text.trim(), "");
    assert_ne!(rows[last + 2].text.trim(), "", "the picture comes next");
}

#[tokio::test]
async fn many_agents_leave_a_row_for_the_tasks() {
    let (mut chat, _keys) = chat();
    chat.screen = Screen::off(80, 12);
    with_tasks(&mut chat);
    let names: Vec<String> = (1..=9).map(|n| format!("agent{n}")).collect();
    tell(&mut chat, vec![team(&names.join(" + "))]).await;
    let shown = seen(&mut chat);
    assert!(
        shown.contains("2 of 5 done") && shown.contains("agent1"),
        "{shown}"
    );
}
