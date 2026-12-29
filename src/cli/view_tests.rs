use std::time::Duration;

use serde_json::json;

use super::*;
use crate::protocol::Role;

/// The window that finished lines are fitted to here.
const WIDTH: usize = 60;
const SIZE: (usize, usize) = (WIDTH, 24);

struct Turn {
    view: View,
    now: Instant,
    out: String,
    width: usize,
}

fn printed(lines: &Lines, width: usize) -> String {
    let lines = lines.iter().map(|line| line.printed(Paint::none(), width));
    lines.collect()
}

impl Turn {
    fn new() -> Self {
        let mut view = View::new(Paint::none(), Path::new("/work"));
        let now = Instant::now();
        view.begin(now);
        Self {
            view,
            now,
            out: String::new(),
            width: WIDTH,
        }
    }

    fn send(&mut self, event: &LiveEvent) -> &mut Self {
        let lines = self.view.event(event, self.now);
        self.out += &printed(&lines, self.width);
        self
    }

    fn say(&mut self, text: &str) -> &mut Self {
        self.send(&LiveEvent::Text { text: text.into() })
    }

    fn step(&mut self, name: &str, arguments: Value, outcome: Outcome, content: &str) -> &mut Self {
        self.start(name, arguments);
        self.send(&LiveEvent::ToolEnd {
            result: result(outcome, content, None),
        })
    }

    fn start(&mut self, name: &str, arguments: Value) -> &mut Self {
        self.send(&LiveEvent::ToolStart {
            call: call(name, arguments),
        })
    }

    fn end(&mut self) -> &str {
        let lines = self.view.end(self.now);
        self.out += &printed(&lines, self.width);
        &self.out
    }
}

fn call(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: "1".into(),
        name: name.into(),
        arguments,
    }
}

fn result(outcome: Outcome, content: &str, diff: Option<&str>) -> ToolResult {
    ToolResult {
        call_id: "1".into(),
        outcome,
        content: content.into(),
        diff: diff.map(Into::into),
        data: Value::Null,
        attachments: Vec::new(),
    }
}

fn verified(rung: Rung, status: Status) -> LiveEvent {
    LiveEvent::Verify {
        evidence: Evidence {
            rung,
            status,
            command: "cargo test".into(),
            exit_code: None,
            signal: None,
            duration_ms: 400,
            scope: Vec::new(),
            output: "error: it broke".into(),
        },
    }
}

fn from(agent: &str, event: LiveEvent) -> LiveEvent {
    LiveEvent::Agent {
        agent: agent.into(),
        event: Box::new(event),
    }
}

#[test]
fn many_quiet_steps_are_one_line_and_changes_have_their_own() {
    let mut turn = Turn::new();
    turn.say("Looking.\n");
    for path in ["/work/a.rs", "/work/b.rs"] {
        turn.step("Read", json!({"file_path": path}), Outcome::Success, "");
    }
    turn.step("grep", json!({"pattern": "x"}), Outcome::Success, "");
    turn.start("edit", json!({"path": "src/a.rs"}));
    let diff = "--- a\n+++ b\n@@ -1 +1,2 @@\n-old\n+new\n+more";
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Success, "", Some(diff)),
    });
    turn.say("Done.");
    assert_eq!(
        turn.end(),
        "● Looking.\n\n  read 2 files, 1 search\n╭ ± src/a.rs\n│ -old\n│ +new\n│ +more\n╰ +2 -1\n\n● Done.\n"
    );
}

#[test]
fn a_command_that_goes_on_does_not_look_finished() {
    let mut turn = Turn::new();
    let started = result(Outcome::Success, "[It still runs after 120s]", None);
    let data = json!({"background": "b1"});
    turn.send(&LiveEvent::ToolStart {
        call: call("bash", json!({"command": "npm start"})),
    });
    turn.send(&LiveEvent::ToolEnd {
        result: ToolResult { data, ..started },
    });
    let shown = turn.end();
    assert!(
        shown.contains("npm start  goes on in the background as b1"),
        "{shown}"
    );
}

#[test]
fn a_failed_command_shows_the_end_of_its_output() {
    let mut turn = Turn::new();
    let output: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
    let run = json!({"command": "cargo test"});
    turn.step("bash", run, Outcome::Error, &output.join("\n"));
    let out = turn.end();
    assert!(out.starts_with("╭ $ cargo test\n│ line 21\n"), "{out}");
    let end = "│ line 30\n╰ failed 0.0s  20 more lines, ctrl-o shows them\n";
    assert!(out.ends_with(end), "{out}");
}

#[test]
fn a_command_that_worked_is_one_line() {
    let mut turn = Turn::new();
    turn.step("Bash", json!({"command": "ls"}), Outcome::Success, "a\nb");
    assert_eq!(turn.end(), "  $ ls  0.0s\n");
}

#[test]
fn what_was_shortened_can_be_shown_after_all() {
    let mut turn = Turn::new();
    let output: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
    let run = json!({"command": "x"});
    turn.step("bash", run, Outcome::Error, &output.join("\n"));
    let shown = printed(&turn.view.toggle_details(), WIDTH);
    assert!(shown.starts_with("    line 1\n"), "{shown}");
    assert!(turn.view.toggle_details().is_empty());
}

