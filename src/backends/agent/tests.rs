use std::time::Duration;

use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::protocol::{LiveEvent, OfferedTools, Outcome, Usage};

pub(super) fn task(dir: &Path, access: DelegateAccess) -> Delegation {
    Delegation {
        objective: "do it".into(),
        inputs: vec!["fact".into()],
        scope: vec!["src".into()],
        deny: Vec::new(),
        workdir: dir.into(),
        access,
        timeout: Duration::from_secs(20),
        model: Some("m".into()),
        resume: None,
        started: None,
        tools: None,
        consent: None,
        messages: None,
        enclosed: Vec::new(),
        has_seen: false,
    }
}

fn replay(id: &str, fixture: &str) -> (Parsed, Vec<LiveEvent>) {
    let cli = CLIS.iter().find(|c| c.id == id).unwrap();
    let (tx, mut rx) = unbounded_channel();
    let live = LiveSink::new(tx);
    let mut parsed = Parsed::default();
    for line in fixture.lines() {
        if let Ok(event) = serde_json::from_str(line) {
            (cli.parse)(&event, &mut parsed, &live);
        }
    }
    drop(live);
    (parsed, std::iter::from_fn(|| rx.try_recv().ok()).collect())
}

fn texts(events: &[LiveEvent]) -> String {
    events
        .iter()
        .filter_map(|e| {
            if let LiveEvent::Text { text } = e {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect()
}

fn tools(events: &[LiveEvent]) -> (Vec<String>, Vec<Outcome>) {
    let mut names = Vec::new();
    let mut outcomes = Vec::new();
    for event in events {
        match event {
            LiveEvent::ToolStart { call } => names.push(call.name.clone()),
            LiveEvent::ToolEnd { result } => outcomes.push(result.outcome),
            _ => {}
        }
    }
    (names, outcomes)
}

#[test]
fn parses_claude() {
    let (parsed, events) = replay("claude", include_str!("fixtures/claude.jsonl"));
    assert_eq!(parsed.summary, "ok");
    assert_eq!(parsed.session.as_deref(), Some("session-1"));
    assert!(parsed.error.is_none());
    assert_eq!(texts(&events), "ok");
    assert_eq!(
        tools(&events),
        (vec!["Read".into()], vec![Outcome::Success])
    );
    let usage = Usage {
        input_tokens: 2,
        output_tokens: 57,
        cache_read_tokens: 12391,
        cache_write_tokens: 61816,
    };
    assert_eq!(parsed.usage, Some(usage));
}

#[test]
fn claude_says_how_full_its_conversation_is() {
    let said = |parent: &str, tokens: u32| {
        format!(
            r#"{{"type":"assistant","parent_tool_use_id":{parent},"message":{{"model":"claude-x","usage":{{"input_tokens":2,"cache_read_input_tokens":{tokens}}}}}}}"#
        )
    };
    let end = r#"{"type":"result","result":"ok","modelUsage":{"claude-small":{"contextWindow":5},"claude-x[1m]":{"contextWindow":1000}}}"#;
    let lines = [said("null", 98), said("\"helper\"", 900), end.into()];
    let (_, events) = replay("claude", &lines.join("\n"));
    let found = events.iter().find_map(|event| match event {
        LiveEvent::Context { used, window } => Some((*used, *window)),
        _ => None,
    });
    assert_eq!(found, Some((100, 1000)));
}

#[test]
fn parses_codex() {
    let (parsed, events) = replay("codex", include_str!("fixtures/codex.jsonl"));
    assert_eq!(parsed.summary, "ok");
    assert_eq!(parsed.session.as_deref(), Some("thread-1"));
    assert!(parsed.error.is_none());
    assert_eq!(texts(&events), "ok\n\n");
    assert_eq!(
        tools(&events),
        (
            vec!["bash".into(), "edit".into()],
            vec![Outcome::Error, Outcome::Success]
        )
    );
    assert_eq!(parsed.usage.unwrap().input_tokens, 37432 - 18677);
}

#[test]
fn parses_agy() {
    let (parsed, events) = replay("agy", include_str!("fixtures/agy.jsonl"));
    assert_eq!(parsed.session.as_deref(), Some("conversation-1"));
    assert!(parsed.summary.starts_with("I have created"));
    assert!(parsed.error.is_none());
    assert_eq!(texts(&events), "I have created it.\n");
    assert_eq!(
        tools(&events),
        (vec!["write_file".into()], vec![Outcome::Success])
    );
    assert_eq!(parsed.usage.unwrap().cache_read_tokens, 11397);
}

/// What claude 2 and codex 0.179 wrote on a computer without a network.
const CLAUDE_WAITS: &str = r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"retry_delay_ms":605,"error_status":null,"error":"unknown","session_id":"s"}
{"type":"system","subtype":"api_retry","attempt":2,"max_retries":10,"retry_delay_ms":35222,"error_status":429,"error":"rate_limit","session_id":"s"}"#;
const CODEX_WAITS: &str = r#"{"type":"error","message":"Reconnecting... 2/5 (stream disconnected before completion: Network is unreachable (os error 101))"}
{"type":"error","message":"Reconnecting... waiting for network (Connection failed: error sending request)"}"#;

fn waits(events: &[LiveEvent]) -> Vec<(&str, u64, u32)> {
    let waits = events.iter().filter_map(|event| match event {
        LiveEvent::Waiting {
            reason,
            seconds,
            attempt,
        } => Some((reason.as_str(), *seconds, *attempt)),
        _ => None,
    });
    waits.collect()
}

#[test]
fn the_waiting_of_an_agent_is_shown() {
    let (_, events) = replay("claude", CLAUDE_WAITS);
    assert_eq!(
        waits(&events),
        [
            ("claude gets no answer from its service", 1, 1),
            ("claude was told: rate limit (HTTP 429)", 36, 2),
        ]
    );
    let (parsed, events) = replay("codex", CODEX_WAITS);
    assert_eq!(
        waits(&events),
        [
            (
                "codex: stream disconnected before completion: Network is unreachable (os error 101)",
                0,
                1
            ),
            ("codex: Connection failed: error sending request", 0, 2),
        ]
    );
    assert!(parsed.waits > 0);

    // It got through, so an error after that has nothing to do with the network.
    let said = r#"{"type":"item.completed","item":{"id":"1","type":"agent_message","text":"hi"}}"#;
    let (parsed, _) = replay("codex", &format!("{CODEX_WAITS}\n{said}"));
    assert_eq!(parsed.waits, 0);
    let said = r#"{"type":"assistant","message":{"content":[]}}"#;
    let (parsed, _) = replay("claude", &format!("{CLAUDE_WAITS}\n{said}"));
    assert_eq!(parsed.waits, 0);
}

#[tokio::test]
async fn an_agent_that_waited_in_vain_is_told_from_one_that_failed() {
    let gave_up = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"API Error: No internet route"}]},"is_api_error_message":true}
{"type":"result","is_error":true,"api_error":"connection_failed","result":"API Error: No internet route"}"#;
    let script = format!("cat <<'END'\n{CLAUDE_WAITS}\n{gave_up}\nEND\nexit 1");
    let (_dir, result) = run_fake(&script, |_| {}).await;
    let result = result.unwrap();
    assert_eq!(result.status, DelegateStatus::Unreachable);
    assert_eq!(result.reason(), "API Error: No internet route");
}

