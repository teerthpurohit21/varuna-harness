use crossterm::event::KeyCode::{BackTab, Char, Down, Enter, Esc, Left, Right, Tab};

use super::*;
use crate::cli::line::Line;

fn permission() -> Panel {
    let choices = vec![
        Choice::new("Allow once", "y yes"),
        Choice::new("Always allow", "a always"),
        Choice::new("Reject", "n no").or_say("what should it do instead?"),
    ];
    Panel::new("△ Permission required", choices)
        .from("claude:sonnet")
        .about(vec![Line::code("$ python -m app.recon.evaluate")])
        .escaping_to(2)
}

fn press(panel: &mut Panel, code: KeyCode) -> Option<Reply> {
    panel.key(&KeyEvent::new(code, KeyModifiers::NONE))
}

fn write(panel: &mut Panel, text: &str) {
    for letter in text.chars() {
        assert_eq!(press(panel, Char(letter)), None);
    }
}

fn show(panel: &mut Panel, wide: usize, most: usize) -> Vec<String> {
    let drawn = panel.draw(Paint::none(), wide, most);
    drawn.rows.into_iter().map(|row| row.text).collect()
}

#[test]
fn it_says_who_wants_what_and_what_can_be_answered() {
    assert_eq!(
        show(&mut permission(), 60, 20),
        [
            "╭─ △ Permission required · from claude:sonnet ─────────────╮",
            "│ $ python -m app.recon.evaluate                           │",
            "│                                                          │",
            "│ [Allow once]  Always allow   Reject                      │",
            "╰─ ←/→ select · enter confirm · esc reject ────────────────╯",
        ]
    );
}

#[test]
fn arrows_and_tab_go_round_and_enter_picks() {
    let mut panel = permission();
    press(&mut panel, Right);
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(1)));
    press(&mut panel, Tab);
    press(&mut panel, Tab);
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(0)));
    press(&mut panel, Left);
    assert_eq!(panel.at, Some(2));
    press(&mut panel, BackTab);
    assert_eq!(panel.at, Some(1));
}

#[test]
fn letters_select_and_only_enter_answers() {
    for (typed, at) in [("y", 0), ("YES", 0), ("a", 1), ("always", 1)] {
        let mut panel = permission();
        write(&mut panel, typed);
        assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(at)), "{typed}");
    }
}

#[test]
fn saying_no_opens_a_line_that_may_stay_empty() {
    for key in [Char('n'), Esc] {
        let mut panel = permission();
        press(&mut panel, key);
        if key != Esc {
            press(&mut panel, Enter);
        }
        assert!(show(&mut panel, 60, 20)[3].contains("what should it do instead?"));
        assert_eq!(press(&mut panel, Enter), Some(Reply::Said(String::new())));
    }
}

#[test]
fn a_sentence_begins_the_line_whatever_its_first_letter_is() {
    for sentence in ["add tests first", "not this file", "any other way?"] {
        let mut panel = permission();
        write(&mut panel, sentence);
        let said = Some(Reply::Said(sentence.into()));
        assert_eq!(press(&mut panel, Enter), said);
    }
    let mut panel = permission();
    panel.paste("y");
    assert_eq!(press(&mut panel, Enter), Some(Reply::Said("y".into())));
}

#[test]
fn escape_leaves_the_line_and_the_question_stays() {
    let mut panel = permission();
    write(&mut panel, "use make");
    assert_eq!(press(&mut panel, Esc), None);
    assert_eq!(press(&mut panel, Left), None);
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(1)));
}

#[test]
fn nothing_is_picked_when_nothing_is_selected() {
    let mut panel = permission().at(None);
    assert_eq!(press(&mut panel, Enter), None);
    press(&mut panel, Right);
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(0)));
}

#[test]
fn options_are_a_list_with_numbers_and_room_for_an_own_answer() {
    let options = ["red".to_string(), "a longer answer in blue".to_string()];
    let mut panel = Panel::list("Question", &options);
    assert_eq!(
        show(&mut panel, 24, 20)[1..6],
        [
            "│ › 1. red             │",
            "│   2. a longer answer │",
            "│      in blue         │",
            "│   3. something else  │",
            "╰─ ↑/↓ select ─────────╯",
        ]
    );
    press(&mut panel, Down);
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(1)));
    write(&mut panel, "3");
    assert_eq!(press(&mut panel, Enter), None);
    assert_eq!(press(&mut panel, Enter), None, "an empty answer is none");
    write(&mut panel, "green");
    assert_eq!(press(&mut panel, Enter), Some(Reply::Said("green".into())));
}