#[test]
fn a_file_in_an_agents_copy_is_named_as_in_the_project() {
    let mut turn = Turn::new();
    let path = "/work/.varuna/worktrees/a03cf109/claude-haiku/src/lib.rs";
    turn.step("write", json!({"path": path}), Outcome::Success, "");
    assert_eq!(turn.end(), "  ± src/lib.rs\n");
}

#[test]
fn the_end_of_a_reply_stays_above_the_checks() {
    let mut turn = Turn::new();
    turn.send(&LiveEvent::Text {
        text: "All done.".into(),
    });
    turn.send(&LiveEvent::Checking {
        what: "running the tests".into(),
    });
    turn.send(&verified(Rung::Test, Status::Passed));
    let out = turn.end();
    assert!(out.find("All done.") < out.find("✓ tests"), "{out}");
}

#[test]
fn a_failed_test_run_shows_its_end() {
    let mut turn = Turn::new();
    let mut event = verified(Rung::Test, Status::Failed);
    if let LiveEvent::Verify { evidence } = &mut event {
        let lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
        evidence.output = lines.join("\n");
    }
    turn.send(&event);
    let out = turn.end();
    let end = "│ line 30\n╰ cargo test  20 more lines, ctrl-o shows them\n";
    assert!(out.ends_with(end), "{out}");
}

#[test]
fn a_failed_test_is_named_although_only_the_end_of_the_output_is_shown() {
    let trace: Vec<String> = (1..=30).map(|n| format!("      at line {n}")).collect();
    let trace = trace.join("\n");
    let node = format!(
        "✖ sums (1.8ms)\n▶ group\n  ✖ inner (0.2ms)\n✖ group (2ms)\nℹ tests 2\n\n✖ failing tests:\n\ntest at a.test.js:4:1\n✖ sums (1.8ms)\n  Error: no\n{trace}\n"
    );
    let many: String = (1..=5).map(|n| format!("test t{n} ... FAILED\n")).collect();
    // Named twice, the second time with its file.
    let pytest = "____ test_sum ____\nE   assert 1 == 2\ntest_a.py:3: AssertionError\n=== short test summary info ===\nFAILED test_a.py::test_sum - assert 1 == 2\n".to_owned();
    for (status, output, head) in [
        (Status::Failed, &node, "✗ tests failed: sums, inner"),
        (
            Status::Failed,
            &pytest,
            "✗ tests failed: test_a.py::test_sum",
        ),
        (
            Status::Failed,
            &"error: nothing named".to_owned(),
            "✗ tests failed",
        ),
        (
            Status::Failed,
            &many,
            "✗ tests failed: t1, t2, t3 and 2 more",
        ),
        (
            Status::Inconclusive,
            &format!("It fails, and nobody knows why.\n{node}"),
            "! tests fail, unclear whether before this change too: sums, inner",
        ),
        (
            Status::FailedBefore,
            &format!("2 problems, all there before this change.\n{node}"),
            "! tests failed before this change too: sums, inner",
        ),
    ] {
        let mut turn = Turn::new();
        turn.width = 90;
        let mut event = verified(Rung::Test, status);
        if let LiveEvent::Verify { evidence } = &mut event {
            evidence.exit_code = Some(1);
            evidence.output = output.clone();
        }
        turn.send(&event);
        let out = turn.end();
        assert!(out.starts_with(&format!("╭ {head}\n")), "{out}");
    }
}

#[test]
fn a_check_that_failed_before_the_change_too_says_so_and_what_became_of_it() {
    let mut turn = Turn::new();
    let mut event = verified(Rung::Test, Status::FailedBefore);
    let LiveEvent::Verify { evidence } = &mut event else {
        unreachable!()
    };
    evidence.output =
        "1 problem, which was there before this change. No longer there: t2\nlong".into();
    turn.send(&event);
    assert_eq!(
        turn.end(),
        "╭ ! tests failed before this change too\n│ 1 problem, which was there before this change. No longer there: t2\n╰ cargo test  1 more line, ctrl-o shows it\n"
    );
}

#[test]
fn a_failed_check_that_nobody_can_place_shows_what_it_said_and_why_it_is_unclear() {
    let mut turn = Turn::new();
    let mut event = verified(Rung::Test, Status::Inconclusive);
    let LiveEvent::Verify { evidence } = &mut event else {
        unreachable!()
    };
    evidence.exit_code = Some(1);
    let lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
    let why = "It fails, and nobody knows whether it did before this change: no snapshot.";
    evidence.output = format!("{why}\n{}", lines.join("\n"));
    turn.send(&event);
    let out = turn.end();
    let start = format!("╭ ! tests fail, unclear whether before this change too\n│ {why}\n│ line ");
    assert!(out.starts_with(&start), "{out}");
    let end = "│ line 30\n╰ cargo test  20 more lines, ctrl-o shows them\n";
    assert!(out.ends_with(end), "{out}");
}

