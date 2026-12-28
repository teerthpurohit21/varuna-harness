use serde_json::json;

use super::*;
use crate::protocol::Role;

struct Turn {
    view: View,
    now: Instant,
    out: String,
}

impl Turn {
    fn new() -> Self {
        let mut view = View::new(Paint::none(), (60, 24), Path::new("/work"));
        let now = Instant::now();
        view.begin(now);
        Self {
            view,
            now,
            out: String::new(),
        }
    }

    fn send(&mut self, event: &LiveEvent) -> &mut Self {
        self.out += &self.view.event(event, self.now);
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
        self.out += &self.view.end();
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
    assert!(turn.view.toggle_details().starts_with("    line 1\n"));
    assert_eq!(turn.view.toggle_details(), "");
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
    turn.view.resize((80, 24));
    turn.send(&verified(Rung::Syntax, Status::Passed))
        .send(&verified(Rung::Lint, Status::Skipped))
        .send(&verified(Rung::Diagnostics, Status::Unavailable))
        .send(&verified(Rung::Test, Status::Failed));
    assert_eq!(
        turn.end(),
        "  ✓ syntax  ? lint not checked, none set up here\n  ? types not checked, tool missing\n╭ ✗ tests failed\n│ error: it broke\n╰ cargo test\n"
    );
    turn.out.clear();
    turn.send(&verified(Rung::Lint, Status::Skipped));
    assert_eq!(turn.end(), "", "said once is enough");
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
    turn.send(&route("availability"));
    assert!(
        !turn
            .view
            .event(&route("availability"), turn.now)
            .contains('↑')
    );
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
    turn.send(&from("claude-opus", LiveEvent::ToolStart { call: read }));
    turn.send(&from("codex", LiveEvent::TurnEnd));
    let live = turn.view.live(turn.now + Duration::from_secs(72));
    let live: Vec<String> = live.iter().map(|l| l.trim_end().into()).collect();
    assert_eq!(live.len(), 4);
    assert!(
        live[1].starts_with("  ├ claude:opus  reading src/a.rs"),
        "{}",
        live[1]
    );
    assert!(live[1].ends_with("1m 12s"));
    assert!(live[2].starts_with("  ╰ codex        done"), "{}", live[2]);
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
    assert_eq!(turn.view.live(turn.now)[0], "● Half a **line");
    turn.say("**\n");
    assert_eq!(turn.out, "● Half a line\n");
}

#[test]
fn no_live_line_is_wider_than_the_window() {
    for width in [20, 40, 80] {
        let mut turn = Turn::new();
        turn.view.resize((width, 24));
        let long = "cargo test --workspace --all-features -- --nocapture some_very_long_name";
        turn.start("bash", json!({"command": long}));
        turn.send(&from("anthropic/claude-opus-5-6", LiveEvent::TurnEnd));
        for line in turn.view.live(turn.now) {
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
    turn.view.resize((20, 24));
    turn.say("one two three four five\n\nnew thought\n");
    let shown = "● one two three four\n  five\n\n  new thought\n";
    assert_eq!(turn.end(), shown);
}

#[test]
fn every_answer_of_a_team_stands_under_its_agents_name() {
    let mut turn = Turn::new();
    turn.send(&LiveEvent::Routing {
        role: Role::Edit,
        backend: "claude + codex".into(),
        trigger: "named_by_user".into(),
    });
    turn.say("## claude\nfixed\n\n## codex\ntested\n\n## Notes\nnone\n");
    let shown = "● claude\n  fixed\n\n● codex\n  tested\n\n  Notes\n  none\n";
    assert_eq!(turn.end(), shown);
}

#[test]
fn a_change_that_was_just_read_in_the_question_is_not_shown_again() {
    let diff = "@@ -1 +1 @@\n-old\n+new";
    let shown = |asked: bool| {
        let mut turn = Turn::new();
        turn.start("Edit", json!({"file_path": "/work/a.rs"}));
        if asked {
            turn.view.answered("1", true, turn.now);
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
fn times_read_naturally() {
    let shown = [48, 72, 3700].map(|s| clock(Duration::from_secs(s)));
    assert_eq!(shown, ["48s", "1m 12s", "1h 01m"]);
    assert_eq!(took(Duration::from_millis(420)), "0.4s");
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
    turn.view.answered("1", false, turn.now);
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Error, "the user said no", None),
    });
    assert_eq!(turn.end(), "");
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
fn a_line_cut_at_the_edge_can_be_shown_after_all() {
    let mut turn = Turn::new();
    let long = "x".repeat(100);
    turn.step("bash", json!({"command": "x"}), Outcome::Error, &long);
    assert!(!turn.end().contains(&long));
    assert!(turn.view.toggle_details().contains(&long));
}

#[test]
fn the_time_a_question_waited_is_not_the_commands_time() {
    let mut turn = Turn::new();
    turn.start("bash", json!({"command": "x"}));
    turn.now += Duration::from_secs(90);
    turn.view.answered("1", true, turn.now);
    turn.now += Duration::from_secs(2);
    turn.send(&LiveEvent::ToolEnd {
        result: result(Outcome::Success, "", None),
    });
    assert!(turn.end().contains("$ x  2"), "{}", turn.out);
}

#[test]
fn a_helper_that_failed_does_not_read_as_done() {
    let mut turn = Turn::new();
    let name = "openrouter/some-vendor/a-very-long-model-name";
    turn.view.join(name, turn.now);
    let id = "openrouter-some-vendor-a-very-long-m".into();
    turn.send(&from(name, LiveEvent::TurnEnd));
    let state = "Failed".into();
    turn.send(&LiveEvent::Task { id, state });
    let live = turn.view.live(turn.now).join("\n");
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
    assert_eq!(turn.view.speaker(), "claude");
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

fn wait(reason: &str, seconds: u64, attempt: u32) -> LiveEvent {
    LiveEvent::Waiting {
        reason: reason.into(),
        seconds,
        attempt,
    }
}

#[test]
fn a_wait_counts_down_and_leaves_what_had_arrived() {
    let mut turn = Turn::new();
    turn.view.resize((80, 24));
    turn.say("The first half");
    turn.send(&wait("groq: no network", 12, 1));
    assert_eq!(turn.out, "● The first half\n\n  groq: no network\n");
    let live = |turn: &Turn, secs| {
        let now = turn.now + Duration::from_secs(secs);
        turn.view.live(now).join("\n")
    };
    assert!(live(&turn, 0).contains("trying again in 12s"));
    assert!(live(&turn, 9).contains("trying again in 3s"));
    assert!(live(&turn, 13).contains("trying again now"));

    // The same reason is not written again for each try.
    turn.send(&wait("groq: no network", 30, 2));
    let now = live(&turn, 0);
    assert!(now.contains("trying again in 30s · attempt 2"), "{now}");
    turn.say("The whole answer\n");
    assert!(!live(&turn, 0).contains("trying again"));
    assert_eq!(turn.end().matches("no network").count(), 1);
}

#[test]
fn the_wait_of_a_helper_is_on_its_own_line() {
    let mut turn = Turn::new();
    turn.send(&from("codex", wait("codex: no network", 0, 3)));
    let live = turn.view.live(turn.now);
    assert!(live[1].contains("codex  trying again now · attempt 3"));
    turn.send(&from("codex", LiveEvent::Text { text: "a".into() }));
    assert!(turn.view.live(turn.now)[1].contains("writing"));
    assert_eq!(turn.end(), "  codex  codex: no network\n");
}
