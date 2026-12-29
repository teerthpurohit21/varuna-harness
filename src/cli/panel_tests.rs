use crossterm::event::KeyCode::{BackTab, Char, Down, Enter, Esc, Left, Right, Tab};

use super::*;
use crate::cli::line::Line;

/// As it is once it was on screen, in a window with room for all of it.
fn permission() -> Panel {
    let mut panel = unread();
    show(&mut panel, 60, 20);
    panel
}

fn unread() -> Panel {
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

/// Somebody who writes a message does not look at the question. An answer in words is none.
#[test]
fn words_that_answer_nothing_are_for_the_box() {
    for (typed, for_the_box) in [
        ("fix the tests", "f"),
        ("now fix it", "now"),
        ("nobody", "nob"),
        ("no, any other day", ""),
        ("yes please", ""),
        ("yes", ""),
    ] {
        let mut panel = yes_or_no();
        write(&mut panel, typed);
        assert_eq!(panel.stray(), for_the_box, "{typed}");
        assert_eq!(panel.hears_a_message(), !for_the_box.is_empty(), "{typed}");
        press(&mut panel, Right);
        assert!(!panel.hears_a_message(), "back at the question");
    }
    let mut panel = yes_or_no();
    write(&mut panel, "no, not today");
    assert!(show(&mut panel, 60, 20)[4].contains("not an answer"));
    let mut panel = yes_or_no();
    panel.paste("fix the tests");
    assert_eq!(panel.stray(), "fix the tests");
    // Here they are the reason of the refusal.
    let mut panel = permission();
    write(&mut panel, "fix the tests");
    assert_eq!(panel.stray(), "");
}

#[test]
fn letters_that_came_too_early_are_for_the_box_unless_they_are_an_answer() {
    let early = |panel: &mut Panel, typed: &str| {
        let letters = typed.chars().filter_map(|letter| panel.too_early(letter));
        letters.collect::<Vec<_>>()
    };
    assert_eq!(early(&mut unread(), "yes"), [""; 0]);
    assert_eq!(early(&mut unread(), "yes please"), [""; 0]);
    assert_eq!(early(&mut unread(), "yyyyyy"), [""; 0], "a held key");
    let mut panel = unread();
    assert_eq!(early(&mut panel, "now"), ["now"]);
    assert!(panel.hears_a_message());
    // It may be a password, and the box shows what is in it.
    assert_eq!(early(&mut Panel::line("Key", "", true), "hunter2"), [""; 0]);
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
    let mut panel = unread();
    assert_eq!(press(&mut panel, Enter), None, "it was never on screen");
    let mut panel = unread().at(None);
    show(&mut panel, 60, 20);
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

/// Yes and no, and no words of the user's own.
fn yes_or_no() -> Panel {
    let choices = vec![
        Choice::new("Confirm", "y yes"),
        Choice::new("Cancel", "n no"),
    ];
    let mut panel = Panel::new("△ Always allow?", choices).about(vec![Line::code("cargo *")]);
    show(&mut panel, 60, 20);
    panel
}

const SENTENCES: [&str; 6] = [
    "no, not today",
    "please look at the currency",
    "yes but not now",
    "wait, why?",
    "ny",
    "нет, any",
];

#[test]
fn a_sentence_is_never_a_yes() {
    for sentence in SENTENCES {
        for pasted in [false, true] {
            let mut panel = yes_or_no();
            match pasted {
                true => panel.paste(sentence),
                false => write(&mut panel, sentence),
            }
            assert_eq!(
                press(&mut panel, Enter),
                Some(Reply::Picked(1)),
                "{sentence}"
            );
            let mut panel = permission();
            match pasted {
                true => panel.paste(sentence),
                false => write(&mut panel, sentence),
            }
            let said = Some(Reply::Said(sentence.into()));
            assert_eq!(press(&mut panel, Enter), said, "{sentence}");
        }
    }
}

/// Where the line is for wishes, a refusal in words would start work.
#[test]
fn a_sentence_goes_into_a_line_only_where_that_says_no() {
    for sentence in SENTENCES {
        let choices = vec![
            Choice::new("Send it", "y yes"),
            Choice::new("No", "n no"),
            Choice::new("Say what to fix", "s say").say("what should be fixed?"),
        ];
        let mut panel = Panel::new("Send this to claude to fix?", choices);
        show(&mut panel, 60, 20);
        write(&mut panel, sentence);
        assert_eq!(
            press(&mut panel, Enter),
            Some(Reply::Picked(1)),
            "{sentence}"
        );
    }
    let mut panel = Panel::list("Which?", &["red".into(), "blue".into()]);
    show(&mut panel, 60, 20);
    write(&mut panel, "no, not these");
    let said = Some(Reply::Said("no, not these".into()));
    assert_eq!(press(&mut panel, Enter), said);
}

#[test]
fn after_a_sentence_only_an_arrow_selects_something_else() {
    let mut panel = yes_or_no();
    write(&mut panel, "say yes");
    assert_eq!(panel.at, Some(1));
    for _ in 0..9 {
        press(&mut panel, KeyCode::Backspace);
    }
    write(&mut panel, "y");
    assert_eq!(panel.at, Some(1));
    assert!(show(&mut panel, 60, 20)[4].contains("waits in the box"));
    press(&mut panel, Left);
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(0)));
    write(&mut panel, "no");
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(1)));
}

