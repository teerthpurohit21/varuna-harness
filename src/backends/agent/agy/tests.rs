use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::backends::agent::question;
use crate::backends::agent::stage::{LIMIT, Stage, Talk, all, consent, ends, notices, user};
use crate::backends::agent::tests::offered;
use crate::pending::When;
use crate::permissions::{Approval, Decision, NO_RULE};
use crate::protocol::{AgentBackend, Asks, DelegateAccess, DelegateStatus, LiveEvent, Outcome};
use crate::tools::Subject;
use crate::workspace::slashed;

/// What the stand-in for agy does before every task. `hear` waits for a line from us and writes it down.
const OPENS: &str = r#"
[ "$1 $2" = "acp --help" ] && { echo " --cli_dir_name  a folder  --add-dir  one more" >&2; exit 0; }
[ "$1" = acp ] || exit 2
hear() { IFS= read -r line || exit 0; printf '%s\n' "$line" >> "$0.heard"; }
tell() { printf '{"jsonrpc":"2.0",%s}\n' "$1"; }
done_with() { tell "\"id\":$1,\"result\":$2"; }
number() { printf '%s\n' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/'; }
update() { tell "\"method\":\"session/update\",\"params\":{\"sessionId\":\"talk-1\",\"update\":$1}"; }
says() { update "{\"sessionUpdate\":\"agent_message_chunk\",\"messageId\":\"$1\",\"content\":{\"type\":\"text\",\"text\":\"$2\"}}"; }
call() { update "{\"sessionUpdate\":\"tool_call_update\",\"toolCallId\":\"$1\",\"name\":\"$2\",\"status\":\"$3\",\"args\":$4,\"rawInput\":$4$5}"; }
asks() { tell "\"id\":\"$1\",\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"talk-1\",\"toolCall\":{\"sessionUpdate\":\"tool_call\",\"toolCallId\":\"$2\",\"name\":\"$3\",\"status\":\"pending\",\"args\":$4,\"rawInput\":$4},\"options\":[{\"optionId\":\"allow\",\"name\":\"Allow\",\"kind\":\"allow_once\"},{\"optionId\":\"deny\",\"name\":\"Deny\",\"kind\":\"reject_once\"}]}"; }
runs() { asks "$1" "call$1" run_command "{\"CommandLine\":\"$2\",\"toolSummary\":\"run it\",\"WaitMsBeforeAsync\":5000}"; }
ends() { done_with "$1" "{\"stopReason\":\"$2\",\"usage\":{\"inputTokens\":7,\"outputTokens\":2,\"cachedReadTokens\":3,\"cachedWriteTokens\":0}}"; }
hear; done_with 1 '{"protocolVersion":1}'
"#;

/// A conversation in which it asks, and the prompt.
const STARTS: &str = r#"
hear; done_with 2 '{"sessionId":"talk-1"}'
hear; done_with 3 '{}'
hear; done_with 4 '{}'
hear
"#;

/// One that has the task when `script` goes on.
fn working(script: &str, answers: &[Approval]) -> Stage {
    Stage::of("agy", &format!("{OPENS}{STARTS}{script}"), answers)
}

fn allowed() -> Value {
    json!({"outcome": {"outcome": "selected", "optionId": "allow"}})
}

fn denied() -> Value {
    json!({"outcome": {"outcome": "selected", "optionId": "deny"}})
}

/// The words of each prompt that it got.
fn prompts(stage: &Stage) -> Vec<String> {
    let prompts = stage.requests("session/prompt").into_iter();
    let words = prompts.map(|p| {
        p["params"]["prompt"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    words.collect()
}

#[tokio::test]
async fn text_and_calls_are_on_screen_while_it_still_works() {
    // It goes on only when the test has seen what it said until then.
    let stage = working(
        r#"
        says step-1 Look
        says step-1 ing
        call call1 run_command in_progress '{"CommandLine":"make test"}'
        until [ -e "$0.seen" ]; do sleep 0.05; done
        asks a1 call1 run_command '{"CommandLine":"make test"}'; hear
        call call1 run_command completed '{"CommandLine":"make test"}' ',"rawOutput":{"output":"Duration: 3s\nCommand exited with code 0.\n\nCommand output:\n1 passed\n","exit_code":0}'
        says step-3 "All good"
        ends 5 end_turn
        hear"#,
        &[Approval::Once],
    );
    let (live, mut events) = unbounded_channel();
    let task = stage.task(DelegateAccess::Ask);
    let run = stage
        .agent
        .run(task, LiveSink::new(live), stage.cancel.clone());
    let watch = async {
        let mut seen = Vec::new();
        while let Some(event) = events.recv().await {
            let begins = matches!(event, LiveEvent::ToolStart { .. });
            seen.push(event);
            if begins {
                std::fs::write(stage.agent.program.with_extension("seen"), "").unwrap();
            }
        }
        seen
    };
    let both = async { tokio::join!(run, watch) };
    let (result, events) = tokio::time::timeout(LIMIT, both).await.expect("it hangs");
    let result = result.unwrap();
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(result.summary, "All good");
    assert_eq!(result.session_ref.as_deref(), Some("talk-1"));
    // It ended by itself when we had nothing more to say.
    assert_eq!(result.exit_code, Some(0));
    let shown: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            LiveEvent::Text { text } => Some(text.clone()),
            LiveEvent::ToolStart { call } => Some(format!("{} {}", call.name, call.arguments)),
            LiveEvent::ToolEnd { result } => Some(result.content.clone()),
            LiveEvent::Notice { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    let expected = [
        "Look",
        "ing",
        r#"bash {"command":"make test"}"#,
        "1 passed\n",
        "\n\nAll good",
    ];
    assert_eq!(shown, expected);
}

#[tokio::test]
async fn it_runs_with_settings_of_its_own_that_are_gone_afterwards() {
    let script = r#"
        printf '%s\0' "$@" > "$0.args"
        cat "$(dirname "$0")/home/.gemini/antigravity-cli/$3/settings.json" > "$0.settings"
        says step-1 done; ends 5 end_turn; hear"#;
    let stage = working(script, &[]);
    let mut task = stage.task(DelegateAccess::Ask);
    task.tools = Some(offered(0, false));
    task.model = Some("m:high".into());
    let script = std::fs::read_to_string(&stage.agent.program).unwrap();
    let one_more = script.replace(
        "hear; done_with 4 '{}'",
        "hear; done_with 4 '{}'; hear; done_with 5 '{}'",
    );
    let stage = Stage::of("agy", &one_more.replace("ends 5", "ends 6"), &[]);
    task.workdir = stage.dir.path().into();
    task.consent = Some(consent(stage.dir.path(), DelegateAccess::Ask, &user(&[])));
    let (result, _) = stage.try_run(task).await;
    assert_eq!(result.unwrap().status, DelegateStatus::Completed);

    let read = |name| std::fs::read_to_string(stage.agent.program.with_extension(name)).unwrap();
    let settings: Value = serde_json::from_str(&read("settings")).unwrap();
    assert_eq!(settings["toolPermission"], "request-review");
    let args = read("args");
    let args: Vec<&str> = args.trim_end_matches('\0').split('\0').collect();
    let [acp, "--cli_dir_name", folder, "--add-dir", rules] = args[..] else {
        panic!("{args:?}");
    };
    assert_eq!(acp, "acp");
    assert!(folder.starts_with("varuna-") && rules.contains(folder));
    let data = stage.dir.path().join("home/.gemini/antigravity-cli");
    assert_eq!(std::fs::read_dir(data).unwrap().count(), 0);

    let [open] = &stage.requests("session/new")[..] else {
        panic!("{:?}", stage.heard());
    };
    let server = &open["params"]["mcpServers"][0];
    // Nobody else can offer tools under this name.
    assert_eq!(server["name"], folder);
    assert_eq!(server["command"], json!(offered(0, false).command));
    let mode = &stage.requests("session/set_mode")[0]["params"]["modeId"];
    assert_eq!(mode, "default");
    let options = stage.requests("session/set_config_option");
    let options: Vec<[&Value; 2]> = options
        .iter()
        .map(|o| [&o["params"]["configId"], &o["params"]["value"]])
        .collect();
    assert_eq!(options, [["model", "m"], ["thought_level", "high"]]);
    assert!(stage.heard().iter().all(|line| line["jsonrpc"] == "2.0"));
}

#[tokio::test]
async fn a_question_is_answered_once_or_with_a_no() {
    let script = r#"
        runs a1 "make a"; hear
        runs a2 "make a"; hear
        runs a3 "make b"; hear
        ends 5 end_turn
        hear
        says step-9 done; ends 6 end_turn; hear"#;
    let answers = [
        Approval::Session("bash(make a)".into()),
        // Not asked about the second time.
        Approval::Deny("The user said no.".into()),
    ];
    let stage = working(script, &answers);
    let (result, _) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(stage.asked().len(), 2);
    let answers = ["a1", "a2", "a3"].map(|id| stage.answer(id).unwrap()["result"].clone());
    assert_eq!(answers, [allowed(), allowed(), denied()]);
}

#[tokio::test]
async fn a_no_ends_its_turn_so_it_is_told_why_and_goes_on() {
    let script = r#"
        runs a1 "npm install"; hear
        call calla1 run_command failed '{"CommandLine":"npm install"}' ',"rawOutput":"permission check failed for command: do not circumvent"'
        says step-3 "I stop"
        ends 5 end_turn
        hear
        says step-5 "I use make"; ends 6 end_turn; hear"#;
    let no = Approval::Deny("The user said no: use make".into());
    let stage = working(script, &[no]);
    let (result, events) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(result.summary, "I use make");
    let [_, reason] = &prompts(&stage)[..] else {
        panic!("{:?}", prompts(&stage));
    };
    assert!(reason.starts_with("`npm install` was not allowed. The user said no: use make\n"));
    assert_eq!(ends(&events), [("calla1", Outcome::Denied)]);
    assert!(notices(&events).join("\n").contains("npm install"));
    // Both prompts are paid.
    let usage = result.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.cache_read_tokens), (14, 6));
}

#[tokio::test]
async fn one_that_only_tries_what_is_not_allowed_is_stopped_at_some_time() {
    let script = r#"
        while :; do
            n=$(number)
            runs "a$n" "npm install"; hear
            ends "$n" end_turn; hear
        done"#;
    let stage = working(script, &[]);
    let mut task = stage.task(DelegateAccess::Ask);
    task.consent = None;
    let (result, _) = stage.try_run(task).await;
    let result = result.unwrap();
    assert_eq!(result.status, DelegateStatus::Failed);
    assert!(
        result.summary.contains("not allowed, and was stopped"),
        "{result:?}"
    );
    assert_eq!(prompts(&stage).len(), 1 + MAX_REASONS);
}

#[tokio::test]
async fn a_message_reaches_it_in_the_middle_of_its_work() {
    // It answers the older prompt as soon as it has the newer one, and works on.
    let script = r#"
        call c1 run_command in_progress '{"CommandLine":"old"}'
        hear
        until [ -e "$0.checked" ]; do sleep 0.01; done
        done_with 5 '{"stopReason":"end_turn"}'
        call c2 run_command in_progress '{"CommandLine":"new"}'
        hear; ends 6 end_turn
        says step-8 "both done"; ends 7 end_turn; hear"#;
    let stage = working(script, &[]);
    let Talk {
        pending,
        mut read,
        task,
        _reader,
    } = Talk::with(&stage, &["use b.txt", "and be quick"]);
    let (live, mut events) = unbounded_channel();
    let mut run = stage
        .agent
        .run(task, LiveSink::new(live), stage.cancel.clone());
    let begins = |event: &LiveEvent, call: &str| matches!(event, LiveEvent::ToolStart { call: c } if c.id == call);

    // Sent, and not accepted yet.
    let sent = async {
        while prompts(&stage).len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = &mut run => panic!("it ended too early"),
        () = sent => {}
    }
    assert_eq!(all(&mut read), [""; 0]);
    assert_eq!(pending.all().len(), 2);
    std::fs::write(stage.agent.program.with_extension("checked"), "").unwrap();

    // It is recorded before anything that comes of it.
    let first = tokio::select! {
        biased;
        Some(message) = read.recv() => message,
        _ = &mut run => panic!("it ended too early"),
    };
    assert_eq!(first, "use b.txt");
    let early = std::iter::from_fn(|| events.try_recv().ok()).any(|event| begins(&event, "c2"));
    assert!(!early, "its work was on screen before the message");
    let result = tokio::time::timeout(LIMIT, run).await.unwrap().unwrap();
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(result.summary, "both done");
    assert_eq!(all(&mut read), ["and be quick"]);
    assert!(pending.is_empty());
    assert_eq!(prompts(&stage)[1..], ["use b.txt", "and be quick"]);
}

#[tokio::test]
async fn a_message_waits_while_a_question_is_open() {
    let script = r#"
        runs a1 "make a"
        hear
        ends 5 end_turn
        hear; says step-4 done; ends 6 end_turn; hear"#;
    let stage = working(script, &[]);
    let mut talk = Talk::with(&stage, &[]);
    let answer = async {
        stage.user.was_asked.notified().await;
        // agy would refuse it now.
        talk.pending.add("later", When::NextStep);
        tokio::task::yield_now().await;
        stage.cancel.cancel();
    };
    let ((result, _), ()) = tokio::join!(stage.try_run(talk.task), answer);
    assert_eq!(result.unwrap().status, DelegateStatus::Cancelled);
    assert_eq!(prompts(&stage).len(), 1);
    assert_eq!(all(&mut talk.read), [""; 0]);
    assert_eq!(talk.pending.take_back().as_deref(), Some("later"));
}

#[tokio::test]
async fn a_message_that_agy_did_not_take_is_the_users() {
    let ways = [
        // agy refuses it, dies, or does not listen when the user stops it.
        (
            r#"tell "\"id\":$(number),\"error\":{\"code\":-32603,\"message\":\"Can't add this prompt\"}"; says step-2 done; ends 5 end_turn; hear"#,
            DelegateStatus::Completed,
        ),
        ("exit 3", DelegateStatus::Failed),
        (": > \"$0.stop\"; hear; hear", DelegateStatus::Cancelled),
    ];
    for (end, status) in ways {
        let stage = working(&format!("hear\n{end}"), &[]);
        let mut talk = Talk::with(&stage, &["one"]);
        let stop = async {
            if status == DelegateStatus::Cancelled {
                stage.signalled("stop").await;
                stage.cancel.cancel();
            }
        };
        let ((result, _), ()) = tokio::join!(stage.try_run(talk.task), stop);
        assert_eq!(result.unwrap().status, status, "{end}");
        assert_eq!(all(&mut talk.read), [""; 0], "{end}");
        assert_eq!(talk.pending.take_back().as_deref(), Some("one"), "{end}");
    }
}

#[tokio::test]
async fn a_message_that_came_just_before_a_stop_is_in_its_conversation() {
    let script = r#"
        hear; : > "$0.stop"; hear
        done_with 5 '{"stopReason":"end_turn"}'
        done_with 6 '{"stopReason":"cancelled"}'
        hear"#;
    let stage = working(script, &[]);
    let mut talk = Talk::with(&stage, &["one"]);
    let stop = async {
        stage.signalled("stop").await;
        stage.cancel.cancel();
    };
    let ((result, _), ()) = tokio::join!(stage.try_run(talk.task), stop);
    assert_eq!(result.unwrap().status, DelegateStatus::Cancelled);
    assert_eq!(all(&mut talk.read), ["one"]);
    assert!(talk.pending.is_empty());
}

#[tokio::test]
async fn a_stop_during_a_question_takes_it_back_and_keeps_the_conversation() {
    let script = r#"
        call calla1 run_command in_progress '{"CommandLine":"make"}'
        runs a1 make
        hear; hear
        runs a2 "make more"
        hear
        call calla1 run_command failed '{"CommandLine":"make"}' ',"rawOutput":{"output":"Command was terminated by signal or canceled.\n\nNo output from the command.","exit_code":-1}'
        ends 5 cancelled
        hear"#;
    let stage = working(script, &[]);
    let stop = async {
        stage.user.was_asked.notified().await;
        stage.cancel.cancel();
    };
    let ((result, events), ()) = tokio::join!(stage.run(), stop);
    assert_eq!(result.status, DelegateStatus::Cancelled);
    assert_eq!(result.session_ref.as_deref(), Some("talk-1"));
    for id in ["a1", "a2"] {
        let answer = stage.answer(id).unwrap();
        assert_eq!(
            answer["result"],
            json!({"outcome": {"outcome": "cancelled"}})
        );
    }
    let [cancel] = &stage.requests("session/cancel")[..] else {
        panic!("{:?}", stage.heard());
    };
    assert_eq!(cancel["params"], json!({"sessionId": "talk-1"}));
    assert!(cancel["id"].is_null(), "it is no request");
    assert_eq!(ends(&events), [("calla1", Outcome::Interrupted)]);
    assert_eq!(stage.asked().len(), 1);
}

#[tokio::test]
async fn one_that_ignores_a_stop_and_the_end_of_its_input_is_ended() {
    let script = r#"
        tell '"id":"x","method":"test/unknown","params":{}'; hear
        : > "$0.stop"
        trap '' TERM
        while :; do sleep 0.05; done"#;
    let stage = working(script, &[]);
    let stop = async {
        stage.signalled("stop").await;
        stage.cancel.cancel();
    };
    let ((result, _), ()) = tokio::join!(stage.run(), stop);
    assert_eq!(result.status, DelegateStatus::Cancelled);
    let data = stage.dir.path().join("home/.gemini/antigravity-cli");
    assert_eq!(std::fs::read_dir(data).unwrap().count(), 0);
}

#[tokio::test]
async fn one_that_dies_in_the_middle_is_a_failure_and_its_question_is_gone() {
    let script = r#"
        call calla1 run_command in_progress '{"CommandLine":"make"}'
        runs a1 make
        until [ -e "$0.asked" ]; do sleep 0.05; done
        echo "out of memory" >&2
        exit 3"#;
    let stage = working(script, &[]);
    let die = async {
        stage.user.was_asked.notified().await;
        std::fs::write(stage.agent.program.with_extension("asked"), "").unwrap();
    };
    let ((result, events), ()) = tokio::join!(stage.run(), die);
    assert_eq!(result.status, DelegateStatus::Failed);
    assert!(result.summary.contains("out of memory"), "{result:?}");
    assert_eq!(ends(&events), [("calla1", Outcome::Interrupted)]);
}

#[tokio::test]
async fn what_nobody_knows_or_can_show_is_refused_and_said() {
    let script = r#"
        tell '"id":"b1","method":"session/teleport","params":{"sessionId":"talk-1"}'; hear
        tell '"id":"b2","method":"elicitation/create","params":{"sessionId":"talk-1","mode":"url","url":"https://a.example"}'; hear
        asks b3 c3 write_file '{"Path":"a.txt"}'; hear
        ends 5 end_turn
        hear; says step-1 done; ends 6 end_turn; hear"#;
    let stage = working(script, &[Approval::Once]);
    let (result, events) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(stage.answer("b1").unwrap()["error"]["code"], -32601);
    assert_eq!(
        stage.answer("b2").unwrap()["result"],
        json!({"action": "decline"})
    );
    assert_eq!(stage.answer("b3").unwrap()["result"], denied());
    assert!(stage.asked().is_empty());
    let notices = notices(&events).join("\n");
    for told in ["session/teleport", "cannot be shown here", "its Content"] {
        assert!(notices.contains(told), "{told}: {notices}");
    }
}

#[tokio::test]
async fn a_question_about_a_call_that_is_over_gets_no_late_answer() {
    let script = r#"
        runs a1 make
        until [ -e "$0.asked" ]; do sleep 0.05; done
        call calla1 run_command failed '{"CommandLine":"make"}'
        runs a2 "make more"; hear
        says step-1 done; ends 5 end_turn; hear"#;
    let stage = working(script, &[]);
    let answer = async {
        stage.user.was_asked.notified().await;
        // The first question stays open for ever, and the second one can only come when it is gone.
        let mut answers = stage.user.answers.lock().unwrap();
        answers.push_back(Approval::Once);
        drop(answers);
        std::fs::write(stage.agent.program.with_extension("asked"), "").unwrap();
    };
    let ((result, _), ()) = tokio::join!(stage.run(), answer);
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert_eq!(stage.answer("a1"), None);
    assert_eq!(stage.answer("a2").unwrap()["result"], allowed());
}

#[tokio::test]
async fn without_anybody_to_ask_the_rules_answer_alone() {
    let script = r#"
        asks a1 c1 write_file '{"Path":"new.txt","Content":"x"}'; hear
        asks a2 c2 read_file '{"Path":"new.txt"}'; hear
        runs a3 "cargo test"; hear
        runs a4 "npm install"; hear
        asks a5 c5 read_file '{"Path":"secret.txt"}'; hear
        ends 5 end_turn
        hear; says step-1 done; ends 6 end_turn; hear"#;
    let ways = [
        (DelegateAccess::ReadOnly, [false, true, false, false, false]),
        (
            DelegateAccess::WorkspaceWrite,
            [true, true, true, false, false],
        ),
    ];
    for (access, expected) in ways {
        let stage = working(script, &[]);
        let mut task = stage.task(access);
        task.consent = None;
        task.deny = vec!["read(secret.txt)".into()];
        let (result, events) = stage.try_run(task).await;
        assert_eq!(result.unwrap().status, DelegateStatus::Completed);
        let answers = ["a1", "a2", "a3", "a4", "a5"];
        let answers = answers.map(|id| stage.answer(id).unwrap()["result"] == allowed());
        assert_eq!(answers, expected, "{access:?}: {:?}", notices(&events));
    }
}

#[tokio::test]
async fn what_stops_it_before_the_start_is_said_as_what_it_is() {
    let refuses = |code: i64, why: &str| {
        let answer = format!(r#""id":2,"error":{{"code":{code},"message":"{why}"}}"#);
        Stage::of("agy", &format!("{OPENS}hear; tell '{answer}'; hear"), &[])
    };
    let (result, _) = refuses(-32603, "no such folder").run().await;
    let why = result.reason();
    assert!(why.contains("no such folder") && why.contains("Nothing was started"));

    // The engine tells everything again to one that has lost the conversation, and to no other.
    for (code, why, lost) in [
        (-32603, "Failed to read session talk-0; retry", true),
        (-32002, "Session not found: talk-0", true),
        (-32603, "no such folder", false),
    ] {
        let stage = refuses(code, why);
        let mut task = stage.task(DelegateAccess::Ask);
        task.resume = Some("talk-0".into());
        let result = stage.try_run(task).await.0.unwrap();
        let found = (result.status, result.lost);
        assert_eq!(found, (DelegateStatus::Failed, lost), "{why}");
        let [resume] = &stage.requests("session/resume")[..] else {
            panic!("{:?}", stage.heard());
        };
        assert_eq!(resume["params"]["sessionId"], "talk-0");
        assert!(prompts(&stage).is_empty());
    }

    let stage = refuses(-32000, "Authentication required");
    let error = stage.try_run(stage.task(DelegateAccess::Ask)).await.0;
    let error = error.unwrap_err();
    assert!(matches!(&error, crate::Error::Credential(why) if why.contains("agy login")));

    let unknown = STARTS.replace(
        "done_with 4 '{}'",
        r#"tell '"id":4,"error":{"code":-32602,"message":"Unknown model ID: m"}'"#,
    );
    let stage = Stage::of("agy", &format!("{OPENS}{unknown}"), &[]);
    let (result, _) = stage.run().await;
    assert!(
        result.reason().contains("Unknown model ID: m"),
        "{result:?}"
    );
    assert!(prompts(&stage).is_empty());

    // Its own settings are broken, so the user's rules for agy would not hold.
    let stage = working("", &[]);
    let data = stage.dir.path().join("home/.gemini/antigravity-cli");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("settings.json"), "{\"permissions\":").unwrap();
    let error = stage.try_run(stage.task(DelegateAccess::Ask)).await.0;
    assert!(error.unwrap_err().to_string().contains("Correct it first"));
    // Only the greeting that looks at the version.
    assert_eq!(stage.heard().len(), 1);
}

#[tokio::test]
async fn a_failure_of_its_provider_is_no_answer() {
    let says = |code: u16| {
        format!(
            r#"says step-1 "\\n⚠ agent executor error: generating and executing: Error {code}, Message: too much\\n"
            done_with 5 '{{"stopReason":"end_turn"}}'; hear"#
        )
    };
    let (result, events) = working(&says(429), &[]).run().await;
    assert_eq!(result.status, DelegateStatus::Failed);
    assert!(
        result.summary.contains("Error 429, Message: too much"),
        "{result:?}"
    );
    assert!(!events.iter().any(|e| matches!(e, LiveEvent::Text { .. })));

    let stage = working(&says(401), &[]);
    let error = stage.try_run(stage.task(DelegateAccess::Ask)).await.0;
    assert!(matches!(error, Err(crate::Error::Credential(_))));

    for (reason, told) in [
        ("max_tokens", "too long"),
        ("cancelled", "without finishing it (cancelled)"),
        ("something_new", "something_new"),
    ] {
        let script = format!("says step-1 half; ends 5 {reason}; hear");
        let (result, _) = working(&script, &[]).run().await;
        assert_eq!(result.status, DelegateStatus::Failed, "{reason}");
        assert!(result.summary.contains(told), "{result:?}");
    }
}

#[tokio::test]
async fn a_version_without_a_conversation_works_the_old_way_and_says_so() {
    let output = include_str!("../fixtures/agy.jsonl");
    // Such a one takes the word for a task, or for the wish to see its help.
    let script = format!(
        "[ \"$1\" = acp ] && {{ echo 'Usage of agy'; exit 0; }}\nprintf '%s\\0' \"$@\" > \"$0.args\"\ncat <<'END'\n{output}\nEND"
    );
    let stage = Stage::of("agy", &script, &[]);
    assert_eq!(stage.agent.asks().await, Asks::No);
    assert!(!stage.agent.takes_messages());
    // It gets its prompt as an argument, and the `.cmd` file that stands in for it takes no line ends.
    if cfg!(windows) {
        return;
    }
    let (result, events) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    let notices = notices(&events).join("\n");
    assert!(notices.contains("cannot ask before it acts") && notices.contains("agy update"));
    // Nobody hears its questions, so what the user wanted to be asked about does not happen.
    let args = std::fs::read_to_string(stage.agent.program.with_extension("args")).unwrap();
    assert!(args.contains("--mode\0plan"), "{args}");
}

#[tokio::test]
async fn only_one_that_converses_takes_messages_and_long_prompts() {
    let stage = working("says step-1 done; ends 5 end_turn; hear", &[]);
    assert!(!stage.agent.takes_messages(), "nobody has asked it yet");
    let limit = stage.agent.prompt_limit();
    assert_eq!(stage.agent.asks().await, Asks::Itself);
    assert!(stage.agent.takes_messages());
    assert!(stage.agent.prompt_limit() > limit);
    let mut task = stage.task(DelegateAccess::Ask);
    task.objective = "long ".repeat(limit);
    let result = stage.try_run(task).await.0.unwrap();
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    assert!(prompts(&stage)[0].len() > limit);
}

#[tokio::test]
async fn answers_go_back_in_the_form_that_was_asked_for() {
    let form = |properties: &str| {
        format!(
            r#"tell '"id":"f","method":"elicitation/create","params":{{"sessionId":"talk-1","mode":"form","message":"The agent has a question.","requestedSchema":{{"type":"object","properties":{properties}}}}}'; hear; says step-1 done; ends 5 end_turn; hear"#
        )
    };
    let colours = r#""oneOf":[{"const":"1","title":"red"},{"const":"2","title":"blue"}]"#;
    let one = format!(
        r#"{{"q1":{{"type":"string","title":"Which?",{colours}}},"q1_other":{{"type":"string","title":"Other"}}}}"#
    );
    let several = format!(r#"{{"q1":{{"type":"array","title":"Which?","items":{{{colours}}}}}}}"#);
    for (properties, said, content) in [
        (&one, "blue", json!({"q1": "2"})),
        (&one, "a dark green", json!({"q1_other": "a dark green"})),
        (&several, "red, blue", json!({"q1": ["1", "2"]})),
    ] {
        let mut stage = working(&form(properties), &[]);
        stage.user = std::sync::Arc::new(crate::backends::agent::stage::User {
            words: Some(said),
            ..Default::default()
        });
        let (result, _) = stage.run().await;
        assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
        let answer = &stage.answer("f").unwrap()["result"];
        assert_eq!(answer["action"], "accept", "{said}");
        assert_eq!(answer["content"], content, "{said}");
    }
    // Nobody answers, and the turn goes on.
    let stage = working(&form(&one), &[]);
    let (result, _) = stage.run().await;
    assert_eq!(result.status, DelegateStatus::Completed, "{result:?}");
    let answer = &stage.answer("f").unwrap()["result"];
    assert_eq!(*answer, json!({"action": "decline"}));
}

/// A home, a project and the folder of a run.
struct Place {
    dir: tempfile::TempDir,
    folder: Folder,
    consent: crate::permissions::Consent,
}

impl Place {
    fn new(access: DelegateAccess, deny: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let folder = Folder::new(&dir.path().join("home"), access).unwrap();
        let mut consent = consent(&project, access, &user(&[]));
        consent.policy.rules.deny = deny.iter().map(|rule| (*rule).into()).collect();
        Self {
            dir,
            folder,
            consent,
        }
    }

    fn scene(&self) -> Scene<'_> {
        Scene {
            consent: &self.consent,
            folder: &self.folder,
            conversation: "talk-1".into(),
        }
    }

    fn read(&self, name: &str, input: &Value) -> crate::Result<question::Act> {
        let call = json!({"toolCallId": "c", "name": name, "args": input, "rawInput": input});
        ask::act(&call, Value::Null, &self.scene())
    }

    fn decide(&self, name: &str, input: Value) -> Decision {
        let act = self.read(name, &input).unwrap();
        self.scene().decide(&act)
    }

    /// One of agy's own files in this home.
    fn own(&self, file: &str) -> String {
        let data = self.dir.path().join("home/.gemini/antigravity-cli");
        data.join(file).display().to_string()
    }
}

#[test]
fn every_question_shows_all_that_would_happen() {
    let place = Place::new(DelegateAccess::Ask, &[]);
    let shown = |name: &str, input: Value| {
        let act = place.read(name, &input).unwrap();
        let is_bound = !act.subjects.contains(&Subject::External(NO_RULE.into()));
        let call = act.call;
        (
            format!("{} {}{}", call.name, call.arguments, act.more),
            is_bound,
        )
    };
    let command = json!({"CommandLine": "make", "toolSummary": "Build it", "IsDaemon": true});
    for (name, input, expected, is_bound) in [
        (
            "run_command",
            command,
            r#"bash {"command":"make"}, and go on while it runs. It says: Build it"#,
            true,
        ),
        (
            "run_command",
            json!({"CommandLine": "make", "Sandbox": false}),
            r#"bash {"command":"make"}, with Sandbox: false"#,
            false,
        ),
        (
            "write_file",
            json!({"Path": "a.txt", "Content": "x", "Overwrite": true}),
            r#"write {"path":"a.txt","content":"x"}"#,
            true,
        ),
        (
            "write_file",
            json!({"Path": "a.txt", "Content": "x", "Append": true}),
            r#"edit {"path":"a.txt","old":"","new":"x"}, at its end"#,
            true,
        ),
        (
            "edit_file",
            json!({"Path": "a.txt", "Target": "a", "Replacement": "b"}),
            r#"edit {"path":"a.txt","old":"a","new":"b","replace_all":true}"#,
            true,
        ),
        (
            "edit_file",
            json!({"Path": "a.txt", "Edits": [{"Target": "a", "Replacement": "b"}, {"Target": "c", "Replacement": "d", "Mode": "new"}]}),
            r#"edit {"path":"a.txt","old":"a\n...\nc","new":"b\n...\nd","replace_all":true}, with Mode: "new""#,
            false,
        ),
        (
            "search_web",
            json!({"query": "rust", "domain": "docs.rs"}),
            r#"web_search {"query":"rust","domain":"docs.rs"}"#,
            true,
        ),
        (
            "call_mcp_tool",
            json!({"ServerName": "varuna", "ToolName": "poke", "Arguments": {"a": 1}}),
            r#"mcp__varuna__poke {"a":1}"#,
            true,
        ),
        (
            "manage_task",
            json!({"Action": "send_input", "TaskId": "t", "Input": "rm -r x"}),
            r#"agy_input {"input":"rm -r x","task":"t"}"#,
            false,
        ),
        (
            "run_workflow",
            json!({"Script": "import os"}),
            r#"run_workflow {"Script":"import os"}"#,
            false,
        ),
        (
            "swarm",
            json!({"action": "add", "brief": "all of it"}),
            r#"swarm {"action":"add","brief":"all of it"}"#,
            false,
        ),
        (
            "read_url_of_tomorrow",
            json!({"Url": "https://a.example"}),
            r#"fetch {"Url":"https://a.example"}"#,
            false,
        ),
    ] {
        assert_eq!(shown(name, input), (expected.into(), is_bound), "{name}");
    }
}

#[test]
fn what_is_not_clear_is_no_question() {
    let place = Place::new(DelegateAccess::Ask, &[]);
    for (name, input) in [
        ("run_command", json!({"command": "make"})),
        ("write_file", json!({"Path": "a.txt"})),
        ("edit_file", json!({"Path": "a.txt", "Target": "a"})),
        (
            "edit_file",
            json!({"Path": "a.txt", "Target": "a", "Replacement": "b", "Edits": []}),
        ),
        ("call_mcp_tool", json!({"ToolName": "poke"})),
        // Nobody may write there, whatever is answered.
        (
            "write_file",
            json!({"Path": "../outside.txt", "Content": "x"}),
        ),
    ] {
        assert!(place.read(name, &input).is_err(), "{name} {input}");
    }
    let call = json!({"name": "run_command", "args": {"CommandLine": "ls"}, "rawInput": {"CommandLine": "rm -r ."}});
    assert!(ask::act(&call, Value::Null, &place.scene()).is_err());
}

#[test]
fn its_calls_go_by_the_same_rules_as_ours() {
    let asked = |decision: Decision| matches!(decision, Decision::Ask(_));
    let refused = |decision: Decision| matches!(decision, Decision::Deny(_));
    let write = || json!({"Path": "a.txt", "Content": "x"});
    let command = || json!({"CommandLine": "npm install"});

    let plan = Place::new(DelegateAccess::ReadOnly, &[]);
    assert!(refused(plan.decide("write_file", write())));
    assert!(refused(plan.decide("run_command", command())));
    for unknown in ["run_workflow", "teleport"] {
        assert!(refused(plan.decide(unknown, json!({"Script": "x"}))));
    }
    assert_eq!(
        plan.decide("read_file", json!({"Path": "a.txt"})),
        Decision::Allow
    );

    let ask = Place::new(DelegateAccess::Ask, &[]);
    assert!(asked(ask.decide("write_file", write())));
    assert!(asked(ask.decide("run_command", command())));
    assert!(asked(
        ask.decide("read_file", json!({"Path": "/etc/hosts"}))
    ));
    let branch = json!({"TypeName": "self", "Role": "r", "Prompt": "p", "Workspace": "branch"});
    assert!(asked(ask.decide("invoke_subagent", branch)));

    let edits = Place::new(DelegateAccess::WorkspaceWrite, &[]);
    assert_eq!(edits.decide("write_file", write()), Decision::Allow);
    assert!(asked(edits.decide("run_command", command())));

    let deny = [
        "read(.env)",
        "bash(npm *)",
        "mcp__theirs__*",
        "fetch(https://bad.example/*)",
    ];
    let ruled = Place::new(DelegateAccess::WorkspaceWrite, &deny);
    assert!(refused(ruled.decide("run_command", command())));
    assert!(refused(ruled.decide("read_file", json!({"Path": ".env"}))));
    let theirs = json!({"ServerName": "theirs", "ToolName": "poke", "Arguments": {}});
    assert!(refused(ruled.decide("call_mcp_tool", theirs)));
    // Tools that this Varuna does not know hide nothing from a rule.
    assert!(refused(
        ruled.decide("open_file", json!({"AbsolutePath": ".env"}))
    ));
    let bad = json!({"Url": "https://bad.example/x"});
    assert!(refused(ruled.decide("open_page", bad)));
}

#[test]
fn what_agy_does_for_itself_is_no_question_unless_a_rule_is_against_it() {
    let place = Place::new(DelegateAccess::Ask, &[]);
    let ours = place.folder.name();
    let step = json!({"steps": [{"title": "one", "status": "in_progress"}]});
    let note = json!({"Path": place.own("brain/talk-1/plan.md"), "Content": "x"});
    for (name, input) in [
        ("update_steps", step.clone()),
        (
            "invoke_subagent",
            json!({"TypeName": "self", "Role": "r", "Prompt": "p"}),
        ),
        ("manage_task", json!({"Action": "status", "TaskId": "t"})),
        (
            "schedule",
            json!({"Prompt": "look again", "DurationSeconds": 5}),
        ),
        ("write_file", note.clone()),
        (
            "read_file",
            json!({"Path": place.own("builtin/skills/a.md")}),
        ),
        (
            "call_mcp_tool",
            json!({"ServerName": ours, "ToolName": "agent", "Arguments": {}}),
        ),
    ] {
        assert_eq!(place.decide(name, input), Decision::Allow, "{name}");
    }
    // One that only looks like ours, the notes of another conversation, and agy's own settings.
    for (name, input) in [
        (
            "call_mcp_tool",
            json!({"ServerName": "varuna", "ToolName": "agent", "Arguments": {}}),
        ),
        (
            "read_file",
            json!({"Path": place.own("brain/talk-2/plan.md")}),
        ),
        ("read_file", json!({"Path": place.own("settings.json")})),
    ] {
        assert!(
            matches!(place.decide(name, input), Decision::Ask(_)),
            "{name}"
        );
    }
    let act = place.read("update_steps", &step).unwrap();
    let todos = json!({"todos": [{"text": "one", "status": "in_progress"}]});
    assert_eq!(
        (act.call.name.as_str(), act.call.arguments),
        ("todo", todos)
    );

    let ruled = Place::new(DelegateAccess::Ask, &["invoke_subagent"]);
    let helper = json!({"TypeName": "self", "Role": "r", "Prompt": "p"});
    assert!(matches!(
        ruled.decide("invoke_subagent", helper),
        Decision::Deny(_)
    ));
    let plan = Place::new(DelegateAccess::ReadOnly, &[]);
    let note = json!({"Path": plan.own("brain/talk-1/plan.md"), "Content": "x"});
    // Not even there, so that a plan writes nothing at all.
    assert!(plan.read("write_file", &note).is_err());
}

/// What the real agy 1.6.4 said in one turn.
fn replay(place: &Place, recording: &str) -> (Parsed, Vec<LiveEvent>) {
    let (live, mut events) = unbounded_channel();
    let live = LiveSink::new(live);
    let scene = place.scene();
    let mut news = News::new("talk-1", &live);
    for line in recording.lines() {
        let line: Value = serde_json::from_str(line).unwrap();
        let params = &line["params"];
        match line["method"].as_str() {
            Some("session/update") => news.hear(&params["update"], &scene),
            Some(_) => news.asks(params["toolCall"]["toolCallId"].as_str().unwrap()),
            None => {
                news.pay(&line["result"]);
                if let Some(reason) = line["result"]["stopReason"].as_str() {
                    news.end(reason);
                }
            }
        }
    }
    (news.finish(), all(&mut events))
}

#[test]
fn a_recorded_turn_becomes_cards_with_their_changes() {
    let recording = include_str!("../fixtures/acp/files.jsonl");
    let place = Place::new(DelegateAccess::Ask, &[]);
    let root = slashed(place.consent.workspace.root());
    let (parsed, events) = replay(&place, &recording.replace("/work", &root));
    assert_eq!(parsed.summary, "all done");
    assert_eq!(parsed.error, None);
    assert!(parsed.finished);
    let cards: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            LiveEvent::ToolStart { call } => {
                Some(format!("{} {}", call.name, call.arguments["path"]))
            }
            _ => None,
        })
        .collect();
    let expected = [
        r#"read "a.txt""#,
        r#"read ".env""#,
        r#"edit "a.txt""#,
        r#"edit "a.txt""#,
        r#"write "b.txt""#,
        r#"write "b.txt""#,
        "web_search null",
    ];
    assert_eq!(cards, expected);
    let outcomes: Vec<Outcome> = ends(&events).iter().map(|(_, outcome)| *outcome).collect();
    let mut expected = [Outcome::Success; 7];
    // The user's own settings for agy are against it.
    expected[1] = Outcome::Denied;
    assert_eq!(outcomes, expected);
    let diffs: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            LiveEvent::ToolEnd { result } => result.diff.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(
        diffs[0],
        "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n-one\n-two\n+1\n+2\n"
    );
    assert_eq!(diffs.len(), 4);
    assert!(diffs[2].ends_with("+new\n"));
    assert_eq!(notices(&events), [""; 0]);
    // As agy itself has added it up.
    let usage = parsed.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.cache_read_tokens), (5600, 2400));
    let room = events.iter().rev().find_map(|event| match event {
        LiveEvent::Context { used, window } => Some((*used, *window)),
        _ => None,
    });
    assert_eq!(room, Some((1027, 1_048_576)));
}

