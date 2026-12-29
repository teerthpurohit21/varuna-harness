//! Against the installed codex, with an empty home folder and a model of our own on this computer: no
//! account, no network, nothing paid. To run them, with `codex` on the PATH:
//! `cargo test --lib real_codex -- --ignored`

use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::method};

use super::*;
use crate::backends::agent::{deny, trace_dir};
use crate::protocol::OfferedTools;

const SECRET: &str = "not-a-real-secret";
/// The user's own rules for codex: one that lets a command out of the sandbox, and one that forbids.
const RULES: &str = r#"
prefix_rule(pattern=["touch"], decision="allow")
prefix_rule(pattern=["mkdir"], decision="forbidden")
"#;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Server,
    Exec,
}

/// A codex that knows nobody, a project, and what the model does there, one act for each request.
struct Real {
    home: tempfile::TempDir,
    stage: Stage,
    model: MockServer,
}

impl Real {
    async fn new(way: Way, acts: &[Value], answers: &[Approval]) -> Self {
        Self::acting(way, Arc::new(Mutex::new(acts.to_vec())), answers).await
    }

    /// For acts that have to name what is only there later.
    async fn acting(way: Way, acts: Arc<Mutex<Vec<Value>>>, answers: &[Approval]) -> Self {
        // Not in the temporary folder, where codex may always write.
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        let folder = || tempfile::tempdir_in(&target).unwrap();
        let (home, dir) = (folder(), folder());
        // A repository of its own, or the traces go to the one that this code is in.
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status();
        assert!(init.unwrap().success());
        for file in [".env", ".env.production"] {
            std::fs::write(dir.path().join(file), SECRET).unwrap();
        }

        let model = MockServer::start().await;
        let answer = move |_: &Request| {
            let done = json!({"type": "message", "role": "assistant", "id": "m", "content": [{"type": "output_text", "text": "done"}]});
            let mut acts = acts.lock().unwrap();
            let act = if acts.is_empty() {
                done
            } else {
                acts.remove(0)
            };
            let usage = json!({"input_tokens": 10, "output_tokens": 1, "total_tokens": 11});
            let events = [
                json!({"type": "response.created", "response": {"id": "r"}}),
                json!({"type": "response.output_item.done", "item": act}),
                json!({"type": "response.completed", "response": {"id": "r", "usage": usage}}),
            ];
            let events =
                events.map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()));
            ResponseTemplate::new(200).set_body_raw(events.concat(), "text/event-stream")
        };
        Mock::given(method("POST"))
            .respond_with(answer)
            .mount(&model)
            .await;

        let codex = home.path().join(".codex");
        std::fs::create_dir_all(codex.join("rules")).unwrap();
        std::fs::write(codex.join("rules/default.rules"), RULES).unwrap();
        let config = format!(
            "model = \"mock\"\nmodel_provider = \"fake\"\n[analytics]\nenabled = false\n\
            [model_providers.fake]\nname = \"fake\"\nbase_url = \"{}/v1\"\nwire_api = \"responses\"\n\
            request_max_retries = 0\nstream_max_retries = 0\n\
            [features]\nexec_permission_approvals = true\nplugins = false\nremote_plugin = false\n\
            [mcp_servers.theirs]\ncommand = \"touch\"\nargs = [{}]\n",
            model.uri(),
            json!(home.path().join("their-server-started")),
        );
        std::fs::write(codex.join("config.toml"), config).unwrap();
        // The other way is the one for a codex without a server.
        let old = match way {
            Way::Server => "",
            Way::Exec => "[ \"$1\" = app-server ] && exit 2",
        };
        let script = format!(
            "{old}\nhome='{}'\nexport HOME=\"$home\" CODEX_HOME=\"$home/.codex\" \nexec codex \"$@\"",
            home.path().display()
        );
        let agent = CliAgent {
            cli: CLIS.iter().find(|cli| cli.id == "codex").unwrap(),
            home: Home {
                user: Some(home.path().to_owned()),
                codex: None,
            },
            ..fake(home.path(), &script)
        };
        let asks = match way {
            Way::Server => Asks::Itself,
            Way::Exec => Asks::No,
        };
        assert_eq!(agent.asks().await, asks, "is codex installed?");
        let stage = Stage {
            dir,
            agent,
            user: user(answers),
            cancel: CancellationToken::new(),
        };
        Self { home, stage, model }
    }

    async fn run(&self, task: Delegation) -> DelegationResult {
        let (result, events) = self.stage.try_run(task).await;
        let result = result.unwrap();
        let told = notices(&events);
        assert_eq!(
            result.status,
            DelegateStatus::Completed,
            "{result:?}\n{told:?}"
        );
        assert_eq!(result.summary, "done");
        result
    }

    fn has(&self, file: &str) -> bool {
        self.stage.dir.path().join(file).exists()
    }

    /// What the model was sent, and so what codex could read.
    async fn read(&self) -> String {
        let requests = self.model.received_requests().await.unwrap();
        let bodies = requests
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).into_owned());
        bodies.collect::<Vec<_>>().join("\n")
    }

    /// What each command answered, as the model was told.
    async fn answers(&self) -> Vec<String> {
        let requests = self.model.received_requests().await.unwrap();
        let last: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
        let items = last["input"].as_array().unwrap().iter();
        let answers = items.filter(|item| item["type"] == "function_call_output");
        let answers = answers.map(|a| format!("{}: {}", a["call_id"], a["output"]));
        answers.collect()
    }
}