#[test]
fn a_sentence_selects_nothing_where_nothing_says_no() {
    let mut panel = Panel::new(
        "Which?",
        vec![Choice::new("Red", "r"), Choice::new("Blue", "b")],
    );
    show(&mut panel, 60, 20);
    write(&mut panel, "green or red");
    assert_eq!(press(&mut panel, Enter), None);
}

fn script(steps: usize) -> Panel {
    let mut panel = unread();
    panel.body = Page::default();
    panel.about(
        (1..=steps)
            .map(|n| Line::code(format!("$ step {n}")))
            .collect(),
    )
}

#[test]
fn a_long_command_can_be_read_to_its_end() {
    let mut panel = script(40);
    let first = show(&mut panel, 60, 12);
    assert_eq!(first.len(), 12);
    assert!(first[1].contains("$ step 1 "), "{first:#?}");
    assert!(
        first[8].contains("rows 1 to 7 of 40, ↓ shows the rest"),
        "{first:#?}"
    );
    let drawn = panel.draw(Paint::none(), 60, 12);
    for _ in 0..40 {
        panel.scroll(1, Paint::none(), 60, drawn.body.len());
    }
    let last = show(&mut panel, 60, 12);
    assert!(last[7].contains("$ step 40 "), "{last:#?}");
    assert!(
        last[8].contains("rows 34 to 40 of 40, ↑ shows the rest"),
        "{last:#?}"
    );
}

#[test]
fn one_long_line_counts_as_the_rows_it_takes() {
    let mut panel = unread();
    panel.body = Page::default();
    let mut panel = panel.about(vec![Line::code("x".repeat(560))]);
    let shown = show(&mut panel, 60, 8);
    assert!(shown[4].contains("rows 1 to 3 of 10"), "{shown:#?}");
}

#[test]
fn a_yes_is_selected_only_when_the_end_was_in_view() {
    for (wide, most) in [(60, 12), (30, 4)] {
        let mut panel = script(40);
        let shown = show(&mut panel, wide, most).join("\n");
        assert!(shown.contains("[Reject]"), "{shown}");
        assert!(shown.contains(" of 40"), "{shown}");
        let height = panel.draw(Paint::none(), wide, most).body.len();
        panel.scroll(3, Paint::none(), wide, height);
        assert!(show(&mut panel, wide, most).join("\n").contains("[Reject]"));
        // Nobody has read what was passed over.
        panel.scroll(isize::MAX, Paint::none(), wide, height);
        let shown = show(&mut panel, wide, most).join("\n");
        assert!(
            shown.contains("$ step 40") && shown.contains("[Reject]"),
            "{shown}"
        );
        panel.scroll(isize::MIN, Paint::none(), wide, height);
        for _ in 0..40 {
            panel.scroll(1, Paint::none(), wide, height);
            show(&mut panel, wide, most);
        }
        let shown = show(&mut panel, wide, most).join("\n");
        assert!(
            shown.contains("$ step 40") && shown.contains("[Allow once]"),
            "{shown}"
        );
        // It was read, and stays so.
        panel.scroll(isize::MIN, Paint::none(), wide, height);
        assert!(
            show(&mut panel, wide, most)
                .join("\n")
                .contains("[Allow once]")
        );
    }
}

/// Presses `key` until the panel was in view to its end. Returns all that was, in this order.
fn read_with(panel: &mut Panel, key: KeyCode, wide: usize, most: usize) -> String {
    let mut all = show(panel, wide, most).join("\n");
    for _ in 0..100 {
        if panel.read {
            break;
        }
        assert_eq!(press(panel, key), None, "{all}");
        all += &show(panel, wide, most).join("\n");
    }
    all
}