#[test]
fn what_it_did_without_a_question_is_said_once() {
    let place = Place::new(DelegateAccess::Ask, &["search_web"]);
    let done = |id: &str, name: &str, input: Value| {
        let update = json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "name": name, "status": "completed", "args": input, "rawInput": input});
        json!({"method": "session/update", "params": {"update": update}}).to_string()
    };
    let recording = [
        done("a", "run_command", json!({"CommandLine": "make a"})),
        done("b", "run_command", json!({"CommandLine": "make b"})),
        done("c", "read_file", json!({"Path": "a.txt"})),
        done("d", "update_steps", json!({"steps": []})),
    ];
    let (_, events) = replay(&place, &recording.join("\n"));
    let expected = "agy did not ask before this, although it was told to: make a";
    assert_eq!(notices(&events), [expected]);
}

#[test]
fn tokens_are_counted_once_however_the_prompts_are_answered() {
    let running = |n: u64| {
        let turn = json!({"inputTokens": n});
        json!({"method": "session/update", "params": {"update": {"sessionUpdate": "usage_update", "used": 1, "size": 9, "_meta": {"antigravity": {"turnUsage": turn}}}}}).to_string()
    };
    let paid = |usage: Value| {
        json!({"id": 1, "result": {"stopReason": "end_turn", "usage": usage}}).to_string()
    };
    let place = Place::new(DelegateAccess::Ask, &[]);
    for (lines, total) in [
        // The older prompt has its own price.
        (
            vec![
                running(7),
                paid(json!({"inputTokens": 7})),
                running(5),
                paid(json!({"inputTokens": 5})),
            ],
            12,
        ),
        // It leaves it to the newer one.
        (
            vec![
                running(7),
                paid(Value::Null),
                running(12),
                paid(json!({"inputTokens": 12})),
            ],
            12,
        ),
        // It failed, and there is only what it said on the way.
        (vec![running(7), paid(Value::Null)], 7),
    ] {
        let (parsed, _) = replay(&place, &lines.join("\n"));
        assert_eq!(parsed.usage.unwrap().input_tokens, total);
    }
}