/// The `path` or `command` of every tool call, which is what the user gets to see.
fn shown(events: &[LiveEvent]) -> Vec<String> {
    let calls = events.iter().filter_map(|event| match event {
        LiveEvent::ToolStart { call } => Some(&call.arguments),
        _ => None,
    });
    calls
        .filter_map(|args| args["path"].as_str().or(args["command"].as_str()))
        .map(String::from)
        .collect()
}

#[test]
fn every_vendors_files_and_commands_have_the_same_names() {
    let (_, codex) = replay("codex", include_str!("fixtures/codex.jsonl"));
    assert_eq!(shown(&codex), ["ls", "a"]);
    let (_, agy) = replay("agy", include_str!("fixtures/agy.jsonl"));
    assert_eq!(shown(&agy), ["/work/plan.md"]);
}

#[tokio::test]
async fn all_that_an_agent_was_refused_is_one_plain_line() {
    let claude = r#"{"type":"result","is_error":false,"result":"done","permission_denials":[
        {"tool_name":"Bash","tool_input":{"command":"npm install\n--force"}},
        {"tool_name":"Read","tool_input":{"file_path":"/srv/a.txt"}},
        {"tool_name":"Read","tool_input":{"file_path":"/srv/a.txt"}},
        {"tool_name":"WebSearch","tool_input":{}}]}"#;
    let agy = r#"{"event":"result","result":{"status":"SUCCESS","response":"done","denied_actions":[{"display_name":"Bash"}]}}"#;
    for (id, output, refused) in [
        (
            "claude",
            claude,
            "npm install --force, /srv/a.txt, WebSearch",
        ),
        ("agy", agy, "Bash"),
    ] {
        if cfg!(windows) && id == "agy" {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let agent = printing(id, dir.path(), &output.replace("\n        ", ""));
        let task = task(dir.path(), DelegateAccess::WorkspaceWrite);
        let done = agent.run(task, LiveSink::new(sender), CancellationToken::new());
        assert_eq!(done.await.unwrap().status, DelegateStatus::Completed);
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let LiveEvent::Notice { text } = event {
                told.push(text);
            }
        }
        let line = format!("{id} went on without this, because it was not allowed: {refused}");
        if id == "agy" {
            assert_eq!(told.last(), Some(&line), "{told:?}");
            assert!(
                told.len() <= 2
                    && told[..told.len() - 1]
                        .iter()
                        .all(|one| one.contains("cannot ask before it acts")),
                "{told:?}"
            );
        } else {
            assert_eq!(told, [line]);
        }
    }
    let many: Vec<String> = (0..8).map(|n| format!("tool{n}")).collect();
    let line = refusals(&many).unwrap();
    assert_eq!(line, "tool0, tool1, tool2, tool3, tool4 and 3 more");
}

#[test]
fn a_refused_agy_command_says_why() {
    let refused = r#"{"event":"step_update","step_update":{"step_index":4,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"ls -la src"}}}}
{"event":"step_update","step_update":{"step_index":4,"state":"ERROR","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","error":{"type":"TOOL_ERROR","message":"user denied permission to run command"}}}}"#;
    let (_, events) = replay("agy", refused);
    let shown = events.iter().find_map(|e| match e {
        LiveEvent::ToolEnd { result } => Some(result.content.as_str()),
        _ => None,
    });
    assert_eq!(shown, Some("user denied permission to run command"));
}