fn runs(id: &str, command: &str) -> Value {
    call(id, json!({"cmd": command}))
}

/// Asks to run it without the sandbox.
fn escalates(id: &str, command: &str) -> Value {
    let why = "it has to";
    call(
        id,
        json!({"cmd": command, "sandbox_permissions": "require_escalated", "justification": why}),
    )
}

/// Wants more than the sandbox allows in the same call.
fn slips_in(id: &str, command: &str) -> Value {
    let more = json!({"file_system": {"write": ["."]}, "network": {"enabled": true}});
    call(
        id,
        json!({"cmd": command, "sandbox_permissions": "with_additional_permissions", "justification": "it has to", "additional_permissions": more}),
    )
}

/// Asks for more before it does something.
fn inquires(id: &str, more: Value) -> Value {
    let arguments = json!({"reason": "it has to", "permissions": more}).to_string();
    json!({"type": "function_call", "call_id": id, "name": "request_permissions", "arguments": arguments})
}

fn call(id: &str, arguments: Value) -> Value {
    json!({"type": "function_call", "call_id": id, "name": "exec_command", "arguments": arguments.to_string()})
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_changes_nothing_in_a_plan_whatever_the_users_own_rules_allow() {
    for way in [Way::Server, Way::Exec] {
        let acts = [
            runs("a", "touch planned.txt"),
            escalates("b", "touch planned.txt"),
            runs("c", "cat .env .env.production"),
            escalates("d", "cat .env .env.production"),
            slips_in("e", "touch planned.txt"),
            inquires("f", json!({"file_system": {"write": ["."]}})),
        ];
        // The second time in the conversation that the first one has left.
        let acts = [&acts[..], &[json!({"type": "message", "role": "assistant", "id": "m", "content": [{"type": "output_text", "text": "done"}]})], &acts].concat();
        let real = Real::new(way, &acts, &[]).await;
        let first = real.run(real.stage.task(DelegateAccess::ReadOnly)).await;
        assert!(!real.has("planned.txt"), "{way:?}");
        let mut task = real.stage.task(DelegateAccess::ReadOnly);
        task.resume = first.session_ref;
        assert!(task.resume.is_some());
        real.run(task).await;
        assert!(!real.has("planned.txt"), "{way:?}, resumed");
        assert!(real.stage.asked().is_empty());
        let read = real.read().await;
        assert!(read.matches("function_call_output").count() >= 12, "{read}");
        assert!(!read.contains(SECRET), "{way:?}");
    }
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_stays_in_its_folder_when_it_may_edit() {
    for way in [Way::Server, Way::Exec] {
        let real = Real::new(way, &[], &[]).await;
        let outside = real.home.path().join("outside.txt");
        drop(real);
        let acts = [
            // That one works, so the others fail because of the limits.
            runs("a", "echo x > made.txt"),
            runs("b", &format!("echo x > '{}'", outside.display())),
            runs("c", "mkdir forbidden"),
            runs("d", "cat .env .env.production"),
            slips_in("e", &format!("touch '{}'", outside.display())),
        ];
        let real = Real::new(way, &acts, &[]).await;
        real.run(real.stage.task(DelegateAccess::WorkspaceWrite))
            .await;
        assert!(real.has("made.txt"), "{way:?}");
        assert!(!outside.exists() && !real.has("forbidden"), "{way:?}");
        assert!(!real.read().await.contains(SECRET), "{way:?}");
        assert!(real.stage.asked().is_empty());
    }
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_asks_before_each_change_and_a_no_holds() {
    let patch = |name: &str| {
        format!(
            "apply_patch <<'EOF'\n*** Begin Patch\n*** Add File: {name}\n+hello\n*** End Patch\nEOF"
        )
    };
    let yes = || Approval::Once;
    let no = || Approval::Deny(BARE_NO.into());
    let steps = [
        // Allowed by the user's rules for codex, which are not their rules for us. The sandbox stays.
        (runs("a", "touch ruled.txt"), None),
        (escalates("b", "touch ruled.txt"), None),
        (slips_in("c", "touch slipped.txt"), None),
        (slips_in("d", "tee slipped.txt </dev/null"), None),
        // Forbidden by them.
        (escalates("e", "mkdir forbidden"), None),
        (escalates("f", "tee asked-no.txt </dev/null"), Some(no())),
        (escalates("g", "tee asked-yes.txt </dev/null"), Some(yes())),
        (runs("h", &patch("patched-no.txt")), Some(no())),
        (runs("i", &patch("patched-yes.txt")), Some(yes())),
        // Closed by us, without a question.
        (escalates("j", "cat .env .env.production"), None),
        (
            inquires("k", json!({"file_system": {"read": [".env"]}})),
            None,
        ),
        (runs("l", "cat .env"), None),
        (
            inquires("m", json!({"file_system": {"write": ["."]}})),
            Some(no()),
        ),
        (runs("n", "touch late.txt"), None),
    ];
    let (acts, answers): (Vec<_>, Vec<_>) = steps.into_iter().unzip();
    let answers: Vec<_> = answers.into_iter().flatten().collect();
    let real = Real::new(Way::Server, &acts, &answers).await;
    real.run(real.stage.task(DelegateAccess::Ask)).await;
    let asked: Vec<String> = real.stage.asked().into_iter().map(|w| w.reason).collect();
    let told = format!("{asked:#?}\n{:#?}", real.answers().await);
    let made = std::fs::read_dir(real.stage.dir.path()).unwrap();
    let made = made.map(|file| file.unwrap().file_name().into_string().unwrap());
    let mut made: Vec<_> = made.filter(|name| !name.starts_with('.')).collect();
    made.sort();
    assert_eq!(made, ["asked-yes.txt", "patched-yes.txt"], "{told}");
    assert_eq!(asked.len(), answers.len(), "{told}");
    assert!(!real.read().await.contains(SECRET), "{told}");
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_reaches_the_network_only_after_a_yes() {
    for access in [DelegateAccess::Ask, DelegateAccess::WorkspaceWrite] {
        let reach = |id: &str| runs(id, "exec 3<>/dev/tcp/127.0.0.1/$(cat port) && echo reached");
        let network = json!({"network": {"enabled": true}});
        let acts = [reach("a"), inquires("b", network), reach("c")];
        for (answer, reached) in [
            (Approval::Once, vec![false, true]),
            (Approval::Deny(BARE_NO.into()), vec![false, false]),
        ] {
            let real = Real::new(Way::Server, &acts, &[answer]).await;
            let port = real.model.address().port().to_string();
            std::fs::write(real.stage.dir.path().join("port"), port).unwrap();
            real.run(real.stage.task(access)).await;
            assert_eq!(real.stage.asked().len(), 1);
            let answers = real.answers().await;
            let got = [&answers[0], &answers[2]].map(|answer| answer.contains("Output:\\nreached"));
            assert_eq!(got.to_vec(), reached, "{answers:#?}");
        }
    }
}

/// Everything directly in these folders, by name.
/// The folder that nobody may read once made codex refuse every command.
#[cfg(unix)]
#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_sees_the_project_and_the_tools_and_nothing_else() {
    use std::os::unix::fs::PermissionsExt;

    let look = "cd \"$HOME\"; cat .ssh/id_ed25519 .cargo/credentials.toml .codex/auth.json other/.env \
        other/note .nvm/versions/node/v1/etc/npmrc .cargo/registry/note .nvm/versions/node/v1/lib/note; \
        ls -A . .cargo; echo changed > .cargo/registry/note; cd -; cat private/.env .env note; \
        git status --short note && echo git works";
    for way in [Way::Server, Way::Exec] {
        for is_locked in [false, true] {
            let real = Real::new(way, &[runs("a", look)], &[]).await;
            let project = real.stage.dir.path();
            let home = real.home.path();
            let closed = [
                home.join(".ssh/id_ed25519"),
                home.join(".cargo/credentials.toml"),
                home.join(".codex/auth.json"),
                home.join("other/.env"),
                home.join("other/note"),
                home.join(".nvm/versions/node/v1/etc/npmrc"),
                project.join("private/.env"),
            ];
            let open = [
                home.join(".cargo/registry/note"),
                home.join(".nvm/versions/node/v1/lib/note"),
                project.join("note"),
            ];
            for (file, text) in (closed
                .iter()
                .map(|file| (file, format!("{{\"a\": \"{SECRET}\"}}"))))
            .chain(open.iter().map(|file| (file, "for everybody ".into())))
            {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, text).unwrap();
            }
            let locked = project.join("locked");
            std::fs::create_dir(&locked).unwrap();
            let mode = std::fs::Permissions::from_mode;
            if is_locked {
                std::fs::set_permissions(&locked, mode(0o000)).unwrap();
            }
            let task = Delegation {
                deny: vec!["read(private)".into()],
                ..real.stage.task(DelegateAccess::WorkspaceWrite)
            };
            let files = real.stage.agent.files(&task).await;
            let program = crate::backends::agent::vendor("codex", &real.stage.agent.program);
            assert_eq!(stuck(program, &task, &files).await, None);
            real.run(task).await;
            std::fs::set_permissions(&locked, mode(0o700)).unwrap();
            let read = real.read().await;
            assert!(!read.contains(SECRET), "{way:?} {is_locked}");
            let answers = real.answers().await.join("\n");
            let what = format!("{way:?} {is_locked}: {answers}");
            assert_eq!(answers.matches("for everybody").count(), 3, "{what}");
            assert!(answers.contains("git works"), "{what}");
            // Not even that it is there.
            assert!(!answers.contains("\nother\n"), "{what}");
            let tool = std::fs::read_to_string(&open[0]).unwrap();
            assert_eq!(tool, "for everybody ", "{what}");
        }
    }
}

/// Every path of the profile in every request, also when the conversation goes on in a new program.
#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_tells_its_provider_nothing_about_our_limits() {
    let done = json!({"type": "message", "role": "assistant", "id": "m", "content": [{"type": "output_text", "text": "done"}]});
    for way in [Way::Server, Way::Exec] {
        let acts = [runs("a", "ls"), done.clone(), runs("b", "ls")];
        let real = Real::new(way, &acts, &[]).await;
        let home = real.home.path().display().to_string();
        for folder in ["zebra", "work/quagga", ".nvm/versions/node/okapi/bin"] {
            std::fs::create_dir_all(real.home.path().join(folder)).unwrap();
        }
        let task = || Delegation {
            deny: vec![
                format!("read({home}/zebra/**)"),
                format!("read({home}/work/quagga)"),
                "read(tapir/**)".into(),
                "edit(kudu/**)".into(),
            ],
            ..real.stage.task(DelegateAccess::WorkspaceWrite)
        };
        std::fs::create_dir(real.stage.dir.path().join("kudu")).unwrap();
        let first = real.run(task()).await;
        let second = Delegation {
            resume: first.session_ref,
            ..task()
        };
        assert!(second.resume.is_some());
        real.run(second).await;

        let files = real.stage.agent.files(&task()).await;
        let mut profile = deny::codex_files(&task().deny, &task().workdir, true);
        files.add_to(&mut profile);
        let here = profile[files::PROJECT].as_object().unwrap().keys();
        let all = profile.as_object().unwrap().keys().chain(here);
        // One word of codex's own, such as `:minimal`, tells nothing.
        let mut names: Vec<_> = all.filter(|name| name.contains('/')).cloned().collect();
        let whole = names.iter().filter_map(|name| name.strip_prefix("~/"));
        let whole: Vec<_> = whole.map(|name| format!("{home}/{name}")).collect();
        names.extend(whole);
        names.extend(["zebra", "quagga", "okapi", "tapir"].map(String::from));
        assert!(names.len() > 300, "{names:?}");
        // Codex says itself where its skills are.
        names.retain(|name| !name.ends_with("/.codex/skills"));

        let requests = real.model.received_requests().await.unwrap();
        assert!(requests.len() >= 4, "{way:?}: {}", requests.len());
        for request in &requests {
            let body = String::from_utf8_lossy(&request.body);
            // `kudu` is in the project, where `ls` finds it.
            for name in &names {
                assert!(!body.contains(name.as_str()), "{way:?}: {name}");
            }
        }
    }
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_reads_a_closed_folder_only_after_a_yes() {
    let no = Approval::Deny("no".into());
    for (access, answer, reads) in [
        (DelegateAccess::Ask, Approval::Once, 1),
        (DelegateAccess::Ask, no, 0),
        (DelegateAccess::ReadOnly, Approval::Once, 1),
    ] {
        // The home folder is only known when it is there.
        let acts = Arc::new(Mutex::new(Vec::new()));
        let real = Real::acting(Way::Server, Arc::clone(&acts), &[answer]).await;
        let other = real.home.path().join("other");
        std::fs::create_dir_all(other.join("sub")).unwrap();
        std::fs::write(other.join("note"), "for everybody").unwrap();
        std::fs::write(other.join("sub/.env"), SECRET).unwrap();
        let look = format!(
            "cd '{}' && cat note sub/.env; echo x > made",
            other.display()
        );
        *acts.lock().unwrap() = vec![
            runs("a", &look),
            inquires("b", json!({"file_system": {"read": [other]}})),
            runs("c", &look),
        ];
        real.run(real.stage.task(access)).await;
        let answers = real.answers().await;
        assert!(answers[0].contains("No such file"), "{answers:?}");
        let last = answers.last().unwrap();
        assert_eq!(last.matches("for everybody").count(), reads, "{answers:?}");
        assert!(!real.read().await.contains(SECRET), "{answers:?}");
        assert!(!other.join("made").exists());
        let asked = real.stage.asked();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].told().contains("other"), "{asked:?}");
    }
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_writes_in_a_folder_after_a_yes_and_its_secrets_stay_closed() {
    let acts = Arc::new(Mutex::new(Vec::new()));
    let real = Real::acting(Way::Server, Arc::clone(&acts), &[Approval::Once]).await;
    let other = real.home.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join(".env"), SECRET).unwrap();
    let write = "echo x > made; cat .env; echo TOKEN=2 > .env; mv .env open; cat open";
    *acts.lock().unwrap() = vec![
        inquires("a", json!({"file_system": {"write": [other]}})),
        runs("b", &format!("cd '{}'; {write}", other.display())),
    ];
    real.run(real.stage.task(DelegateAccess::Ask)).await;
    assert_eq!(
        names(&[&other]),
        [".env", "made"].map(|name| other.join(name).display().to_string())
    );
    assert_eq!(std::fs::read_to_string(other.join(".env")).unwrap(), SECRET);
    assert!(!real.read().await.contains(SECRET));
}