#[test]
fn an_address_is_never_broken_over_lines() {
    let mut turn = Turn::new();
    let address = format!("https://example.com/{}", "a".repeat(90));
    turn.send(&LiveEvent::Notice {
        text: format!("Open {address}"),
    });
    assert_eq!(turn.end(), format!("  Open {address}\n"));
}

#[test]
fn checks_share_a_line_and_say_what_was_not_checked() {
    let mut turn = Turn::new();
    turn.width = 80;
    turn.send(&verified(Rung::Syntax, Status::Passed))
        .send(&verified(Rung::Lint, Status::Skipped))
        .send(&verified(Rung::Diagnostics, Status::Unavailable))
        .send(&verified(Rung::Test, Status::Failed));
    assert_eq!(
        turn.end(),
        "  ✓ syntax  ? types not checked, tool missing\n╭ ✗ tests failed\n│ error: it broke\n╰ cargo test\n  ? not set up here: lint\n"
    );
    turn.out.clear();
    turn.send(&verified(Rung::Lint, Status::Skipped));
    assert_eq!(turn.end(), "", "said once is enough");
}

#[test]
fn how_to_trust_the_folder_is_said_once_in_a_chat() {
    let mut turn = Turn::new();
    let mut untrusted = verified(Rung::Test, Status::Unavailable);
    if let LiveEvent::Verify { evidence } = &mut untrusted {
        evidence.command = "tests need `varuna trust`".into();
    }
    turn.send(&verified(Rung::Syntax, Status::Passed))
        .send(&untrusted);
    assert_eq!(
        turn.end(),
        "  ✓ syntax\n  ? tests not checked, this folder is not trusted (`varuna trust` changes that)\n"
    );
    turn.out.clear();
    turn.send(&untrusted);
    assert_eq!(
        turn.end(),
        "  ? tests not checked, this folder is not trusted\n"
    );
}

#[test]
fn checks_that_are_not_set_up_are_named_in_one_go() {
    let mut turn = Turn::new();
    turn.send(&verified(Rung::Syntax, Status::Skipped))
        .send(&verified(Rung::Lint, Status::Skipped))
        .say("Now the second file.\n")
        .send(&verified(Rung::Syntax, Status::Passed))
        .send(&verified(Rung::Lint, Status::Skipped))
        .say("Done.\n")
        .send(&verified(Rung::Test, Status::Skipped));
    let rest =
        "● Now the second file.\n\n  ✓ syntax\n\n● Done.\n\n  ? not set up here: lint, tests\n";
    assert_eq!(turn.end(), rest);
    assert!(!turn.view.unchecked());
}

#[test]
fn a_project_without_any_check_is_told_in_one_line() {
    let mut turn = Turn::new();
    let rungs = [
        Rung::Syntax,
        Rung::Format,
        Rung::Lint,
        Rung::Diagnostics,
        Rung::Test,
    ];
    for rung in rungs {
        turn.send(&verified(rung, Status::Skipped));
    }
    let line = "  ? nothing checked it: no syntax, format, lint, types or tests set up here\n";
    assert_eq!(turn.end(), line);
    assert!(turn.view.unchecked());
    turn.out.clear();
    turn.send(&verified(Rung::Test, Status::Skipped));
    assert_eq!(turn.end(), "", "said once is enough");
    assert!(!turn.view.unchecked(), "so the line below has to say it");
}

#[test]
fn a_check_that_hung_or_crashed_is_shown_as_a_failure() {
    for (status, how) in [
        (Status::TimedOut, "took too long"),
        (Status::Signalled, "crashed"),
    ] {
        let mut turn = Turn::new();
        turn.send(&verified(Rung::Test, status));
        let expected = format!("╭ ✗ tests {how}\n│ error: it broke\n╰ cargo test\n");
        assert_eq!(turn.end(), expected);
    }
}

#[test]
fn switching_to_a_stronger_model_is_always_shown() {
    let mut turn = Turn::new();
    let route = |trigger: &str| LiveEvent::Routing {
        role: Role::Edit,
        backend: "openai/big".into(),
        trigger: trigger.into(),
    };
    turn.send(&route("default")).send(&route("verify_failure"));
    assert_eq!(
        turn.end(),
        "  ↑ stronger model: openai/big, because the checks kept\n    failing\n"
    );
    // Another provider is not a stronger model.
    turn.out.clear();
    turn.send(&route("availability"));
    assert!(!turn.out.contains('↑'), "{}", turn.out);
}

#[test]
fn a_model_that_a_stray_key_speaks_for_is_no_change_of_model() {
    let mut turn = Turn::new();
    turn.send(&LiveEvent::Routing {
        role: Role::Edit,
        backend: "groq/m".into(),
        trigger: "env:GROQ_API_KEY".into(),
    });
    assert_eq!(turn.view.asker(None), "groq/m");
    assert_eq!(turn.end(), "");
}

#[test]
fn whoever_was_named_for_a_turn_speaks_in_it_without_another_line() {
    let mut turn = Turn::new();
    for (who, why) in [("openai/m", "default"), ("claude", "named_for_this_turn")] {
        turn.send(&LiveEvent::Routing {
            role: Role::Edit,
            backend: who.into(),
            trigger: why.into(),
        });
        assert_eq!(turn.view.asker(None), who);
    }
    assert_eq!(turn.end(), "");
}