#[test]
fn a_number_with_two_digits_can_be_typed() {
    let options: Vec<String> = (1..=12).map(|n| format!("option {n}")).collect();
    let mut panel = Panel::list("Question", &options);
    write(&mut panel, "12");
    let shown = show(&mut panel, 40, 12);
    assert!(
        shown.iter().any(|row| row.contains("› 12. option 12")),
        "{shown:#?}"
    );
    assert!(shown.len() <= 12);
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(11)));
}

#[test]
fn a_long_command_can_be_read_to_its_end() {
    let script = (1..=40).map(|n| Line::code(format!("$ step {n}")));
    let mut panel = permission().about(Vec::new());
    panel.body = Page::default();
    let mut panel = panel.about(script.collect());
    let first = show(&mut panel, 60, 12);
    assert_eq!(first.len(), 12);
    assert!(first[1].contains("$ step 1 "), "{first:#?}");
    assert!(first[8].contains("lines 1 to 7 of 40"), "{first:#?}");
    let drawn = panel.draw(Paint::none(), 60, 12);
    for _ in 0..40 {
        panel.scroll(1, Paint::none(), 60, drawn.body.len());
    }
    let last = show(&mut panel, 60, 12);
    assert!(last[7].contains("$ step 40 "), "{last:#?}");
    assert!(last[8].contains("lines 34 to 40 of 40"), "{last:#?}");
}

#[test]
fn a_panel_keeps_to_the_room_it_has() {
    let script: Lines = (0..40)
        .map(|n| Line::code(format!("{n} {}", "x".repeat(90))))
        .collect();
    for wide in [20, 40, 79, 200] {
        for most in [6, 10, 24, 50] {
            for line in [false, true] {
                let mut panel = permission().about(script.clone());
                if line {
                    panel.pick(2);
                }
                let drawn = panel.draw(Paint::none(), wide, most);
                let rows: Vec<&str> = drawn.rows.iter().map(|row| row.text.as_str()).collect();
                assert!(rows.len() <= most, "{wide} {most}: {rows:#?}");
                assert!(rows.iter().all(|row| text::width(row) == wide), "{rows:#?}");
                assert_eq!(line, drawn.cursor.is_some());
                assert!(!drawn.body.is_empty(), "{wide} {most}: {rows:#?}");
            }
        }
    }
}

#[test]
fn who_asks_stays_when_the_window_is_narrow() {
    let shown = show(&mut permission(), 34, 20);
    assert_eq!(shown[0], "╭─ from claude:sonnet ───────────╮");
    // Each choice on a row of its own.
    assert!(shown[3].contains("[Allow once]") && shown[4].contains("Always allow"));
}

#[test]
fn a_button_is_where_it_is_drawn() {
    for wide in [30, 80] {
        let mut panel = permission();
        let drawn = panel.draw(Paint::none(), wide, 20);
        for (at, rows, columns) in &drawn.buttons {
            let row = &drawn.rows[rows.start].text;
            let label = text::slice(row, columns.start, columns.end);
            assert_eq!(
                label.trim_matches(['[', ']', ' ']),
                panel.choices[*at].label
            );
        }
        assert_eq!(drawn.buttons.len(), 3);
    }
}

#[test]
fn a_secret_is_never_shown_nor_its_length() {
    let mut panel = Panel::line("paste your key", "it goes into the keyring", true);
    let empty = show(&mut panel, 60, 20);
    write(&mut panel, "sk-secret");
    let shown = show(&mut panel, 60, 20);
    assert!(empty.iter().chain(&shown).all(|row| !row.contains("sk")));
    assert!(shown.iter().any(|row| row.contains(SECRET)));
    assert_eq!(
        press(&mut panel, Enter),
        Some(Reply::Said("sk-secret".into()))
    );
    assert_eq!(press(&mut panel, Esc), Some(Reply::Back));
}