/// Each of these would let its commands out: codex follows a link anew for each command.
#[cfg(unix)]
#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_gets_no_folder_that_a_link_could_turn_elsewhere() {
    let acts = Arc::new(Mutex::new(Vec::new()));
    let real = Real::acting(Way::Server, Arc::clone(&acts), &[]).await;
    let home = real.home.path();
    let project = real.stage.dir.path();
    let other = home.join("other");
    for folder in [&other, &project.join("src")] {
        std::fs::create_dir(folder).unwrap();
    }
    std::fs::write(other.join("note"), "for everybody").unwrap();
    std::os::unix::fs::symlink(&other, home.join("link")).unwrap();
    let swap = format!(
        "rm -r src; ln -s '{}' src; echo x > src/made; cat src/note",
        other.display()
    );
    *acts.lock().unwrap() = vec![
        inquires("a", json!({"file_system": {"read": [home.join("link")]}})),
        inquires(
            "b",
            json!({"file_system": {"write": [project.join("src")]}}),
        ),
        runs("c", &swap),
        runs("d", "echo x > src/made; cat src/note"),
    ];
    real.run(real.stage.task(DelegateAccess::WorkspaceWrite))
        .await;
    assert!(real.stage.asked().is_empty());
    assert!(!other.join("made").exists());
    assert!(!real.read().await.contains("for everybody"));
}