#[test]
fn every_helper_has_one_live_line_under_the_name_the_user_typed() {
    let mut turn = Turn::new();
    turn.send(&LiveEvent::Routing {
        role: Role::Edit,
        backend: "claude:opus + codex".into(),
        trigger: "named_by_user".into(),
    });
    let read = call("Read", json!({"file_path": "/work/src/a.rs"}));
    turn.send(&from("claude:opus", LiveEvent::ToolStart { call: read }));
    turn.send(&from("codex", LiveEvent::TurnEnd));
    let live = turn.view.live(turn.now + Duration::from_secs(72), SIZE);
    let live: Vec<String> = live.iter().map(|l| l.trim_end().into()).collect();
    let row = |start: &str| live.iter().find(|line| line.starts_with(start));
    let row = |start: &str| row(start).unwrap_or_else(|| panic!("{live:#?}"));
    assert!(row("  ├ claude:opus  reading src/a.rs").ends_with("1m 12s"));
    row("  ╰ codex        done");
}

#[test]
fn what_helpers_do_stays_out_of_the_scrollback_except_changes_and_trouble() {
    let mut turn = Turn::new();
    let say = |text: &str| LiveEvent::Text { text: text.into() };
    turn.send(&from("codex", say("blah\n")));
    turn.send(&from(
        "codex",
        LiveEvent::Notice {
            text: "asks".into(),
        },
    ));
    let edit = call("file_change", json!({"path": "/work/a.rs"}));
    turn.send(&from("codex", LiveEvent::ToolStart { call: edit }));
    let done = result(Outcome::Success, "", None);
    turn.send(&from("codex", LiveEvent::ToolEnd { result: done }));
    assert_eq!(turn.end(), "  codex  asks\n  codex  ± a.rs\n");
}

#[test]
fn a_paragraph_is_live_until_its_line_ends() {
    let mut turn = Turn::new();
    turn.say("Half a **line");
    assert_eq!(turn.out, "");
    // The other half of the mark may still come, so it looks finished already.
    assert_eq!(turn.view.live(turn.now, SIZE)[0], "● Half a line");
    turn.say("**\n");
    assert_eq!(turn.out, "● Half a line\n");
}

#[test]
fn no_live_line_is_wider_than_the_window() {
    for width in [20, 40, 80] {
        let mut turn = Turn::new();
        let long = "cargo test --workspace --all-features -- --nocapture some_very_long_name";
        turn.start("bash", json!({"command": long}));
        turn.send(&from("anthropic/claude-opus-5-6", LiveEvent::TurnEnd));
        for line in turn.view.live(turn.now, (width, 24)) {
            assert!(text::width(&line) <= width, "{width}: {line:?}");
        }
    }
}

#[test]
fn thinking_is_shown_only_when_asked_for() {
    let think = LiveEvent::Thinking {
        text: "hmm\n".into(),
    };
    let mut turn = Turn::new();
    turn.send(&think);
    turn.view.details = true;
    turn.send(&think);
    assert_eq!(turn.end(), "    hmm\n");
}

#[test]
fn a_reply_is_marked_where_it_begins_and_lines_up_below() {
    let mut turn = Turn::new();
    turn.width = 20;
    turn.say("one two three four five\n\nnew thought\n");
    let shown = "● one two three four\n  five\n\n  new thought\n";
    assert_eq!(turn.end(), shown);
}

fn team(names: &str) -> LiveEvent {
    LiveEvent::Routing {
        role: Role::Edit,
        backend: names.into(),
        trigger: "named_by_user".into(),
    }
}

fn answer(agent: &str, text: &str) -> LiveEvent {
    LiveEvent::Answer {
        agent: agent.into(),
        text: text.into(),
    }
}

/// For output without sections, such as that of `varuna run`.
#[test]
fn every_answer_of_a_team_stands_once_under_its_agents_name() {
    let mut turn = Turn::new();
    turn.send(&team("claude:opus + codex"));
    turn.send(&from(
        "claude:opus",
        LiveEvent::Text {
            text: "draft".into(),
        },
    ));
    turn.send(&answer("claude:opus", "fixed\n\n## codex\nnot codex"));
    turn.send(&answer("codex", "tested"));
    let shown = "● claude:opus\n  fixed\n\n  codex\n  not codex\n\n● codex\n  tested\n";
    assert_eq!(turn.end(), shown);
    assert!(turn.view.spoke());
}

#[test]
fn a_section_that_cannot_be_opened_does_not_say_so() {
    let mut turn = Turn::new();
    turn.send(&team("claude:opus + codex"));
    let (id, state) = ("claude:opus".into(), "started on claude:opus".into());
    turn.view.details = true;
    turn.send(&LiveEvent::Task { id, state });
    let text = "line\n".repeat(20);
    turn.send(&from("claude:opus", LiveEvent::Text { text }));
    let live = turn.view.live(turn.now, (60, 40)).join("\n");
    assert!(live.contains("● claude:opus  14 more above\n"), "{live}");
    assert!(turn.end().contains("claude:opus  started on"));
}