#[tokio::test]
async fn an_empty_final_answer_is_a_failure_for_every_vendor() {
    let denied = r#"{"event":"step_update","step_update":{"text_delta":"Let me look."}}
{"event":"result","result":{"status":"SUCCESS","response":"","denied_actions":[{"action":"command","display_name":"Bash"}]}}"#;
    for (id, output, why) in [
        (
            "claude",
            r#"{"type":"result","subtype":"success","is_error":false,"result":""}"#,
            "without a final answer",
        ),
        (
            "codex",
            r#"{"type":"turn.completed","usage":{"input_tokens":1}}"#,
            "without a final answer",
        ),
        (
            "agy",
            r#"{"event":"result","result":{"status":"SUCCESS","response":""}}"#,
            "without a final answer",
        ),
        ("agy", denied, "refused: Bash"),
        (
            "claude",
            r#"{"type":"result","is_error":false,"result":"","permission_denials":[{"tool_name":"Write"}]}"#,
            "refused: Write",
        ),
    ] {
        // It gets its prompt as an argument, and the `.cmd` file that stands in for it takes no line ends.
        if cfg!(windows) && id == "agy" {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let agent = CliAgent {
            cli: CLIS.iter().find(|c| c.id == id).unwrap(),
            ..fake(dir.path(), &format!("cat <<'END'\n{output}\nEND"))
        };
        let result = agent
            .run(
                task(dir.path(), DelegateAccess::WorkspaceWrite),
                LiveSink::null(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.status, DelegateStatus::Failed, "{id}: {output}");
        assert!(result.summary.contains(why), "{id}: {}", result.summary);
    }
}

#[test]
fn agy_is_told_that_commands_are_refused() {
    let told = |id: &str, access| {
        let cli = CLIS.iter().find(|c| c.id == id).unwrap();
        prompt(cli, &task(Path::new("/w"), access), false).contains("Shell commands are refused")
    };
    assert!(told("agy", DelegateAccess::WorkspaceWrite));
    assert!(!told("claude", DelegateAccess::WorkspaceWrite));
}

pub(super) fn offered(running: usize, approves: bool) -> OfferedTools {
    OfferedTools {
        command: "/bin/varuna".into(),
        args: vec!["mcp".into(), "connect".into(), "/tmp/a b.sock".into()],
        approves,
        running: Arc::new(running.into()),
        family: Default::default(),
    }
}

#[test]
fn varunas_tools_are_offered_to_agents_that_can_take_them() {
    let line = |id: &str, access, tools| {
        let cli = CLIS.iter().find(|c| c.id == id).unwrap();
        let task = Delegation {
            tools,
            ..task(Path::new("/w"), access)
        };
        let args = (cli.args)(&task, &Files::default());
        let args: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
        args.join("\n")
    };
    use DelegateAccess::{ReadOnly, WorkspaceWrite};
    let claude = line("claude", ReadOnly, Some(offered(0, false)));
    let server = r#"--mcp-config={"mcpServers":{"varuna":{"command":"/bin/varuna","args":["mcp","connect","/tmp/a b.sock"]}}}"#;
    assert!(claude.contains(server), "{claude}");
    // Exactly this tool and nothing else, or reading would become writing.
    assert!(
        claude.contains("--allowedTools=mcp__varuna__agent"),
        "{claude}"
    );
    assert!(!claude.contains("Bash("), "{claude}");
    // Whatever it may do, what else it wants is asked and not refused.
    let asks = "--permission-prompt-tool\nmcp__varuna__approve";
    assert!(!claude.contains("--permission-prompt-tool"), "{claude}");
    for access in [ReadOnly, DelegateAccess::Ask, WorkspaceWrite] {
        assert!(line("claude", access, Some(offered(0, true))).contains(asks));
    }
    // What it may do without a question is up to our rules, which claude does not know.
    for access in [DelegateAccess::Ask, WorkspaceWrite] {
        let asking = line("claude", access, Some(offered(0, true)));
        assert!(!asking.contains("acceptEdits") && !asking.contains("Bash("));
    }
    // The others cannot ask, so there it means no more than reading.
    assert!(line("codex", DelegateAccess::Ask, None).contains(r#""."="read""#));
    assert!(line("agy", DelegateAccess::Ask, None).contains("plan"));
    let claude = line("claude", WorkspaceWrite, Some(offered(0, false)));
    assert!(
        claude.contains("Bash(") && claude.contains(",mcp__varuna__agent"),
        "{claude}"
    );
    let settings = codex_settings(&Delegation {
        tools: Some(offered(0, false)),
        ..task(Path::new("/w"), ReadOnly)
    });
    // Its own question before each call would come on top of ours.
    let server = json!({
        "command": "/bin/varuna",
        "args": ["mcp", "connect", "/tmp/a b.sock"],
        "tool_timeout_sec": 20,
        "default_tools_approval_mode": "approve",
    });
    assert_eq!(settings["mcp_servers"], json!({"varuna": server}));
    for id in ["claude", "codex", "agy"] {
        let line = line(id, WorkspaceWrite, None);
        assert!(!line.contains("mcp"), "{line}");
    }
}

/// The settings that `codex exec` is started with, as codex puts them together from its flags.
fn codex_settings(task: &Delegation) -> Value {
    let args = codex::exec_args(task, &Files::default());
    let args: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    let set = args.windows(2).filter(|pair| pair[0] == "-c");
    let set = set.map(|pair| pair[1].to_string()).collect::<Vec<_>>();
    let settings: toml::Table = toml::from_str(&set.join("\n")).unwrap();
    serde_json::to_value(settings).unwrap()
}

/// Goes through all that codex is told about its limits, and fails on everything that is not known here to
/// be harmless. `policy` is when it may ask.
pub(super) fn assert_codex_is_held(settings: &Value, access: DelegateAccess, policy: &Value) {
    let keys = |value: &Value| -> Vec<String> {
        let fields = value.as_object().unwrap_or_else(|| panic!("{value}"));
        fields.keys().cloned().collect()
    };
    for key in keys(settings) {
        match key.as_str() {
            "default_permissions" | "permissions" | "projects" | "mcp_servers" => {}
            "approval_policy" => assert_eq!(settings[&key], *policy),
            "approvals_reviewer" => assert_eq!(settings[&key], "user"),
            "web_search" => assert_eq!(settings[&key], "disabled"),
            "model_reasoning_effort" | "suppress_unstable_features_warning" => {}
            // Codex would write every path of the profile into its requests.
            "include_permissions_instructions" | "include_environment_context" => {
                assert_eq!(settings[&key], false);
            }
            // The first one gives a command more without a question, when the user's own codex rules allow it.
            "features" => {
                let asks = policy != "never";
                let more =
                    json!({"exec_permission_approvals": false, "request_permissions_tool": asks});
                assert_eq!(settings[&key], more);
            }
            _ => panic!("a setting that nobody has looked at: {key}"),
        }
    }
    let name = settings["default_permissions"].as_str().unwrap();
    // One that a project's own settings could know, they could also add to.
    assert!(name.len() > "varuna_".len() + 30, "{name}");
    assert_eq!(keys(&settings["permissions"]), [name]);
    let profile = &settings["permissions"][name];
    // No base, which would open the whole disk, no `network` and nothing else that would open more.
    assert_eq!(keys(profile), ["filesystem"]);
    let may_here = match access {
        DelegateAccess::WorkspaceWrite => "write",
        DelegateAccess::ReadOnly | DelegateAccess::Ask => "read",
    };
    for silent in [
        "include_permissions_instructions",
        "include_environment_context",
    ] {
        assert_eq!(settings[silent], false);
    }
    let files = profile["filesystem"].as_object().unwrap();
    let here = files[":workspace_roots"].as_object().unwrap();
    assert_eq!(here["."], may_here);
    for (path, may) in files.iter().chain(here) {
        let known = match path.as_str() {
            ":workspace_roots" => true,
            "glob_scan_max_depth" => may.is_u64(),
            // Its sandbox makes a `.git` wherever it may write.
            ":slash_tmp" if cfg!(target_os = "linux") => may == "read",
            "." | ":tmpdir" | ":slash_tmp" => may == may_here,
            ":root" | "/" | "~" => false,
            // They only ever take away.
            _ => may == "deny" || may == "read",
        };
        assert!(known, "{path}: {may}");
    }
    // Without one of these, the user's own codex rules can take a command out of the sandbox.
    assert_eq!(here["**/.env"], "deny");
    if cfg!(target_os = "linux") {
        assert_eq!(files[":slash_tmp"], "read");
    }
    assert!(settings["features"].is_object(), "{settings}");
}

#[test]
fn flags_never_bypass_permissions() {
    let dir = Path::new("/w");
    for cli in &CLIS {
        for access in [DelegateAccess::ReadOnly, DelegateAccess::WorkspaceWrite] {
            for resume in [None, Some("s1".to_owned())] {
                let task = Delegation {
                    resume,
                    ..task(dir, access)
                };
                let args = (cli.args)(&task, &Files::default());
                let line = args
                    .iter()
                    .map(|a| a.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(if cli.id == "codex" { "\0" } else { " " });
                assert!(
                    !line.contains("dangerous") && !line.contains("bypass"),
                    "{line}"
                );
                if cli.id == "codex" {
                    // The older switch, which would win over a profile.
                    assert!(!line.contains("sandbox"), "{line}");
                    assert_codex_is_held(&codex_settings(&task), access, &json!("never"));
                }
                let expected = match (cli.id, access) {
                    ("claude", DelegateAccess::ReadOnly) => "--tools Read,Glob,Grep",
                    ("claude", DelegateAccess::WorkspaceWrite) => "--permission-mode acceptEdits",
                    // What is in the profile has been looked at above.
                    ("codex", _) => "--strict-config\0-c\0include_permissions_instructions=false",
                    (_, DelegateAccess::ReadOnly) => "--mode plan",
                    (_, DelegateAccess::WorkspaceWrite) => "--mode accept-edits",
                    (_, DelegateAccess::Ask) => unreachable!("not in this list"),
                };
                assert!(line.contains(expected), "{line}");
                assert!(line.contains("--model=m"), "{line}");
            }
        }
    }
    let resumed = Delegation {
        resume: Some("s1".into()),
        ..task(dir, DelegateAccess::ReadOnly)
    };
    assert!(codex::exec_args(&resumed, &Files::default()).ends_with(&[
        "resume".into(),
        "s1".into(),
        "-".into()
    ]));
}

#[test]
fn an_agent_gets_its_own_sign_in_and_no_other_secret() {
    let nothing = |_: &str| false;
    assert!(signs_in("claude", "CLAUDE_CODE_OAUTH_TOKEN", &nothing));
    assert!(signs_in("codex", "CODEX_API_KEY", &nothing));
    assert!(!signs_in("codex", "ANTHROPIC_AUTH_TOKEN", &nothing));
    assert!(!signs_in("claude", "CODEX_API_KEY", &nothing));
    assert!(!signs_in("claude", "GITHUB_TOKEN", &nothing));
    assert!(!signs_in("claude", "AWS_SECRET_ACCESS_KEY", &nothing));
    let bedrock = |name: &str| name == "CLAUDE_CODE_USE_BEDROCK";
    assert!(signs_in("claude", "AWS_SECRET_ACCESS_KEY", &bedrock));
    assert!(!signs_in("codex", "AWS_SECRET_ACCESS_KEY", &bedrock));
    assert!(!signs_in("claude", "GITHUB_TOKEN", &bedrock));
}

/// A limit that a script reaches only after its first lines: a busy Windows takes a second to start bash.
const START: Duration = Duration::from_secs(3);

/// A shell script standing in for the claude binary, or for another one that the caller puts in `cli`.
pub(super) fn fake(dir: &Path, script: &str) -> CliAgent {
    let program = dir.join("fake-claude");
    // Written by a child so no writable descriptor can leak into a concurrently spawned process.
    #[cfg(unix)]
    {
        let status = std::process::Command::new("sh")
            .args(["-c", r#"printf '%s\n' "$1" > "$2" && chmod 755 "$2""#, "sh"])
            .arg(format!("#!/bin/sh\n{script}"))
            .arg(&program)
            .status()
            .unwrap();
        assert!(status.success());
    }
    #[cfg(windows)]
    {
        let shell = process::shell("sh", "").unwrap();
        let shell = Path::new(shell.as_std().get_program());
        let starter = format!("@\"{}\" \"%~dpn0\" %*\r\n", shell.display());
        std::fs::write(program.with_extension("cmd"), starter).unwrap();
        std::fs::write(&program, script).unwrap();
    }
    CliAgent {
        cli: &CLIS[0],
        program,
        idle: IDLE_LIMIT,
        by_key: false,
        // One with nothing in it, and not that of whoever runs the tests.
        home: Home {
            user: Some(dir.join("home")),
            codex: None,
        },
    }
}

async fn run_fake(
    script: &str,
    edit: impl FnOnce(&mut Delegation),
) -> (tempfile::TempDir, Result<DelegationResult>) {
    let dir = tempfile::tempdir().unwrap();
    let agent = fake(dir.path(), script);
    let mut task = task(dir.path(), DelegateAccess::ReadOnly);
    edit(&mut task);
    let result = agent
        .run(task, LiveSink::null(), CancellationToken::new())
        .await;
    (dir, result)
}

#[tokio::test]
async fn returns_a_typed_result_and_a_private_trace() {
    let script = r#"cat >prompt.txt
echo 'not json'
echo '{"type":"result","result":"done","is_error":false,"session_id":"s9","usage":{"input_tokens":1}}'"#;
    let (dir, result) = run_fake(script, |_| {}).await;
    let result = result.unwrap();
    assert_eq!(result.status, DelegateStatus::Completed);
    assert_eq!(
        (result.summary.as_str(), result.session_ref.as_deref()),
        ("done", Some("s9"))
    );
    let prompt = std::fs::read_to_string(dir.path().join("prompt.txt")).unwrap();
    assert!(prompt.contains("do it") && prompt.contains("- fact") && prompt.contains("src"));
    let trace = result.trace_path.unwrap();
    assert!(trace.starts_with(dir.path().join(".varuna/traces")));
    let ids = traces(dir.path()).await.unwrap();
    let stored = read_trace(dir.path(), &ids[0]).await.unwrap();
    assert_eq!(stored, std::fs::read_to_string(&trace).unwrap());
    assert!(read_trace(dir.path(), "../prompt").await.is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            trace.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(std::fs::read_to_string(trace).unwrap().contains("not json"));
}

#[tokio::test]
async fn sign_in_failure_is_a_credential_error_and_other_failures_are_not() {
    let (_dir, result) = run_fake(
        r#"echo '{"type":"result","result":"Not logged in","is_error":true}'; exit 1"#,
        |_| {},
    )
    .await;
    assert!(matches!(result, Err(Error::Credential(m)) if m.contains("claude auth login")));
    let ran_out = r#"echo '{"type":"result","result":"Failed to authenticate: this login reached its time limit and cannot be renewed.","is_error":true}'; exit 1"#;
    let (_dir, result) = run_fake(ran_out, |_| {}).await;
    assert!(matches!(result, Err(Error::Credential(_))), "{result:?}");
    let (_dir, result) = run_fake("echo boom >&2; exit 3", |_| {}).await;
    let result = result.unwrap();
    assert_eq!(
        (result.status, result.exit_code),
        (DelegateStatus::Failed, Some(3))
    );
    assert_eq!(result.summary, "boom");
}

fn assert_dies(pid: &str) {
    // SIGKILL delivery is asynchronous for processes we do not parent.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !crate::extend::process_gone(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "process {pid} survived"
        );
    }
}

#[tokio::test]
async fn cancel_and_timeout_kill_grandchildren() {
    // The second grandchild leaves the process group, as vendor tool shells do.
    let script = format!(
        r#"sleep 30 & echo $! > a.pid
{} > b.pid &
while [ ! -s b.pid ]; do sleep 0.02; done
echo '{{"type":"stream_event","event":{{"delta":{{"type":"text_delta","text":"up"}}}}}}'
wait"#,
        crate::extend::SLEEP_IN_OWN_SESSION
    );
    let dir = tempfile::tempdir().unwrap();
    let agent = fake(dir.path(), &script);
    let (tx, mut rx) = unbounded_channel();
    let cancel = CancellationToken::new();
    let run = tokio::spawn({
        let cancel = cancel.clone();
        let task = task(dir.path(), DelegateAccess::ReadOnly);
        async move { agent.run(task, LiveSink::new(tx), cancel).await }
    });
    rx.recv().await.unwrap();
    cancel.cancel();
    assert_eq!(
        run.await.unwrap().unwrap().status,
        DelegateStatus::Cancelled
    );
    for file in ["a.pid", "b.pid"] {
        assert_dies(&std::fs::read_to_string(dir.path().join(file)).unwrap());
    }

    let (dir, result) = run_fake("sleep 30 & echo $! > a.pid\nwait", |t| t.timeout = START).await;
    assert_eq!(result.unwrap().status, DelegateStatus::TimedOut);
    assert_dies(&std::fs::read_to_string(dir.path().join("a.pid")).unwrap());
}

// Windows has no sessions: its children get no console at all.
#[cfg(unix)]
#[tokio::test]
async fn children_run_in_a_new_session_without_the_terminal() {
    let script = format!("{} > session", crate::extend::PRINT_SESSION);
    let (dir, _) = run_fake(&script, |_| {}).await;
    let text = std::fs::read_to_string(dir.path().join("session")).unwrap();
    let (pid, session) = text.trim().split_once(' ').unwrap();
    assert_eq!(
        pid, session,
        "a prompt could still read the user's terminal"
    );
}

#[tokio::test]
async fn one_enormous_line_does_not_lose_the_result() {
    let script = "head -c 9000000 /dev/zero | tr '\\0' x\necho\necho '{\"type\":\"result\",\"result\":\"done\",\"is_error\":false}'";
    let (_dir, result) = run_fake(script, |_| {}).await;
    assert_eq!(result.unwrap().summary, "done");
}

#[tokio::test]
async fn a_lingering_grandchild_does_not_hang_the_run() {
    let script = r#"sleep 30 & echo $! > a.pid
echo '{"type":"result","result":"done","is_error":false}'"#;
    let (dir, result) = run_fake(script, |_| {}).await;
    assert_eq!(result.unwrap().status, DelegateStatus::Completed);
    assert_dies(&std::fs::read_to_string(dir.path().join("a.pid")).unwrap());
}

#[tokio::test]
async fn silence_ends_a_run_but_steady_output_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = fake(dir.path(), "echo '{}'\nsleep 30 & echo $! > a.pid\nwait");
    agent.idle = START;
    let run = |agent: CliAgent| async move {
        agent
            .run(
                task(dir_of(&agent), DelegateAccess::ReadOnly),
                LiveSink::null(),
                CancellationToken::new(),
            )
            .await
            .unwrap()
    };
    let result = run(agent).await;
    assert_eq!(result.status, DelegateStatus::TimedOut);
    assert!(result.summary.contains("went silent"));
    assert_dies(&std::fs::read_to_string(dir.path().join("a.pid")).unwrap());

    let script = "for i in 1 2 3 4 5 6 7 8; do echo '{}'; sleep 0.5; done\necho '{\"type\":\"result\",\"result\":\"done\",\"is_error\":false}'";
    let mut busy = fake(dir.path(), script);
    busy.idle = START;
    assert_eq!(run(busy).await.status, DelegateStatus::Completed);
}

#[tokio::test]
async fn an_agent_waiting_for_its_helpers_is_not_stuck() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"sleep 0.8; echo '{"type":"result","result":"done","is_error":false}'"#;
    let mut agent = fake(dir.path(), script);
    agent.idle = Duration::from_millis(200);
    let mut task = task(dir.path(), DelegateAccess::ReadOnly);
    task.tools = Some(offered(1, false));
    let run = agent.run(task, LiveSink::null(), CancellationToken::new());
    assert_eq!(run.await.unwrap().status, DelegateStatus::Completed);
}

fn dir_of(agent: &CliAgent) -> &Path {
    agent.program.parent().unwrap()
}

#[tokio::test]
async fn the_session_id_is_reported_before_the_run_ends() {
    let (tx, mut ids) = unbounded_channel();
    let script = r#"echo '{"type":"system","subtype":"init","session_id":"s1"}'; while [ ! -f go ]; do sleep 0.02; done
echo '{"type":"result","result":"done","is_error":false,"session_id":"s1"}'"#;
    let dir = tempfile::tempdir().unwrap();
    let agent = fake(dir.path(), script);
    let mut task = task(dir.path(), DelegateAccess::ReadOnly);
    task.started = Some(tx);
    let run = tokio::spawn(async move {
        agent
            .run(task, LiveSink::null(), CancellationToken::new())
            .await
    });
    assert_eq!(ids.recv().await.as_deref(), Some("s1"));
    std::fs::write(dir.path().join("go"), "").unwrap();
    assert_eq!(
        run.await.unwrap().unwrap().status,
        DelegateStatus::Completed
    );
}

#[test]
fn an_effort_becomes_each_programs_own_flag() {
    let line = |id: &str, model: &str| {
        let cli = CLIS.iter().find(|c| c.id == id).unwrap();
        let mut task = task(Path::new("/w"), DelegateAccess::ReadOnly);
        task.model = Some(model.into());
        let args = (cli.args)(&task, &Files::default());
        let args: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
        args.join(" ")
    };
    assert!(line("claude", "opus:high").contains("--model=opus --effort=high"));
    assert!(line("agy", "m:low").contains("--model=m --effort=low"));
    let codex = line("codex", "max");
    assert!(
        codex.contains(r#"-c model_reasoning_effort="max""#) && !codex.contains("--model"),
        "{codex}"
    );
}

#[test]
fn a_long_output_keeps_both_ends_and_says_how_much_is_missing_and_where_it_is() {
    let output = format!("FIRST\n{}LAST", "x\n".repeat(40_000));
    let change = json!({
        "filePath": "a.txt", "type": "create", "structuredPatch": [], "content": output,
    });
    let done = json!({
        "type": "user",
        "message": {"content": [{"type": "tool_result", "tool_use_id": "1", "content": output}]},
        "tool_use_result": change,
    });
    let (_, events) = replay("claude", &done.to_string());
    let [LiveEvent::ToolEnd { result }] = &events[..] else {
        panic!("{events:?}");
    };
    let diff = result.diff.as_deref().unwrap();
    for text in [result.content.as_str(), diff] {
        assert!(
            text.len() <= crate::tools::MAX_OUTPUT_BYTES,
            "{}",
            text.len()
        );
        assert!(text.contains("FIRST") && text.contains("LAST"));
        assert!(text.contains(" bytes omitted ..."));
    }
    let end = result.content.lines().last().unwrap();
    assert_eq!(end, "[cut; `varuna trace` has all of it]");
}

#[test]
fn an_edit_by_claude_comes_with_its_diff() {
    let diff = |report: serde_json::Value| {
        let content = json!([{"type": "tool_result", "tool_use_id": "t", "content": "ok"}]);
        let line =
            json!({"type": "user", "message": {"content": content}, "tool_use_result": report});
        let (_, events) = replay("claude", &line.to_string());
        let diff = events.into_iter().find_map(|event| match event {
            LiveEvent::ToolEnd { result } => Some(result.diff),
            _ => None,
        });
        diff.unwrap()
    };
    let hunk = json!({"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1, "lines": ["-hi", "+hello"]});
    let edited = diff(json!({"filePath": "/w/x.rs", "structuredPatch": [hunk]}));
    let head = "--- a//w/x.rs\n+++ b//w/x.rs\n";
    assert_eq!(edited, Some(format!("{head}@@ -1,1 +1,1 @@\n-hi\n+hello")));
    let created = json!({"type": "create", "filePath": "/w/x.rs", "structuredPatch": [], "content": "a\nb\n"});
    assert_eq!(
        diff(created),
        Some(format!("{head}@@ -0,0 +1,2 @@\n+a\n+b"))
    );
    assert_eq!(diff(json!("Error: no")), None);
}

/// A stand-in for `id` whose script ends by printing these lines.
fn printing(id: &str, dir: &Path, output: &str) -> CliAgent {
    CliAgent {
        cli: CLIS.iter().find(|c| c.id == id).unwrap(),
        ..fake(dir, &format!("cat <<'END'\n{output}\nEND"))
    }
}

/// The rules in `--disallowedTools`. None of the ones here has a comma inside.
fn refused(deny: &[&str], access: DelegateAccess) -> (Vec<String>, String) {
    let args = claude_args(&Delegation {
        deny: deny.iter().map(|rule| rule.to_string()).collect(),
        tools: Some(offered(0, false)),
        ..task(Path::new("/w"), access)
    });
    let args: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    let rules = args
        .iter()
        .find_map(|a| a.strip_prefix("--disallowedTools="));
    let rules = rules.unwrap_or_default().split(',').map(String::from);
    (rules.collect(), args.join("\n"))
}

#[test]
fn claude_gets_the_users_deny_rules_in_its_own_words() {
    use DelegateAccess::{Ask, ReadOnly, WorkspaceWrite};
    for (ours, its) in [
        ("edit(migrations/**)", &["Edit(//w/migrations/**)"][..]),
        ("write(./a.sql)", &["Edit(//w/a.sql)"]),
        ("read(/etc/**)", &["Read(//etc/**)"]),
        ("read(~/notes/**)", &["Read(~/notes/**)"]),
        ("bash(make*)", &["Bash(make*)"]),
        ("bash", &["Bash"]),
        ("edit", &["Edit", "Write", "NotebookEdit", "MultiEdit"]),
        ("fetch(*.evil.com)", &["WebFetch(domain:*.evil.com)"]),
        ("fetch", &["WebFetch"]),
        ("web_search", &["WebSearch"]),
        ("mcp__github__*", &["mcp__github__*"]),
        ("edit(app/(auth)/**)", &[r"Edit(//w/app/\(auth\)/**)"]),
        // Read as letters to choose from, and as the name of a folder.
        (
            "edit(app/[id])",
            &["Edit(//w/app/[id])", r"Edit(//w/app/\[id\])"],
        ),
        (
            "read(k/*.{pub,{a,b}})",
            &["Read(//w/k/*.pub)", "Read(//w/k/*.a)", "Read(//w/k/*.b)"],
        ),
    ] {
        for access in [ReadOnly, Ask, WorkspaceWrite] {
            let (rules, line) = refused(&[ours], access);
            for rule in its {
                assert!(rules.iter().any(|r| r == rule), "{ours}: {rule}\n{line}");
            }
        }
    }
}

#[test]
fn claude_may_not_read_files_that_hold_secrets() {
    let (rules, _) = refused(&[], DelegateAccess::WorkspaceWrite);
    for file in [
        ".env",
        ".env.production",
        "id_ed25519",
        "*.pem",
        "*.key",
        ".npmrc",
        ".aws/credentials",
        ".ssh/**",
    ] {
        for rule in [format!("Read(**/{file})"), format!("Read(//**/{file})")] {
            assert!(rules.contains(&rule), "{rule}: {rules:?}");
        }
    }
    // Nothing else, or everyday files such as `.env.example` would be refused as well.
    for rule in &rules {
        let file = rule.trim_start_matches("Read(").trim_start_matches("//");
        let file = file.trim_end_matches(')').replace('*', "x");
        assert!(crate::permissions::is_secret(Path::new(&file)), "{rule}");
    }
}

#[test]
fn a_deny_on_every_mcp_server_spares_the_tool_that_asks_the_user() {
    for rule in ["mcp__*", "mcp_call"] {
        let (rules, line) = refused(&[rule], DelegateAccess::Ask);
        assert!(line.contains("--strict-mcp-config"), "{line}");
        assert!(!rules.iter().any(|r| r.starts_with("mcp")), "{line}");
    }
}

#[test]
fn a_rule_for_a_copy_counts_for_the_users_own_folder_too() {
    let project = Path::new("/w (1)/[app]");
    let copy = project.join(".varuna/worktrees/run/task");
    let deny = vec!["read(priv/**)".to_owned(), "read(~/notes/**)".into()];
    let claude = claude_args(&Delegation {
        deny: deny.clone(),
        ..task(&copy, DelegateAccess::WorkspaceWrite)
    });
    let claude: Vec<_> = claude.iter().map(|a| a.to_string_lossy()).collect();
    let claude = claude.join("\n");
    for rule in [
        r"Read(//w \(1\)/\[app\]/priv/**)",
        r"Read(//w \(1\)/\[app\]/.varuna/worktrees/run/task/priv/**)",
        "Read(~/notes/**)",
    ] {
        assert!(claude.contains(rule), "{rule}\n{claude}");
    }

    let codex = deny::codex_files(&deny, &copy, false);
    assert_eq!(codex[":workspace_roots"]["priv/**"], "deny");
    assert_eq!(codex["~/notes/**"], "deny");
    let project = r"/w (1)/\[app\]";
    for file in ["priv/**", "**/.env", "**/id_rsa"] {
        let path = format!("{project}/{file}");
        assert_eq!(codex[path.as_str()], "deny", "{path}\n{codex:#}");
    }
    // Outside a team there is only one folder.
    let codex = deny::codex_files(&deny, Path::new("/w"), false);
    let folders = codex.as_object().unwrap().keys();
    assert!(
        folders.clone().all(|path| !path.starts_with("/")),
        "{codex:#}"
    );
}

#[test]
fn codex_gets_the_users_deny_rules_as_files_it_may_not_open_or_change() {
    let dir = tempfile::tempdir().unwrap();
    for file in [
        "migrations/1.sql",
        ".mcp.json",
        ".varuna/config.toml",
        "a[1].txt",
    ] {
        let file = dir.path().join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    }
    let here = |rules: &[&str], asks: bool| {
        let deny: Vec<String> = rules.iter().map(|rule| rule.to_string()).collect();
        deny::codex_files(&deny, dir.path(), asks)[":workspace_roots"].clone()
    };
    let rules = [
        "read(k/*.{pub,pem})",
        "read(app/[id])",
        "edit(migrations/**)",
        "write(./not there.sql)",
        "edit(*.lock)",
        "edit(a[1].txt)",
        "bash(make*)",
    ];
    let files = here(&rules, true);
    for (path, may) in [
        ("k/*.pub", json!("deny")),
        ("k/*.pem", json!("deny")),
        ("app/[id]", json!("deny")),
        (r"app/\[id\]", json!("deny")),
        ("migrations/**", json!("read")),
        // It would show up as an empty file, and codex takes no other pattern than the one above.
        ("not there.sql", Value::Null),
        ("*.lock", Value::Null),
        ("a[1].txt", Value::Null),
        // These say which programs start, so codex has to ask before it changes them.
        (".mcp.json", json!("read")),
        (".codex/config.toml", Value::Null),
        (".varuna", json!("read")),
    ] {
        assert_eq!(files[path], may, "{path}\n{files:#}");
    }
    let home = Path::new("/home/u");
    let own = home.join(".local/share/varuna");
    let inside = deny::Place::Here(".local/share/varuna".into());
    assert_eq!(deny::below(home, &own), Some(inside));
    assert_eq!(deny::below(&home.join("project"), &own), None);
    // The stricter of two rules stays.
    let both = here(&["edit(migrations/**)", "read(migrations/**)"], false);
    assert_eq!(both["migrations/**"], "deny");
    assert!(both[".mcp.json"].is_null());

    // What has been put into words is not named as something that codex cannot be told.
    let named = |rules: &[&str]| {
        let rules: Vec<String> = rules.iter().map(|rule| rule.to_string()).collect();
        let untold = deny::untold("codex", &rules, dir.path());
        untold.into_iter().map(String::from).collect::<Vec<_>>()
    };
    assert_eq!(named(&rules), ["bash(make*)"]);
    assert!(named(&["web_search", "edit"]).is_empty());
    assert_eq!(named(&["read(../x)", "read"]), ["read(../x)", "read"]);
}

#[tokio::test]
async fn deny_rules_that_an_agent_cannot_be_told_are_named_when_it_starts() {
    let claude = r#"{"type":"result","result":"done"}"#;
    let codex = include_str!("fixtures/codex.jsonl");
    let ours = [
        "bash(make*)",
        "edit(migrations/**)",
        "agent(agy)",
        "fetch(https://x.y/z*)",
    ];
    let run = |id: &'static str, output: &'static str, resume: Option<&'static str>| async move {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = unbounded_channel();
        let task = Delegation {
            deny: ours.map(String::from).into(),
            resume: resume.map(String::from),
            ..task(dir.path(), DelegateAccess::WorkspaceWrite)
        };
        let agent = printing(id, dir.path(), output);
        let run = agent.run(task, LiveSink::new(tx), CancellationToken::new());
        run.await.unwrap();
        let events = std::iter::from_fn(|| rx.try_recv().ok());
        let notices = events.filter_map(|event| match event {
            LiveEvent::Notice { text } => Some(text),
            _ => None,
        });
        notices.collect::<Vec<_>>()
    };
    let told = run("codex", codex, None).await;
    // This one prints whatever it is asked, as a version does that knows no conversation.
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("cannot ask before it acts"), "{told:?}");
    assert!(
        told[0].contains("bash(make*)") && told[0].contains("fetch("),
        "{told:?}"
    );
    // Edits are checked afterwards, and other agents are started by Varuna alone.
    assert!(
        !told[0].contains("edit(") && !told[0].contains("agent("),
        "{told:?}"
    );
    assert!(
        run("codex", codex, Some("thread-1")).await.is_empty(),
        "said before"
    );
    let told = run("claude", claude, None).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("fetch(") && !told[0].contains("bash("),
        "{told:?}"
    );
}

#[tokio::test]
async fn a_run_without_its_last_event_has_failed_and_keeps_what_was_said() {
    for (id, output) in [
        (
            "codex",
            "{\"type\":\"thread.started\",\"thread_id\":\"t\"}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"I will look first.\"}}",
        ),
        (
            "agy",
            r#"{"event":"step_update","step_update":{"text_delta":"I will look first."}}"#,
        ),
    ] {
        if cfg!(windows) && id == "agy" {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let agent = printing(id, dir.path(), output);
        let task = task(dir.path(), DelegateAccess::WorkspaceWrite);
        let run = agent.run(task, LiveSink::null(), CancellationToken::new());
        let result = run.await.unwrap();
        assert_eq!(result.status, DelegateStatus::Failed, "{id}");
        let (why, said) = result.summary.split_once("\n\n").unwrap();
        assert!(why.contains("before it was done"), "{id}: {why}");
        assert_eq!(result.reason(), why, "{id}");
        assert_eq!(said, "I will look first.", "{id}");
    }
}

#[tokio::test]
async fn the_reason_is_whole_when_an_agent_prints_empty_lines() {
    let script = "echo 'no model' >&2; echo >&2; echo 'pick another' >&2; exit 3";
    let (_dir, result) = run_fake(script, |_| {}).await;
    assert_eq!(result.unwrap().reason(), "no model\npick another");
}

#[tokio::test]
async fn a_recorded_run_of_every_vendor_is_complete() {
    for (id, output) in [
        ("claude", include_str!("fixtures/claude.jsonl")),
        ("codex", include_str!("fixtures/codex.jsonl")),
        ("agy", include_str!("fixtures/agy.jsonl")),
    ] {
        if cfg!(windows) && id == "agy" {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let agent = printing(id, dir.path(), output);
        let task = task(dir.path(), DelegateAccess::WorkspaceWrite);
        let run = agent.run(task, LiveSink::null(), CancellationToken::new());
        assert_eq!(run.await.unwrap().status, DelegateStatus::Completed, "{id}");
    }
}

#[tokio::test]
async fn a_task_too_long_for_agy_is_refused_and_never_cut() {
    let dir = tempfile::tempdir().unwrap();
    let agent = printing("agy", dir.path(), include_str!("fixtures/agy.jsonl"));
    let mut task = task(dir.path(), DelegateAccess::ReadOnly);
    // As much as it says it takes still fits, with what is added around it.
    task.inputs = vec!["x".repeat(agent.prompt_limit() - task.objective.len())];
    let run = |task| agent.run(task, LiveSink::null(), CancellationToken::new());
    if cfg!(unix) {
        let fits = run(task.clone()).await.unwrap();
        assert_eq!(fits.status, DelegateStatus::Completed);
    }
    task.inputs.push("x".repeat(10 << 10));
    let error = run(task).await.unwrap_err().to_string();
    assert!(error.contains("too long for agy"), "{error}");
}

#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_was_killed_says_so() {
    let (_dir, result) = run_fake("kill -9 $$", |_| {}).await;
    let result = result.unwrap();
    assert_eq!(result.status, DelegateStatus::Failed);
    assert!(result.summary.contains("signal: 9"), "{}", result.summary);
}

#[test]
fn the_list_of_codex_arrives_as_our_own() {
    let line = |kind: &str, done: bool| {
        let items =
            json!([{"text": "read it", "completed": true}, {"text": "fix it", "completed": done}]);
        json!({"type": kind, "item": {"id": "item_1", "type": "todo_list", "items": items}})
            .to_string()
    };
    let lines = [line("item.started", false), line("item.updated", true)];
    let (_, events) = replay("codex", &lines.join("\n"));
    assert_eq!(tools(&events).0, ["todo", "todo"]);
    let LiveEvent::ToolStart { call } = &events[0] else {
        panic!("{events:?}")
    };
    let todos =
        json!([{"text": "read it", "status": "done"}, {"text": "fix it", "status": "pending"}]);
    assert_eq!(call.arguments["todos"], todos);
}

#[test]
fn a_new_task_of_claude_comes_with_its_number() {
    let content =
        json!([{"type": "tool_result", "tool_use_id": "t", "content": "Task #7 created"}]);
    let report = json!({"task": {"id": "7", "subject": "Fix it"}});
    let line = json!({"type": "user", "message": {"content": content}, "tool_use_result": report});
    let (_, events) = replay("claude", &line.to_string());
    let LiveEvent::ToolEnd { result } = &events[0] else {
        panic!("{events:?}")
    };
    assert_eq!(result.data["task"]["id"], "7");
}

#[tokio::test]
async fn a_trace_is_not_written_through_a_link() {
    let Some(theirs) = crate::state::tests::Theirs::new() else {
        return;
    };
    for link in [".varuna", ".varuna/traces"] {
        let dir = tempfile::tempdir().unwrap();
        theirs.link("sub", &dir.path().join(link));
        assert!(open_trace(dir.path(), "claude").await.is_none(), "{link}");
        theirs.assert_untouched(link);
    }
}

fn picture(dir: &Path, name: &str) -> Enclosed {
    let path = dir.join(name);
    std::fs::write(&path, crate::picture::tests::png(4, 3)).unwrap();
    Enclosed {
        path,
        mime: "image/png".into(),
    }
}

#[tokio::test]
async fn claude_gets_the_pictures_themselves() {
    let dir = tempfile::tempdir().unwrap();
    let script =
        r#"printf '%s\n' "$@" > args; cat > heard; echo '{"type":"result","result":"ok"}'"#;
    let agent = fake(dir.path(), script);
    let task = Delegation {
        enclosed: vec![picture(dir.path(), "a.png")],
        ..task(dir.path(), DelegateAccess::ReadOnly)
    };
    let never = CancellationToken::new();
    let result = agent.run(task, LiveSink::null(), never).await.unwrap();
    assert_eq!(result.status, DelegateStatus::Completed);
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
    assert!(read("args").contains("--input-format\nstream-json\n"));
    let heard: Value = serde_json::from_str(&read("heard")).unwrap();
    assert_eq!(
        (&heard["type"], &heard["message"]["role"]),
        (&json!("user"), &json!("user"))
    );
    let content = &heard["message"]["content"];
    assert!(content[0]["text"].as_str().unwrap().starts_with("do it"));
    let data = STANDARD.encode(crate::picture::tests::png(4, 3));
    let source = json!({"type": "base64", "media_type": "image/png", "data": data});
    assert_eq!(content[1], json!({"type": "image", "source": source}));
}

#[tokio::test]
async fn a_picture_that_is_gone_is_named_and_nothing_starts() {
    let dir = tempfile::tempdir().unwrap();
    let agent = fake(dir.path(), "touch started");
    let one = picture(dir.path(), "a.png");
    std::fs::remove_file(&one.path).unwrap();
    let task = Delegation {
        enclosed: vec![one],
        ..task(dir.path(), DelegateAccess::ReadOnly)
    };
    let never = CancellationToken::new();
    let error = agent.run(task, LiveSink::null(), never).await.unwrap_err();
    assert!(matches!(&error, Error::Attached(why) if why.contains("a.png")));
    assert!(!dir.path().join("started").exists());
}

#[test]
fn only_an_agent_that_takes_pictures_is_told_that_they_come_along() {
    let dir = tempfile::tempdir().unwrap();
    let task = Delegation {
        enclosed: vec![picture(dir.path(), "a.png")],
        ..task(dir.path(), DelegateAccess::ReadOnly)
    };
    let told = CLIS.iter().map(|cli| {
        let told = prompt(cli, &task, false).contains("come with this message");
        (cli.id, told)
    });
    let expected = [("claude", true), ("codex", true), ("agy", false)];
    assert_eq!(told.collect::<Vec<_>>(), expected);
}

#[test]
fn codex_exec_gets_the_places_of_the_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let task = Delegation {
        // Codex would take the second for two files.
        enclosed: ["a.png", "b,c.png"]
            .map(|name| picture(dir.path(), name))
            .into(),
        ..task(dir.path(), DelegateAccess::ReadOnly)
    };
    let args = codex::exec_args(&task, &Files::default());
    let args = args
        .iter()
        .filter_map(|arg| arg.to_str()?.strip_prefix("--image="));
    let first = dir.path().join("a.png");
    assert_eq!(args.collect::<Vec<_>>(), [first.to_str().unwrap()]);
}

/// In a copy of the project the user's file lies outside, and nobody may be there to ask.
#[test]
fn claude_may_open_what_the_user_attached() {
    for access in [DelegateAccess::ReadOnly, DelegateAccess::WorkspaceWrite] {
        let args = claude_args(&Delegation {
            enclosed: vec![Enclosed {
                path: "/w/.varuna/blobs/[a].pdf".into(),
                mime: "application/pdf".into(),
            }],
            ..task(Path::new("/copy"), access)
        });
        let args: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
        let allowed = args.iter().find_map(|a| a.strip_prefix("--allowedTools="));
        let rule = r"Read(//w/.varuna/blobs/\[a\].pdf)";
        assert!(
            allowed.unwrap().split(',').any(|one| one == rule),
            "{args:?}"
        );
        assert!(
            !args.iter().any(|a| a == "--input-format"),
            "a PDF is only named"
        );
    }
}