#[test]
fn nothing_is_allowed_before_all_of_it_was_in_view() {
    for (wide, most) in [(60, 12), (30, 4)] {
        let mut panel = script(40);
        let start = show(&mut panel, wide, most).join("\n");
        assert_eq!(press(&mut panel, Char('y')), None);
        let next = show(&mut panel, wide, most).join("\n");
        assert!(next.contains("first read all of it"), "{next}");
        assert!(!next.contains("$ step 1 "), "{next}");
        let all = start + &read_with(&mut panel, Enter, wide, most);
        for step in 1..=40 {
            assert!(all.contains(&format!("$ step {step} ")), "{step}: {all}");
        }
        assert!(all.contains("that was the rest"), "{all}");
        assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(0)));
    }
}

#[test]
fn the_same_letter_goes_on_and_selects_at_the_end() {
    let mut panel = script(40);
    read_with(&mut panel, Char('y'), 60, 12);
    assert_eq!(press(&mut panel, Char('y')), None);
    assert_eq!(press(&mut panel, Enter), Some(Reply::Picked(0)));
    let mut word = script(40);
    show(&mut word, 60, 12);
    write(&mut word, "yes");
    let shown = show(&mut word, 60, 12).join("\n");
    assert!(
        shown.contains("rows 7 to 13 of 40"),
        "one word, one part: {shown}"
    );
}

#[test]
fn a_number_or_a_click_allows_nothing_that_was_not_in_view() {
    let options = ["delete it".to_string(), "keep it".to_string()];
    let lines = (1..=40).map(|n| Line::words(format!("line {n}")));
    let mut panel = Panel::list("Question", &options).about(lines.collect());
    show(&mut panel, 60, 12);
    write(&mut panel, "1");
    assert_eq!(press(&mut panel, Enter), None);
    show(&mut panel, 60, 12);
    assert_eq!(panel.pick(0), None);
    // An answer of the user's own words is none of these.
    assert_eq!(panel.pick(2), None);
    assert!(panel.line.is_some());
}

#[test]
fn a_letter_before_an_early_enter_is_not_the_start_of_the_next_words() {
    let mut panel = script(40);
    show(&mut panel, 60, 12);
    write(&mut panel, "y");
    press(&mut panel, Enter);
    write(&mut panel, "please wait");
    let line = panel.line.as_ref().map(|line| line.input.text());
    assert_eq!(line, Some("please wait"));
}

#[test]
fn a_no_needs_no_reading() {
    for keys in [vec![Char('n'), Enter], vec![Esc], vec![Enter]] {
        let mut panel = script(40);
        show(&mut panel, 60, 12);
        for key in &keys {
            assert_eq!(press(&mut panel, *key), None);
        }
        let no = Some(Reply::Said(String::new()));
        assert_eq!(press(&mut panel, Enter), no, "{keys:?}");
    }
}

#[test]
fn after_a_jump_it_goes_on_where_nobody_has_been() {
    let mut panel = script(40);
    show(&mut panel, 60, 12);
    panel.scroll(isize::MAX, Paint::none(), 60, 7);
    show(&mut panel, 60, 12);
    press(&mut panel, Char('y'));
    let shown = show(&mut panel, 60, 12).join("\n");
    assert!(shown.contains("rows 7 to 13 of 40"), "{shown}");
}

#[test]
fn what_was_read_stays_read_when_the_window_changes() {
    let lines = (1..=20).map(|n| Line::code(format!("{n} {}", "x".repeat(70))));
    let mut panel = unread();
    panel.body = Page::default();
    let mut panel = panel.about(lines.collect());
    show(&mut panel, 100, 12);
    show(&mut panel, 60, 12);
    press(&mut panel, Char('y'));
    let shown = show(&mut panel, 60, 12).join("\n");
    // Seven lines were read, and now take two rows each.
    assert!(shown.contains("rows 14 to 20 of 40"), "{shown}");
}

#[test]
fn reading_to_the_end_does_not_undo_what_the_user_selected() {
    for key in [Char('n'), Left, Right] {
        let mut panel = script(40);
        show(&mut panel, 60, 12);
        press(&mut panel, key);
        let at = panel.at;
        panel.scroll(isize::MAX, Paint::none(), 60, 7);
        show(&mut panel, 60, 12);
        assert_eq!(panel.at, at);
    }
}

#[test]
fn a_window_too_narrow_for_a_character_shows_nothing_to_agree_to() {
    let mut panel = script(2);
    for _ in 0..9 {
        let drawn = panel.draw(Paint::none(), 7, 20);
        assert!(drawn.unseen && drawn.buttons.is_empty());
        for key in [Char('y'), Enter] {
            assert_eq!(press(&mut panel, key), None);
        }
    }
}

#[test]
fn nothing_of_a_very_long_file_is_left_out() {
    let mut panel = script(60_000);
    let shown = show(&mut panel, 60, 12);
    assert!(shown[1].contains("$ step 1 "), "{shown:#?}");
    assert!(shown[8].contains(" of 60000"), "{shown:#?}");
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