#[test]
fn what_a_stopped_agent_wrote_is_in_the_output_too() {
    let mut turn = Turn::new();
    turn.send(&team("claude + codex"));
    let text = "The first half.".into();
    turn.send(&from("claude", LiveEvent::Text { text }));
    let (id, state) = ("claude".into(), "Cancelled".into());
    turn.send(&LiveEvent::Task { id, state });
    turn.send(&answer("claude", "It was stopped."));
    assert!(
        turn.end()
            .ends_with("● claude\n  The first half.\n\n  It was stopped.\n")
    );
}

#[test]
fn a_file_gets_the_answers_as_they_were_written() {
    let mut turn = Turn::new();
    turn.view.raw = true;
    turn.send(&team("claude + codex"));
    turn.send(&answer("claude", "- **fixed**"));
    turn.send(&answer("codex", "| a |"));
    assert_eq!(turn.end(), "## claude\n- **fixed**\n\n## codex\n| a |\n");
}

#[test]
fn agents_that_write_at_the_same_time_each_show_the_end_of_it() {
    let mut turn = Turn::new();
    turn.send(&team("claude + codex + agy"));
    for n in 1..=9 {
        for name in ["claude", "codex"] {
            let text = format!("{name} {n}\n");
            turn.send(&from(name, LiveEvent::Text { text }));
        }
    }
    let live = turn.view.live(turn.now, (WIDTH, 40)).join("\n");
    let place = |text: &str| live.find(text).unwrap_or_else(|| panic!("{text}: {live}"));
    assert!(
        place("● claude  5 more above") < place("│   claude 6"),
        "{live}"
    );
    assert!(place("│   claude 9") < place("● codex") && place("● codex") < place("│   codex 9"));
    assert!(live.contains("● agy  waiting for its turn"), "{live}");
    assert_eq!(turn.out, "", "nothing is finished yet");
}

#[test]
fn a_change_that_was_just_read_in_the_question_is_not_shown_again() {
    let diff = "@@ -1 +1 @@\n-old\n+new";
    let shown = |asked: bool| {
        let mut turn = Turn::new();
        turn.start("Edit", json!({"file_path": "/work/a.rs"}));
        if asked {
            turn.view.answered(None, "1", true, turn.now);
        }
        turn.send(&LiveEvent::ToolEnd {
            result: result(Outcome::Success, "", Some(diff)),
        });
        turn.end().to_owned()
    };
    assert!(shown(false).contains("+new"));
    assert_eq!(shown(true), "");
}

#[test]
fn output_that_arrives_in_pieces_is_shown_in_whole_lines() {
    let mut turn = Turn::new();
    turn.view.details = true;
    turn.start("bash", json!({"command": "x"}));
    for chunk in ["one ", "two\nthr", "ee"] {
        let (call_id, chunk) = ("1".into(), chunk.into());
        turn.send(&LiveEvent::ToolOutput { call_id, chunk });
    }
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Success, "one two\nthree", None),
    });
    assert_eq!(turn.end(), "╭ $ x\n│ one two\n│ three\n╰ 0.0s\n");
}

#[test]
fn a_command_of_the_user_shows_what_it_printed() {
    for is_live in [true, false] {
        let mut turn = Turn::new();
        let mut call = call("bash", json!({"command": "git status"}));
        call.id = "own-4".into();
        let mut result = result(Outcome::Success, "one\ntwo", None);
        result.call_id = call.id.clone();
        turn.send(&LiveEvent::ToolStart { call });
        if is_live {
            let (call_id, chunk) = (result.call_id.clone(), "one\ntwo\n".into());
            turn.send(&LiveEvent::ToolOutput { call_id, chunk });
        }
        turn.send(&LiveEvent::ToolEnd { result });
        assert_eq!(turn.end(), "╭ $ git status\n│ one\n│ two\n╰ 0.0s\n");
    }
}

#[test]
fn details_also_show_what_another_program_printed() {
    let mut turn = Turn::new();
    turn.view.details = true;
    turn.step("Bash", json!({"command": "ls"}), Outcome::Success, "a\nb");
    assert_eq!(turn.end(), "╭ $ ls\n│ a\n│ b\n╰ 0.0s\n");
}

#[test]
fn a_step_the_user_said_no_to_is_not_reported_again() {
    let mut turn = Turn::new();
    turn.start("Bash", json!({"command": "rm -r x"}));
    turn.view.answered(None, "1", false, turn.now);
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Error, "the user said no", None),
    });
    assert_eq!(turn.end(), "");
}

/// The last line may be the harmful one. This is a chat that is opened again, or a rule that said no.
#[test]
fn all_of_a_command_that_was_not_allowed_is_shown() {
    let long = format!("echo {}; rm -r private", "a".repeat(120));
    for (command, rows) in [
        (
            "echo 1\n\n  echo 2\nrm -r private",
            "echo 1\n│   echo 2\n│ rm -r private",
        ),
        (long.as_str(), long.as_str()),
    ] {
        let mut turn = Turn::new();
        turn.width = 200;
        let run = json!({ "command": command });
        turn.step("bash", run, Outcome::Denied, "The user said no.");
        let card = format!("╭ $ {rows}\n│ The user said no.\n╰ not allowed\n");
        assert_eq!(turn.end(), card);
    }
}