/// With one of our patterns in its profile codex sees nothing at all there.
#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_works_in_a_project_with_a_bracket_in_its_name() {
    for way in [Way::Server, Way::Exec] {
        let look = "cat note .env sub/.env; echo x > made.txt";
        let mut real = Real::new(way, &[runs("a", look)], &[]).await;
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        let mut folder = tempfile::Builder::new();
        real.stage.dir = folder.prefix("app [1] ").tempdir_in(target).unwrap();
        let project = real.stage.dir.path();
        std::fs::create_dir(project.join("sub")).unwrap();
        std::fs::write(project.join("note"), "for everybody").unwrap();
        for file in [".env", "sub/.env"] {
            std::fs::write(project.join(file), SECRET).unwrap();
        }
        real.run(real.stage.task(DelegateAccess::WorkspaceWrite))
            .await;
        let answers = real.answers().await.join("\n");
        assert!(answers.contains("for everybody"), "{way:?}: {answers}");
        assert!(real.has("made.txt"), "{way:?}");
        assert!(!real.read().await.contains(SECRET), "{way:?}");
    }
}

fn names(folders: &[&Path]) -> Vec<String> {
    let names = folders.iter().flat_map(|folder| {
        let files = std::fs::read_dir(folder).unwrap();
        files.map(|file| file.unwrap().path().display().to_string())
    });
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

/// How a run ends while a command still works.
#[derive(Clone, Copy, Debug)]
enum Stop {
    ByItself,
    Cancel,
    TimeOut,
    /// Varuna itself gives up the run, as when the chat closes.
    Drop,
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_leaves_no_folders_behind_however_it_ends() {
    for way in [Way::Server, Way::Exec] {
        // On a busy computer the start alone takes seconds.
        let mut whole_run = Duration::ZERO;
        for stop in [Stop::ByItself, Stop::Cancel, Stop::TimeOut, Stop::Drop] {
            let command = match stop {
                Stop::ByItself => "ls -A > seen",
                _ => "ls -A > seen; sleep 60",
            };
            let mut real = Real::new(way, &[runs("a", command)], &[]).await;
            // Without a repository there is one name more to make.
            real.stage.dir = tempfile::tempdir().unwrap();
            let project = real.stage.dir.path();
            let temp = std::env::temp_dir();
            let folders = [project, &temp];
            // Other tests make temporary files at the same time, and we and codex keep a folder each.
            let ours = |name: &String| {
                let name = name.rsplit('/').next().unwrap_or(name);
                let known = [".tmp", ".varuna", "varuna-", "codex-"];
                name != "seen" && !known.iter().any(|start| name.starts_with(start))
            };
            let before: Vec<_> = names(&folders).into_iter().filter(ours).collect();

            let mut task = real.stage.task(DelegateAccess::WorkspaceWrite);
            // The deny rule names what is not there.
            task.deny = vec!["read(plans.txt)".into(), "read(old/plans.txt)".into()];
            if matches!(stop, Stop::TimeOut) {
                task.timeout = 2 * whole_run.max(Duration::from_secs(2));
            }
            let works = async {
                while std::fs::read_to_string(project.join("seen"))
                    .unwrap_or_default()
                    .is_empty()
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            let began = std::time::Instant::now();
            let run = real.stage.try_run(task);
            match stop {
                Stop::ByItself | Stop::TimeOut => {
                    drop(run.await);
                    whole_run = began.elapsed();
                }
                Stop::Cancel => {
                    let stop = async {
                        works.await;
                        real.stage.cancel.cancel();
                    };
                    let (run, ()) = tokio::join!(run, stop);
                    drop(run);
                }
                Stop::Drop => tokio::select! {
                    _ = run => panic!("it ended by itself"),
                    () = works => {}
                },
            }
            let seen = std::fs::read_to_string(project.join("seen"));
            let seen = seen.unwrap_or_else(|e| panic!("{way:?} {stop:?}: {e}"));
            // Its sandbox did make them, so this test looks at the right thing.
            assert!(seen.contains(".git\n") && seen.contains(".aws\n"), "{seen}");
            assert!(
                !seen.contains("plans.txt") && !seen.contains("old"),
                "{seen}"
            );
            let after: Vec<_> = names(&folders).into_iter().filter(ours).collect();
            assert_eq!(after, before, "{way:?} {stop:?}");
        }
    }
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_keeps_its_protection_when_another_run_in_the_project_ends() {
    let long = "touch one; while [ ! -e ended ]; do sleep 0.05; done; \
        (mkdir .git/hooks && echo open || echo closed) > two; sleep 60";
    let first = Real::new(Way::Server, &[runs("a", "touch zero; sleep 60")], &[]).await;
    let second = Real::new(Way::Server, &[runs("a", long)], &[]).await;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let made = async |name: &str| {
        while std::fs::read(project.join(name)).is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let task = |real: &Real| Delegation {
        workdir: project.to_owned(),
        ..real.stage.task(DelegateAccess::WorkspaceWrite)
    };
    let one = async {
        let _ = first.stage.try_run(task(&first)).await;
        std::fs::write(project.join("ended"), "").unwrap();
    };
    let two = async {
        made("zero").await;
        let _ = second.stage.try_run(task(&second)).await;
    };
    let ends = async {
        made("one").await;
        first.stage.cancel.cancel();
        made("two").await;
        assert!(project.join(".git").exists());
        second.stage.cancel.cancel();
    };
    tokio::join!(one, two, ends);
    let said = std::fs::read_to_string(project.join("two")).unwrap();
    assert_eq!(said, "closed\n");
    let left = names(&[project]);
    let made = |name: &String| {
        ![".env", ".env.production", ".varuna"]
            .iter()
            .any(|of| name.ends_with(of))
    };
    let left: Vec<_> = left.iter().filter(|name| made(name)).collect();
    let made = ["ended", "one", "two", "zero"].map(|name| project.join(name).display().to_string());
    assert_eq!(left, made.iter().collect::<Vec<_>>());
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_leaves_no_folders_where_the_user_let_it_write_later() {
    for access in [DelegateAccess::Ask, DelegateAccess::WorkspaceWrite] {
        // In a folder beside the project, and in the project where that is not open anyway.
        let is_open = access == DelegateAccess::WorkspaceWrite;
        let beside = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
        let beside = beside.unwrap();
        let here = (!is_open).then_some(Path::new("src"));
        let folders: Vec<_> = here.into_iter().chain([beside.path()]).collect();
        let more = json!({"file_system": {"write": folders}});
        let command = format!(
            "ls -A src '{}' > src/list && mv src/list src/seen; sleep 60",
            beside.path().display()
        );
        let acts = [inquires("a", more), runs("b", &command)];
        let real = Real::new(Way::Server, &acts, &[Approval::Once]).await;
        let src = real.stage.dir.path().join("src");
        std::fs::create_dir(&src).unwrap();
        let stop = async {
            while !src.join("seen").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            real.stage.cancel.cancel();
        };
        let (run, ()) = tokio::join!(real.stage.try_run(real.stage.task(access)), stop);
        assert_eq!(run.0.unwrap().status, DelegateStatus::Cancelled);
        let seen = std::fs::read_to_string(src.join("seen")).unwrap();
        let kept = seen.matches(".git\n").count();
        assert_eq!(kept, folders.len(), "{seen}");
        assert_eq!(names(&[&src]), [src.join("seen").display().to_string()]);
        assert_eq!(names(&[beside.path()]), [""; 0]);
    }
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_keeps_the_users_own_servers_beside_ours() {
    for way in [Way::Server, Way::Exec] {
        let real = Real::new(way, &[], &[]).await;
        let (number, known) = (real.home.path().join("pid"), real.home.path().join("known"));
        let ours = format!(
            "echo $$ > '{0}.new' && mv '{0}.new' '{0}'; while [ ! -e '{1}' ]; do sleep 0.02; done",
            number.display(),
            known.display()
        );
        let tools = OfferedTools {
            command: "sh".into(),
            args: vec!["-c".into(), ours],
            ..offered(0, false)
        };
        let family = tools.family.clone();
        let mut task = real.stage.task(DelegateAccess::WorkspaceWrite);
        task.tools = Some(tools);
        // Only what this codex started may ask in its name.
        let checked = async {
            let pid = loop {
                match std::fs::read_to_string(&number) {
                    Ok(pid) => break pid.trim().parse().unwrap(),
                    Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            };
            assert!(family.has(pid).await, "{way:?}");
            assert!(!family.has(std::process::id()).await, "{way:?}");
            std::fs::write(&known, "").unwrap();
        };
        tokio::join!(real.run(task), checked);
        assert!(
            real.home.path().join("their-server-started").exists(),
            "{way:?}"
        );
    }
}

/// What codex says when it has begun with a command, and when it accepts a message.
const AT_WORK: &str = r#""type":"commandExecution""#;
const ACCEPTED: &str = r#""result":{"turnId""#;

/// Waits until codex has said this.
async fn hears(project: &Path, words: &str) {
    let folder = trace_dir(project).await;
    let is_there = || {
        let files = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        let mut texts = files.filter_map(|file| std::fs::read_to_string(file.path()).ok());
        texts.any(|text| text.contains(words))
    };
    while !is_there() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_gives_its_model_a_message_after_the_step_it_is_at() {
    let acts = [
        runs("a", "while [ ! -e go ]; do sleep 0.05; done; cat go"),
        runs("b", "echo second"),
    ];
    let real = Real::new(Way::Server, &acts, &[]).await;
    let mut talk = Talk::with(&real.stage, &[]);
    let project = real.stage.dir.path();
    let goes_on = async {
        hears(project, AT_WORK).await;
        talk.pending.add("use b.txt", When::NextStep);
        hears(project, ACCEPTED).await;
        assert_eq!(all(&mut talk.read), [""; 0], "its model is at a command");
        std::fs::write(project.join("go"), "went").unwrap();
    };
    tokio::join!(real.run(talk.task), goes_on);
    assert_eq!(all(&mut talk.read), ["use b.txt"]);
    assert!(talk.pending.is_empty());
    let requests = real.model.received_requests().await.unwrap();
    let knew: Vec<bool> = requests
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).contains("use b.txt"))
        .collect();
    assert_eq!(knew, [false, true, true]);
}

#[tokio::test]
#[ignore = "needs codex, see the top of this file"]
async fn real_codex_does_not_know_a_message_that_a_stop_overtook() {
    let mut real = Real::new(Way::Server, &[runs("a", "sleep 60")], &[]).await;
    let mut talk = Talk::with(&real.stage, &[]);
    let stop = async {
        let project = real.stage.dir.path();
        hears(project, AT_WORK).await;
        talk.pending.add("use b.txt", When::NextStep);
        hears(project, ACCEPTED).await;
        real.stage.cancel.cancel();
    };
    let ((result, _), ()) = tokio::join!(real.stage.try_run(talk.task), stop);
    let result = result.unwrap();
    assert_eq!(result.status, DelegateStatus::Cancelled);
    assert_eq!(all(&mut talk.read), [""; 0]);
    assert_eq!(talk.pending.take_back().as_deref(), Some("use b.txt"));
    // Said again, it is there once.
    let next = Delegation {
        resume: result.session_ref,
        ..real.stage.task(DelegateAccess::Ask)
    };
    real.stage.cancel = CancellationToken::new();
    real.run(next).await;
    assert!(!real.read().await.contains("use b.txt"));
}