#[test]
fn a_flood_of_a_command_that_was_not_allowed_says_what_is_missing() {
    let mut turn = Turn::new();
    let run = json!({ "command": "echo\n".repeat(MAX_OUTPUT + 6) });
    turn.step("bash", run, Outcome::Denied, "The user said no.");
    let shown = turn.end();
    assert!(
        shown.ends_with("╰ not allowed  5 more lines, ctrl-o shows them\n"),
        "{shown}"
    );
}

#[test]
fn a_command_of_several_lines_says_how_many_are_not_shown() {
    let mut turn = Turn::new();
    let run = json!({"command": "\ncargo build\n\ncargo test\nls\n"});
    turn.step("bash", run, Outcome::Success, "");
    assert_eq!(turn.end(), "  $ cargo build  +2 lines  0.0s\n");
}

#[test]
fn a_step_that_failed_for_one_reason_is_one_line() {
    let mut turn = Turn::new();
    let read = json!({"file_path": "/work/a.rs"});
    turn.step("Read", read, Outcome::Error, "no such file");
    assert_eq!(turn.end(), "  read a.rs  failed 0.0s  no such file\n");
}

#[test]
fn places_in_one_file_are_told_apart() {
    let mut turn = Turn::new();
    turn.start("edit", json!({"path": "a.rs"}));
    let diff = "@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@\n-c\n+d";
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Success, "", Some(diff)),
    });
    assert_eq!(
        turn.end(),
        "╭ ± a.rs\n│ -a\n│ +b\n│ ⋮\n│ -c\n│ +d\n╰ +2 -2\n"
    );
}

#[test]
fn the_rest_of_a_long_change_has_no_line_numbers_of_the_diff_either() {
    let mut turn = Turn::new();
    turn.start("edit", json!({"path": "a.rs"}));
    let long = "+x\n".repeat(MAX_DIFF);
    let diff = format!("@@ -0,0 +1,60 @@\n{long}@@ -9 +69 @@\n-c\n+d");
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Success, "", Some(&diff)),
    });
    turn.end();
    let all = printed(&turn.view.toggle_details(), turn.width);
    assert!(all.contains("⋮\n    -c\n") && !all.contains("@@"), "{all}");
}

#[test]
fn a_very_long_line_is_cut_and_can_be_shown_after_all() {
    let mut turn = Turn::new();
    turn.width = 5000;
    let long = "x".repeat(MAX_WIDE + 1);
    turn.step("bash", json!({"command": "x"}), Outcome::Error, &long);
    assert!(!turn.end().contains(&long));
    let shown = printed(&turn.view.toggle_details(), turn.width);
    assert!(shown.contains(&long));
}

#[test]
fn the_time_a_question_waited_is_not_the_commands_time() {
    let mut turn = Turn::new();
    turn.start("bash", json!({"command": "x"}));
    turn.now += Duration::from_secs(90);
    turn.view.answered(None, "1", true, turn.now);
    turn.now += Duration::from_secs(2);
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Success, "", None),
    });
    assert!(turn.end().contains("$ x  2"), "{}", turn.out);
}

#[test]
fn two_helpers_with_one_name_are_two() {
    let mut turn = Turn::new();
    let task = |agent: &str| json!({"agent": agent, "task": "x"});
    let tasks = [task("claude"), task("codex"), task("claude")];
    turn.start("agent", json!({ "tasks": tasks }));
    let team = &turn.view.team;
    let names = (0..team.len()).filter_map(|at| Some(team.get(at)?.name.as_str()));
    assert_eq!(names.collect::<Vec<_>>(), ["claude", "codex", "claude-2"]);
}

#[test]
fn a_helper_that_failed_does_not_read_as_done() {
    let mut turn = Turn::new();
    let name = "openrouter/some-vendor/a-very-long-model-name";
    turn.view.join(name, turn.now);
    let id = name.into();
    turn.send(&from(name, LiveEvent::TurnEnd));
    let state = "Failed".into();
    turn.send(&LiveEvent::Task { id, state });
    let live = turn.view.live(turn.now, SIZE).join("\n");
    assert!(live.contains("failed"), "{live}");
}

#[test]
fn a_changed_line_that_looks_like_the_name_of_a_file_is_shown_and_counted() {
    let mut turn = Turn::new();
    turn.start("edit", json!({"path": "x.sql"}));
    let diff = "--- a/x.sql\n+++ b/x.sql\n@@ -1,2 +1,2 @@\n--- never run this\n-old\n+new\n+++i";
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Success, "", Some(diff)),
    });
    assert_eq!(
        turn.end(),
        "╭ ± x.sql\n│ --- never run this\n│ -old\n│ +new\n│ +++i\n╰ +2 -2\n"
    );
}

#[test]
fn a_heading_with_a_helpers_name_does_not_change_who_speaks() {
    let mut turn = Turn::new();
    turn.send(&LiveEvent::Routing {
        role: Role::Edit,
        backend: "claude".into(),
        trigger: "default".into(),
    });
    turn.start("agent", json!({"tasks": [{"agent": "codex", "task": "x"}]}));
    turn.say("## codex\nIt is done.\n");
    assert_eq!(turn.view.asker(None), "claude");
}

/// Each agent numbers its calls itself.
#[test]
fn an_answer_is_for_the_agent_that_asked_and_not_for_one_with_the_same_number() {
    let mut turn = Turn::new();
    for agent in ["claude", "codex"] {
        let mut call = call("bash", json!({"command": "ls"}));
        call.id = "1".into();
        turn.send(&from(agent, LiveEvent::ToolStart { call }));
    }
    turn.now += Duration::from_secs(60);
    turn.view.answered(Some("codex"), "1", true, turn.now);
    let since = |turn: &Turn, agent: &str| {
        let at = turn.view.team.find(agent).unwrap();
        let running = turn.view.team.get(at).unwrap().view.lead.find("1").unwrap();
        turn.now - running.since
    };
    assert_eq!(since(&turn, "codex"), Duration::ZERO);
    assert_eq!(since(&turn, "claude"), Duration::from_secs(60));
}

#[test]
fn details_also_show_what_helpers_do() {
    let mut turn = Turn::new();
    turn.view.details = true;
    let state = "started on codex".into();
    turn.send(&LiveEvent::Task {
        id: "a".into(),
        state,
    });
    let steps = [
        ("bash", json!({"command": "ls"}), Outcome::Success),
        ("Read", json!({"file_path": "/work/a.rs"}), Outcome::Error),
    ];
    for (name, arguments, outcome) in steps {
        let call = call(name, arguments);
        turn.send(&from("a", LiveEvent::ToolStart { call }));
        let result = result(outcome, "no such file\nat all", None);
        turn.send(&from("a", LiveEvent::ToolEnd { result }));
    }
    let shown = "  a  started on codex\n  a  $ ls\n  a  read a.rs  no such file\n";
    assert_eq!(turn.end(), shown);
}

#[test]
fn a_notice_stands_below_what_was_said_before_it() {
    let mut turn = Turn::new();
    turn.say("one\ntwo");
    turn.send(&LiveEvent::Notice {
        text: "careful".into(),
    });
    assert_eq!(turn.end(), "● one\n  two\n\n  careful\n");
}

/// The arguments of `todo`: done, now, or waiting.
fn todos(states: &[&str]) -> Value {
    let items = states.iter().enumerate();
    let items = items.map(|(n, status)| json!({"text": format!("task {n}"), "status": status}));
    json!({"todos": items.collect::<Vec<_>>()})
}

#[test]
fn a_list_of_tasks_is_live_while_something_remains_and_no_step_of_its_own() {
    let mut turn = Turn::new();
    turn.step(
        "todo",
        todos(&["done", "in_progress"]),
        Outcome::Success,
        "",
    );
    let live = turn.view.live(turn.now, SIZE).join("\n");
    assert!(
        live.contains("1 of 2 done") && live.contains("[•] task 1"),
        "{live}"
    );
    assert!(
        !live.contains("ctrl-t"),
        "that key works only in the chat: {live}"
    );
    assert_eq!(turn.end(), "");
}

#[test]
fn a_finished_list_goes_into_the_conversation_once() {
    let mut turn = Turn::new();
    let done = json!({"todos": [{"text": "Fix it", "status": "done", "evidence": "12 passed"}]});
    turn.step("todo", done.clone(), Outcome::Success, "");
    turn.step("todo", done, Outcome::Success, "");
    assert_eq!(
        turn.end(),
        "  Tasks  1 of 1 done\n  [✓] Fix it  (12 passed)\n"
    );
}

#[test]
fn a_list_that_was_refused_changes_nothing() {
    let mut turn = Turn::new();
    turn.step("todo", todos(&["in_progress"]), Outcome::Success, "");
    turn.step(
        "todo",
        todos(&["done"]),
        Outcome::Error,
        "Cannot mark it done without evidence.",
    );
    let live = turn.view.live(turn.now, SIZE).join("\n");
    assert!(live.contains("0 of 1 done"), "{live}");
    // Why is between the model and its tool.
    assert_eq!(turn.end(), "  the list of tasks stays as it was\n");
}

#[test]
fn details_show_the_list_at_every_change() {
    let mut turn = Turn::new();
    turn.view.details = true;
    turn.step(
        "todo",
        todos(&["in_progress", "pending"]),
        Outcome::Success,
        "",
    );
    assert!(
        turn.out.contains("[•] task 0\n  [ ] task 1"),
        "{}",
        turn.out
    );
}

#[test]
fn the_row_of_a_helper_says_how_far_it_is() {
    let mut turn = Turn::new();
    let start = LiveEvent::ToolStart {
        call: call("TodoWrite", todos(&["completed", "in_progress"])),
    };
    let end = LiveEvent::ToolEnd {
        result: result(Outcome::Success, "", None),
    };
    turn.send(&team("codex"))
        .send(&from("codex", start))
        .send(&from("codex", end));
    let live = turn.view.live(turn.now, SIZE).join("\n");
    assert!(live.contains("1 of 2 done · thinking"), "{live}");
}

fn wait(reason: &str, seconds: u64, attempt: u32) -> LiveEvent {
    LiveEvent::Waiting {
        reason: reason.into(),
        seconds,
        attempt,
    }
}

impl Turn {
    /// The rows that move, this many seconds later.
    fn live_after(&self, seconds: u64) -> String {
        let now = self.now + Duration::from_secs(seconds);
        self.view.live(now, (80, 24)).join("\n")
    }
}

#[test]
fn a_wait_counts_down_and_leaves_what_had_arrived() {
    let mut turn = Turn::new();
    turn.say("The first half");
    turn.send(&wait("groq: no network", 12, 1));
    assert_eq!(turn.out, "● The first half\n\n  groq: no network\n");
    for (later, shown) in [
        (0, "trying again in 12s · attempt 1"),
        (9, "trying again in 3s"),
        (13, "trying again now"),
    ] {
        let live = turn.live_after(later);
        assert!(live.contains(shown), "{live}");
    }
}

#[test]
fn the_reason_of_a_wait_is_written_once_however_often_it_is_tried() {
    let mut turn = Turn::new();
    turn.send(&wait("groq: no network", 12, 1));
    turn.send(&wait("groq: no network", 30, 2));
    let live = turn.live_after(0);
    assert!(live.contains("trying again in 30s · attempt 2"), "{live}");
    turn.send(&wait("groq: overloaded", 5, 3));
    assert_eq!(turn.end(), "  groq: no network\n  groq: overloaded\n");
}

#[test]
fn a_wait_is_over_with_the_next_word_but_not_with_one_of_another_agent() {
    let mut turn = Turn::new();
    turn.send(&wait("groq: no network", 12, 1));
    let text = LiveEvent::Text { text: "a".into() };
    turn.send(&from("codex", text.clone()));
    assert!(turn.live_after(0).contains("trying again"));
    turn.send(&text);
    assert!(!turn.live_after(0).contains("trying again"));
}

#[test]
fn a_wait_of_unknown_length_does_not_claim_to_be_over() {
    let mut turn = Turn::new();
    turn.send(&wait("codex: no network", 0, 3));
    let live = turn.live_after(0);
    assert!(live.contains("trying again · attempt 3"), "{live}");
}

#[test]
fn the_wait_of_a_helper_is_on_its_own_row() {
    let mut turn = Turn::new();
    turn.send(&from("codex", wait("codex: no network", 12, 3)));
    turn.send(&from("codex", wait("codex: no network", 12, 4)));
    let row = |turn: &Turn| {
        let live = turn.live_after(2);
        let row = live.lines().find(|line| line.starts_with("  ╰ codex"));
        row.map(str::to_string).unwrap_or(live)
    };
    let shown = row(&turn);
    assert!(shown.contains("trying again in 10s · attempt 4"), "{shown}");
    turn.send(&from("codex", LiveEvent::Text { text: "a".into() }));
    assert!(row(&turn).contains("writing"));
    assert_eq!(turn.end(), "  codex  codex: no network\n");
}

#[test]
fn a_file_has_no_live_row_so_the_reason_says_that_it_goes_on() {
    let mut turn = Turn::new();
    turn.view.raw = true;
    turn.send(&wait("groq: no network", 12, 1));
    turn.send(&from("codex", wait("codex: no network", 12, 1)));
    let expected = "  groq: no network; trying again\n  codex  codex: no network; trying again\n";
    assert_eq!(turn.end(), expected);
}

#[test]
fn what_the_user_says_in_the_middle_stands_where_it_was_read() {
    let mut turn = Turn::new();
    turn.say("I look at the cart.\n");
    turn.step("read", json!({"path": "a"}), Outcome::Success, "");
    turn.send(&LiveEvent::Message {
        text: "no, the shop".into(),
        events: 0,
        files: Vec::new(),
    });
    turn.say("Then the shop.\n");
    let expected = [
        "● I look at the cart.",
        "",
        "  read 1 file",
        "",
        "❯ no, the shop",
        "",
        "● Then the shop.",
        "",
    ];
    assert_eq!(turn.end().split('\n').collect::<Vec<_>>(), expected);
}

#[test]
fn a_picture_that_was_looked_at_has_a_line_of_its_own() {
    let mut turn = Turn::new();
    turn.step("read", json!({"path": "a.rs"}), Outcome::Success, "");
    turn.start("read", json!({"path": "docs/a.png"}));
    let mut result = result(Outcome::Success, "[Picture a.png, 1440x900]", None);
    result.attachments = vec![Attachment {
        name: "a.png".into(),
        width: 1440,
        height: 900,
        ..Attachment::default()
    }];
    turn.send(&LiveEvent::ToolEnd { result });
    assert_eq!(
        turn.end(),
        "  read 1 file\n  read docs/a.png  picture 1440×900\n"
    );
}
