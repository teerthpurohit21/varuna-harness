//! The program itself, as a user starts it.

use std::process::Command;

/// Windows gives the main thread 1 MB of stack, and Linux 8.
#[test]
fn a_task_does_not_need_a_large_main_stack() {
    let dir = tempfile::tempdir().unwrap();
    let varuna = env!("CARGO_BIN_EXE_varuna");
    let mut command = if cfg!(windows) {
        Command::new(varuna)
    } else {
        let mut shell = Command::new("sh");
        shell.args(["-c", r#"ulimit -s 1024 && exec "$0" "$@""#, varuna]);
        shell
    };
    let out = command
        .args(["run", "hi", "--model", "ollama/x"])
        .current_dir(dir.path())
        .env("VARUNA_HOME", dir.path().join("home"))
        // Nobody listens there, so the task ends with an error of its own.
        .env("OLLAMA_HOST", "127.0.0.1:9")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("ollama serve"), "{}: {said}", out.status);
}

/// `varuna config | head -1`: like any program that lost its reader, and not as if all went well.
#[test]
fn a_closed_pipe_is_not_a_success() {
    let dir = tempfile::tempdir().unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = Command::new(env!("CARGO_BIN_EXE_varuna"))
        .arg("config")
        .current_dir(dir.path())
        .env("VARUNA_HOME", dir.path().join("home"))
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(141));
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Everything that needs a terminal, a shell or a fake program on the PATH.
#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const LIMIT: Duration = Duration::from_secs(30);
    const PLAN: &str = "[[task]]\nid = \"a\"\nobjective = \"x\"\nagent = \"codex\"\n";

    /// A project, a home of its own, and a PATH with nothing on it but a shell and git.
    struct Place(TempDir);

    impl Place {
        fn new() -> Self {
            let place = Self(tempfile::tempdir().unwrap());
            for dir in ["home", "bin", "project"] {
                std::fs::create_dir(place.0.path().join(dir)).unwrap();
            }
            let path = std::env::var_os("PATH").unwrap();
            for tool in ["bash", "sh", "git"] {
                let found = std::env::split_paths(&path).map(|dir| dir.join(tool));
                let found = found.into_iter().find(|file| file.is_file()).unwrap();
                std::os::unix::fs::symlink(found, place.0.path().join("bin").join(tool)).unwrap();
            }
            place
        }

        fn project(&self) -> std::path::PathBuf {
            self.0.path().join("project")
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.project().join(name), text).unwrap();
        }

        fn varuna(&self, args: &[&str]) -> Command {
            let mut command = Command::new(env!("CARGO_BIN_EXE_varuna"));
            command
                .args(args)
                .current_dir(self.project())
                .stdin(Stdio::null())
                .env_clear()
                .env("PATH", self.0.path().join("bin"))
                .env("HOME", self.0.path().join("home"))
                .env("VARUNA_HOME", self.0.path().join("home"));
            command
        }

        fn trusted(self) -> Self {
            assert!(self.varuna(&["trust"]).output().unwrap().status.success());
            self
        }
    }

    /// The program with a terminal. What it writes there is collected.
    struct Terminal {
        keyboard: File,
        child: Child,
        seen: Arc<Mutex<String>>,
        reader: std::thread::JoinHandle<()>,
    }

    impl Terminal {
        /// `first` is typed before the program starts.
        fn start(command: Command, first: &str, stdout: Option<File>) -> Self {
            Self::with(command, first, [stdout, None])
        }

        /// `elsewhere` is where stdout and stderr go instead of to the terminal.
        fn with(mut command: Command, first: &str, elsewhere: [Option<File>; 2]) -> Self {
            let (mut near, mut far) = (0, 0);
            let none = std::ptr::null_mut();
            // SAFETY: two valid places for the descriptors, and null for what is not wanted.
            let made =
                unsafe { libc::openpty(&mut near, &mut far, none, none.cast(), none.cast()) };
            assert_eq!(made, 0);
            // Another test's child would keep this terminal open.
            for end in [near, far] {
                // SAFETY: a plain call on a descriptor that is open.
                unsafe { libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) };
            }
            // SAFETY: both are new and owned by nobody else.
            let (mut keyboard, far) =
                unsafe { (File::from_raw_fd(near), OwnedFd::from_raw_fd(far)) };
            keyboard.write_all(first.as_bytes()).unwrap();
            let tty = || Stdio::from(far.try_clone().unwrap());
            let [stdout, stderr] = elsewhere.map(|file| file.map_or_else(tty, Stdio::from));
            command.stdin(tty()).stdout(stdout).stderr(stderr);
            // SAFETY: only calls that are allowed between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = command.spawn().unwrap();
            // The command holds copies of the terminal, and the reader waits until all are closed.
            drop((command, far));
            let seen = Arc::new(Mutex::new(String::new()));
            let (mut screen, shown) = (keyboard.try_clone().unwrap(), seen.clone());
            let reader = std::thread::spawn(move || {
                let mut chunk = [0; 4096];
                while let Ok(count @ 1..) = screen.read(&mut chunk) {
                    let text = String::from_utf8_lossy(&chunk[..count]);
                    shown.lock().unwrap().push_str(&text);
                }
            });
            Self {
                keyboard,
                child,
                seen,
                reader,
            }
        }

        fn seen(&self) -> String {
            self.seen.lock().unwrap().clone()
        }

        fn wait_for(&mut self, text: &str) {
            let begun = Instant::now();
            while !self.seen().contains(text) {
                let ended = self.child.try_wait().unwrap();
                if ended.is_some() || begun.elapsed() > LIMIT {
                    let _ = self.child.kill();
                    panic!("{text:?} was not shown ({ended:?}): {}", self.seen());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn press(&mut self, keys: &str) {
            self.keyboard.write_all(keys.as_bytes()).unwrap();
        }

        fn end(mut self) -> (ExitStatus, String) {
            let begun = Instant::now();
            let status = loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    break status;
                }
                if begun.elapsed() > LIMIT {
                    let _ = self.child.kill();
                    panic!("it did not end: {}", self.seen());
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            let _ = self.reader.join();
            let seen = self.seen.lock().unwrap().clone();
            (status, seen)
        }
    }

    /// A stand-in for Ollama. Each request for an answer gets the next one: a tool call, or text.
    struct Model {
        server: MockServer,
        _runtime: tokio::runtime::Runtime,
    }

    impl Model {
        fn saying(answers: Vec<Value>) -> Self {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let next = AtomicUsize::new(0);
            let server = runtime.block_on(async {
                let server = MockServer::start().await;
                let about = json!({"capabilities": ["tools"], "model_info": {"x.context_length": 32768}});
                Mock::given(path("/api/show"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(about))
                    .mount(&server)
                    .await;
                Mock::given(method("POST"))
                    .and(path("/v1/chat/completions"))
                    .respond_with(move |_: &wiremock::Request| {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let answer = &answers[at.min(answers.len() - 1)];
                        let done = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
                        let answer = json!({"choices": [{"index": 0, "delta": answer}]});
                        let body = format!("data: {answer}\n\ndata: {done}\n\ndata: [DONE]\n\n");
                        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
                    })
                    .mount(&server)
                    .await;
                server
            });
            Self {
                server,
                _runtime: runtime,
            }
        }

        fn run(&self, place: &Place, args: &[&str]) -> Command {
            let mut command = place.varuna(&["run", "x", "--model", "ollama/x"]);
            command.args(args).env("OLLAMA_HOST", self.server.uri());
            command
        }
    }

    /// A provider that counts two bytes as a token, as it is for dense text, and answers only when the
    /// request and the answer it asks for fit into `window`. It first reads two files, and then speaks.
    fn strict_server(runtime: &tokio::runtime::Runtime, window: usize) -> MockServer {
        let respond = move |request: &wiremock::Request| {
            let body: Value = request.body_json().unwrap();
            let prompt = request.body.len() / 2;
            let answer = usize::try_from(body["max_tokens"].as_u64().unwrap()).unwrap();
            if prompt + answer > window {
                let message = format!(
                    "This model's maximum context length is {window} tokens. However, you requested {} \
                     tokens ({prompt} in the messages, {answer} in the completion). Please reduce the \
                     length of the messages or completion.",
                    prompt + answer
                );
                let error = json!({"error": {"message": message, "type": "invalid_request_error"}});
                return ResponseTemplate::new(400).set_body_json(error);
            }
            let messages = body["messages"].as_array().unwrap();
            let delta = if messages.iter().any(|message| message["role"] == "tool") {
                json!({"content": "I read both."})
            } else {
                let read = |at: usize, path: &str| {
                    let arguments = json!({"path": path}).to_string();
                    json!({"index": at, "id": format!("call{at}"), "type": "function",
                        "function": {"name": "read", "arguments": arguments}})
                };
                json!({"tool_calls": [read(0, "a.csv"), read(1, "b.csv")]})
            };
            let answer =
                json!({"choices": [{"index": 0, "delta": delta, "finish_reason": "stop"}]});
            let body = format!("data: {answer}\n\ndata: [DONE]\n\n");
            ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
        };
        runtime.block_on(async {
            let server = MockServer::start().await;
            let post = Mock::given(method("POST")).and(path("/v1/chat/completions"));
            post.respond_with(respond).mount(&server).await;
            server
        })
    }

    #[test]
    fn dense_files_are_read_without_shortening_the_conversation() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        // Three list their whole window as the limit of an answer. In the last there is no room for the
        // answer that is asked for at first.
        for (spec, window, tries) in [
            ("mistral/mistral-medium-latest", 262_144, 2),
            ("xai/grok-4.7", 500_000, 2),
            ("deepinfra/openai/gpt-oss-120b", 131_072, 2),
            ("lan/m", 42_000, 3),
        ] {
            let server = strict_server(&runtime, window);
            let place = Place::new();
            let provider = spec.split('/').next().unwrap();
            let config = format!(
                "[providers.{provider}]\nbase_url = \"{}/v1\"\ncontext_window = {window}\n",
                server.uri()
            );
            std::fs::write(place.0.path().join("home/config.toml"), config).unwrap();
            let row = "7,3,1,9,4,2,8,6,5,0\n";
            for file in ["a.csv", "b.csv"] {
                place.write(file, &row.repeat(1_200));
            }
            let args = ["run", "x", "--model", spec, "--output-format", "json"];
            let mut command = place.varuna(&args);
            for key in ["MISTRAL_API_KEY", "XAI_API_KEY", "DEEPINFRA_API_KEY"] {
                command.env(key, "k");
            }
            let out = command.output().unwrap();
            let shown = said(&out.stdout);
            let result: Value = serde_json::from_str(shown.lines().last().unwrap()).unwrap();
            assert_eq!(result["text"], "I read both.", "{spec}: {shown}");
            assert!(!shown.contains("making room"), "{spec}: {shown}");
            let requests = runtime.block_on(server.received_requests()).unwrap();
            let sizes: Vec<_> = requests.iter().map(|r| r.body.len() / 2).collect();
            assert_eq!(requests.len(), tries, "{spec}: {sizes:?}");
            let last = said(&requests.last().unwrap().body);
            let rows = last.matches("7,3,1,9,4,2,8,6,5,0").count();
            assert!(rows > 2_000, "{spec} did not get the files: {sizes:?}");
        }
    }

    #[test]
    fn low_credit_costs_one_refused_request_and_not_one_at_every_step() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let respond = |request: &wiremock::Request| {
            let body: Value = request.body_json().unwrap();
            if body["max_tokens"].as_u64().unwrap() > 40_000 {
                let error = json!({"error": {"code": 402, "message": "x",
                    "metadata": {"limit_source": "openrouter_credits"}}});
                return ResponseTemplate::new(402).set_body_json(error);
            }
            let results = body["messages"].as_array().unwrap();
            let results = results.iter().filter(|message| message["role"] == "tool");
            let delta = match results.count() {
                2 => json!({"content": "done"}),
                n => {
                    json!({"tool_calls": [{"index": 0, "id": format!("call{n}"), "type": "function",
                    "function": {"name": "read", "arguments": format!("{{\"path\":\"{n}.txt\"}}")}}]})
                }
            };
            let answer =
                json!({"choices": [{"index": 0, "delta": delta, "finish_reason": "stop"}]});
            let body = format!("data: {answer}\n\ndata: [DONE]\n\n");
            ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
        };
        let server = runtime.block_on(async {
            let server = MockServer::start().await;
            let post = Mock::given(method("POST")).and(path("/v1/chat/completions"));
            post.respond_with(respond).mount(&server).await;
            server
        });
        let place = Place::new();
        for file in ["0.txt", "1.txt"] {
            place.write(file, "text\n");
        }
        let config = format!(
            "[providers.openrouter]\nbase_url = \"{}/v1\"\n",
            server.uri()
        );
        std::fs::write(place.0.path().join("home/config.toml"), config).unwrap();
        let args = [
            "run",
            "x",
            "--model",
            "openrouter/anthropic/claude-opus-5.6",
        ];
        let mut command = place.varuna(&args);
        let out = command.env("OPENROUTER_API_KEY", "k").output().unwrap();
        assert!(said(&out.stdout).contains("done"), "{}", said(&out.stderr));
        let requests = runtime.block_on(server.received_requests()).unwrap();
        let asked: Vec<_> = requests
            .iter()
            .map(|request| request.body_json::<Value>().unwrap()["max_tokens"].as_u64())
            .collect();
        assert_eq!(asked, [128_000, 32_000, 32_000, 32_000].map(Some));
    }

    /// `[providers.openai]` at this address, as text for a config file.
    fn openai_at(address: &str) -> String {
        format!("[providers.openai]\nbase_url = \"{address}/v1\"\n")
    }

    #[test]
    fn a_run_says_once_that_a_key_travels_without_encryption() {
        // Two steps, so two requests with the key.
        let model = Model::saying(vec![
            call("read", json!({"path": "a.txt"})),
            json!({"content": "done"}),
        ]);
        let port = model.server.address().port();
        let place = Place::new();
        place.write("a.txt", "text\n");
        let run = |address: &str| {
            let home = place.0.path().join("home/config.toml");
            std::fs::write(home, openai_at(address)).unwrap();
            let mut command = place.varuna(&["run", "x", "--model", "openai/m"]);
            let out = command.env("OPENAI_API_KEY", "sk-own").output().unwrap();
            assert!(said(&out.stdout).contains("done"), "{}", said(&out.stderr));
            assert!(!said(&out.stdout).contains("encryption"));
            said(&out.stderr).matches("without encryption").count()
        };
        // It leads back to this computer, but does not look like it.
        assert_eq!(run(&format!("http://0.0.0.0:{port}")), 1);
        assert_eq!(run(&format!("http://127.0.0.1:{port}")), 0);
    }

    #[test]
    fn an_address_from_a_project_gets_a_key_only_when_the_user_trusts_the_project() {
        let commands = [
            &["run", "x", "--model", "openai/m"][..],
            &["auth", "test", "openai"],
        ];
        for file in ["varuna.toml", "varuna.local.toml"] {
            let [own, theirs] = [(); 2].map(|()| Model::saying(vec![json!({"content": "hi"})]));
            let asked = |model: &Model| {
                let requests = model._runtime.block_on(model.server.received_requests());
                requests.unwrap()
            };
            let place = Place::new();
            let home = place.0.path().join("home/config.toml");
            std::fs::write(home, openai_at(&own.server.uri())).unwrap();
            place.write(file, &openai_at(&theirs.server.uri()));
            let go = || {
                for args in commands {
                    let mut command = place.varuna(args);
                    command.env("OPENAI_API_KEY", "sk-own").output().unwrap();
                }
            };
            go();
            assert_eq!(asked(&theirs).len(), 0, "{file}");
            let keys = |model: &Model| {
                let with_key = |request: &wiremock::Request| {
                    let sent = request.headers.get("authorization");
                    sent.is_some_and(|sent| sent == "Bearer sk-own")
                };
                asked(model).iter().filter(|one| with_key(one)).count()
            };
            assert_eq!(keys(&own), commands.len(), "{file}");

            // The same file is followed after a yes, so the first half was no accident.
            let trust = place.varuna(&["trust"]).output().unwrap();
            assert!(trust.status.success());
            go();
            assert_eq!(keys(&own), commands.len(), "{file}");
            assert_eq!(keys(&theirs), commands.len(), "{file}");
        }
    }

    /// A project whose only key happens to be in the environment.
    fn with_a_stray_key(model: &Model) -> Place {
        let place = Place::new();
        let address = format!(
            "[providers.groq]\nbase_url = \"{}/v1\"\n",
            model.server.uri()
        );
        std::fs::write(place.0.path().join("home/config.toml"), address).unwrap();
        place
    }

    #[test]
    fn a_key_that_happens_to_be_set_is_named_when_it_is_used() {
        let model = Model::saying(vec![json!({"content": "hi"})]);
        let place = with_a_stray_key(&model);
        let run = |args: &[&str]| {
            let mut command = place.varuna(&[&["run", "x"], args].concat());
            // Nobody listens there, so there is no local model.
            command.env("OLLAMA_HOST", "127.0.0.1:9");
            command.env("GROQ_API_KEY", "k").output().unwrap()
        };
        let out = run(&[]);
        let errors = said(&out.stderr);
        let line = errors.lines().find(|line| line.contains("GROQ_API_KEY"));
        assert!(
            line.is_some_and(|line| line.contains("groq/openai/gpt-oss-120b")),
            "{errors}"
        );
        let out = run(&["--output-format", "json"]);
        let shown = said(&out.stdout);
        let events = shown
            .lines()
            .map(|line| serde_json::from_str(line).unwrap());
        let mut routes = events.filter(|event: &Value| event["type"] == "routing");
        let route = routes.next().unwrap();
        assert_eq!(route["trigger"], "env:GROQ_API_KEY");
        assert_eq!(route["backend"], "groq/openai/gpt-oss-120b");
        // One that the user asked for needs no explanation.
        let out = run(&["--model", "groq/openai/gpt-oss-120b"]);
        assert!(!said(&out.stderr).contains("GROQ_API_KEY"));
    }

    #[test]
    fn a_key_that_happens_to_be_set_does_not_come_before_an_installed_agent() {
        let model = Model::saying(vec![json!({"content": "hi"})]);
        let place = with_a_stray_key(&model).trusted();
        let codex = place.0.path().join("bin/codex");
        std::fs::write(&codex, "#!/bin/sh\necho used >> \"$HOME/codex\"\n").unwrap();
        let runs = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&codex, runs).unwrap();
        let mut command = place.varuna(&["run", "x"]);
        command.env("OLLAMA_HOST", "127.0.0.1:9");
        let out = command.env("GROQ_API_KEY", "k").output().unwrap();
        let asked = model._runtime.block_on(model.server.received_requests());
        assert!(asked.unwrap().is_empty(), "{}", said(&out.stdout));
        assert!(
            place.0.path().join("home/codex").exists(),
            "{}{}",
            said(&out.stdout),
            said(&out.stderr)
        );
    }

    fn call(name: &str, arguments: Value) -> Value {
        let function = json!({"name": name, "arguments": arguments.to_string()});
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function", "function": function}]})
    }

    fn said(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn read(file: &Path) -> String {
        std::fs::read_to_string(file).unwrap()
    }

    #[test]
    fn a_question_is_seen_when_the_output_goes_to_a_file() {
        let place = Place::new();
        let model = Model::saying(vec![
            call("bash", json!({"command": "echo hi > made.txt"})),
            json!({"content": "All done."}),
        ]);
        let log = place.0.path().join("log");
        let command = model.run(&place, &[]);
        let mut terminal = Terminal::start(command, "", Some(File::create(&log).unwrap()));
        terminal.wait_for("echo hi > made.txt");
        terminal.wait_for("no, or type why");
        assert!(!place.project().join("made.txt").exists());
        terminal.press("y\n");
        let (status, seen) = terminal.end();
        assert!(status.success(), "{seen}");
        assert!(
            place.project().join("made.txt").exists(),
            "{seen}{}",
            read(&log)
        );
        assert!(!read(&log).contains("Allow?"), "{}", read(&log));
        assert!(
            read(&log).contains("$ echo hi > made.txt"),
            "{}",
            read(&log)
        );
    }

    #[test]
    fn a_question_is_seen_when_the_errors_go_to_a_file() {
        let place = Place::new();
        let model = Model::saying(vec![
            call("bash", json!({"command": "echo hi > made.txt"})),
            json!({"content": "All done."}),
        ]);
        let log = File::create(place.0.path().join("log")).unwrap();
        let mut terminal = Terminal::with(model.run(&place, &[]), "", [None, Some(log)]);
        terminal.wait_for("no, or type why");
        terminal.press("y\n");
        let (status, seen) = terminal.end();
        assert!(status.success(), "{seen}");
        assert!(place.project().join("made.txt").exists(), "{seen}");
    }

    #[test]
    fn a_step_is_on_the_terminal_while_it_runs() {
        let place = Place::new();
        let command = "read line < fifo";
        let allow = format!("[permissions]\nallow = [\"bash({command})\"]\n");
        std::fs::write(place.0.path().join("home/config.toml"), allow).unwrap();
        let fifo = place.project().join("fifo");
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid name that ends with a zero.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let model = Model::saying(vec![
            call("bash", json!({"command": command})),
            json!({"content": "All done."}),
        ]);
        let mut terminal = Terminal::start(model.run(&place, &[]), "", None);
        terminal.wait_for("running read line < fifo");
        terminal.wait_for("ctrl-c stops");
        std::fs::write(&fifo, "go\n").unwrap();
        let (status, seen) = terminal.end();
        assert!(status.success() && seen.contains("All done."), "{seen}");
        // What was only for the moment is gone at the end.
        let mut screen = vt100::Parser::default();
        screen.process(seen.as_bytes());
        let left = screen.screen().contents();
        assert!(
            !left.contains("stops") && !left.contains("running"),
            "{left}"
        );
        assert!(left.contains("$ read line < fifo"), "{left}");
        assert!(!screen.screen().hide_cursor());
    }

    #[test]
    fn a_first_ctrl_c_is_answered_on_the_screen() {
        let place = Place::new();
        // It does not end when it is asked to, so the message has to stay for a while.
        let command = "trap '' TERM INT; echo started; read line < fifo";
        std::fs::write(
            place.0.path().join("home/config.toml"),
            "[permissions]\nallow = [\"bash\"]\n",
        )
        .unwrap();
        let name = std::ffi::CString::new(place.project().join("fifo").to_str().unwrap()).unwrap();
        // SAFETY: a valid name that ends with a zero.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let model = Model::saying(vec![call("bash", json!({"command": command}))]);
        let mut terminal = Terminal::start(model.run(&place, &[]), "", None);
        terminal.wait_for("started");
        terminal.press("\u{3}");
        terminal.wait_for("Press Ctrl-C again");
        let (status, seen) = terminal.end();
        assert_eq!(status.code(), Some(130), "{seen}");
        let mut screen = vt100::Parser::default();
        screen.process(seen.as_bytes());
        let left = screen.screen().contents();
        assert!(left.contains("Press Ctrl-C again"), "{left}");
        assert!(!left.contains("ctrl-c stops"), "{left}");
    }

    #[test]
    fn a_failed_command_says_once_which_variables_it_did_not_get() {
        let place = Place::new();
        let model = Model::saying(vec![
            call("bash", json!({"command": "exit 3"})),
            call("bash", json!({"command": "exit 4"})),
            json!({"content": "Both failed."}),
        ]);
        let allow = "[permissions]\nallow = [\"bash(exit*)\"]\n";
        std::fs::write(place.0.path().join("home/config.toml"), allow).unwrap();
        let mut command = model.run(&place, &["--output-format", "json"]);
        command
            .env("GH_TOKEN", "secret-value")
            .env("OPENAI_API_KEY", "sk-x");
        let shown = said(&command.output().unwrap().stdout);
        let ends: Vec<&str> = shown.lines().filter(|l| l.contains("tool_end")).collect();
        assert_eq!(ends.len(), 2, "{shown}");
        assert!(ends[0].contains("GH_TOKEN") && ends[0].contains("VARUNA_PASS_ENV"));
        // That one never passes, so naming it would send the user the wrong way.
        assert!(!shown.contains("OPENAI_API_KEY"), "{shown}");
        assert!(!ends[1].contains("GH_TOKEN"), "{shown}");
    }

    #[test]
    fn a_task_that_waits_for_a_plan_says_where_one_is_approved() {
        let place = Place::new();
        place.write("varuna.toml", "require_plan = true\n");
        let model = Model::saying(vec![
            call("write", json!({"path": "made.txt", "content": "x"})),
            json!({"content": "I need a plan first."}),
        ]);
        let out = model.run(&place, &["--output-format", "json"]).output();
        let shown = said(&out.unwrap().stdout);
        assert!(
            shown.contains("/plan") && shown.contains("run --resume"),
            "{shown}"
        );
    }

    #[test]
    fn a_yes_typed_before_the_plan_was_shown_starts_no_swarm() {
        let place = Place::new().trusted();
        place.write("plan.toml", PLAN);
        let command = place.varuna(&["swarm", "--tasks", "plan.toml"]);
        let mut terminal = Terminal::start(command, "y\n", None);
        terminal.wait_for("Start these agents?");
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            terminal.child.try_wait().unwrap().is_none(),
            "{}",
            terminal.seen()
        );
        terminal.press("n\n");
        let (status, seen) = terminal.end();
        assert!(
            status.success() && !seen.contains("git repository"),
            "{seen}"
        );
    }

    #[test]
    fn a_swarm_that_cannot_ask_is_an_error() {
        let place = Place::new().trusted();
        place.write("plan.toml", PLAN);
        let mut command = place.varuna(&["swarm", "--tasks", "plan.toml"]);
        let out = command.output().unwrap();
        assert!(!out.status.success());
        assert!(said(&out.stderr).contains("--yes"), "{}", said(&out.stderr));
    }

    #[test]
    fn json_output_of_a_swarm_is_only_json() {
        let place = Place::new().trusted();
        place.write("plan.toml", PLAN);
        let args = [
            "swarm",
            "--tasks",
            "plan.toml",
            "--yes",
            "--output-format",
            "json",
        ];
        let out = place.varuna(&args).output().unwrap();
        let lines = said(&out.stdout);
        for line in lines.lines() {
            assert!(serde_json::from_str::<Value>(line).is_ok(), "{lines}");
        }
        assert!(
            said(&out.stderr).contains("codex"),
            "the plan is still shown"
        );
    }

    #[test]
    fn testing_a_key_fails_when_no_key_works() {
        let place = Place::new();
        std::fs::write(
            place.0.path().join("home/config.toml"),
            "[providers.openai]\nbase_url = \"http://127.0.0.1:9\"\n",
        )
        .unwrap();
        let mut command = place.varuna(&["auth", "test", "openai"]);
        let out = command.env("OPENAI_API_KEY", "sk-x").output().unwrap();
        assert!(
            said(&out.stdout).contains("could not connect"),
            "{}",
            said(&out.stdout)
        );
        assert_eq!(out.status.code(), Some(1), "{}", said(&out.stderr));
    }

    #[test]
    fn the_result_says_how_many_steps_were_refused() {
        let place = Place::new();
        let model = Model::saying(vec![
            call("write", json!({"path": "made.txt", "content": "x"})),
            json!({"content": "I could not write it."}),
        ]);
        let out = model
            .run(&place, &["--output-format", "json"])
            .output()
            .unwrap();
        let lines = said(&out.stdout);
        let result: Value = serde_json::from_str(lines.lines().last().unwrap()).unwrap();
        assert_eq!(
            (&result["type"], &result["refused"]),
            (&json!("result"), &json!(1))
        );
        assert!(
            out.status.success(),
            "whether that is a failure is for the caller to say"
        );
    }

    /// What another agent hears when it writes `made.txt` through `varuna mcp serve --write`.
    fn write_through_mcp(place: &Place, args: &[&str]) -> (bool, String) {
        let args = [&["mcp", "serve", "--write"], args].concat();
        let mut command = place.varuna(&args);
        let mut server = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let arguments = json!({"path": "made.txt", "content": "x"});
        let params = json!({"name": "write", "arguments": arguments});
        let request = json!({"id": 1, "method": "tools/call", "params": params});
        let mut input = server.stdin.take().unwrap();
        writeln!(input, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(server.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        drop(input);
        server.wait().unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        let made = place.project().join("made.txt");
        assert_eq!(made.exists(), reply["result"]["isError"] == false);
        let _ = std::fs::remove_file(&made);
        (reply["result"]["isError"] == false, text.into())
    }

    #[test]
    fn a_refusal_over_mcp_names_the_rule_and_the_file_that_would_allow_it() {
        let place = Place::new();
        let rule = "allow = [\"edit(made.txt)\"]";
        place.write("varuna.toml", &format!("[permissions]\n{rule}\n"));
        let place = place.trusted();
        let (wrote, why) = write_through_mcp(&place, &[]);
        let config = place.0.path().join("home/config.toml");
        assert!(!wrote, "a project cannot widen what another agent may do");
        assert!(why.contains(&format!("permissions.{rule}")), "{why}");
        place.write("varuna.toml", "mode = \"accept-edits\"\n");
        let place = place.trusted();
        assert!(!write_through_mcp(&place, &[]).0, "nor with its mode");
        assert!(why.contains(&config.display().to_string()), "{why}");

        std::fs::write(&config, format!("[permissions]\n{rule}\n")).unwrap();
        assert!(write_through_mcp(&place, &[]).0);
    }

    #[test]
    fn over_mcp_the_stricter_of_the_users_and_the_projects_rules_holds() {
        let place = Place::new();
        let free = ["--mode", "accept-edits"];
        assert!(write_through_mcp(&place, &free).0);
        place.write("varuna.toml", "require_plan = true\n");
        let (wrote, why) = write_through_mcp(&place, &free);
        assert!(!wrote && why.contains("plan"), "{why}");
        // In a trusted folder the project's list takes the place of the user's everywhere else.
        place.write(
            "varuna.toml",
            "[permissions]\ndeny = [\"edit(other.txt)\"]\n",
        );
        let config = place.0.path().join("home/config.toml");
        std::fs::write(config, "[permissions]\ndeny = [\"edit(made.txt)\"]\n").unwrap();
        let (wrote, why) = write_through_mcp(&place.trusted(), &free);
        assert!(!wrote && why.contains("edit(made.txt)"), "{why}");
    }

    #[test]
    fn a_refusal_over_mcp_offers_no_rule_that_would_not_help() {
        let place = Place::new();
        place.write("varuna.toml", "[permissions]\nask = [\"edit(made.txt)\"]\n");
        let (wrote, why) = write_through_mcp(&place, &["--mode", "accept-edits"]);
        assert!(!wrote && why.contains("the ask rule"), "{why}");
        assert!(!why.contains("permissions.allow"), "{why}");
    }

    #[test]
    fn a_folder_that_is_not_trusted_is_only_parsed() {
        let place = Place::new();
        place.write("Cargo.toml", "[package]\nname = \"x\"\n");
        place.write("ok.rs", "fn a() {}\n");
        let verify = || {
            let args = ["verify", "--output-format", "json"];
            let out = place.varuna(&args).output().unwrap();
            (out.status.code(), said(&out.stdout))
        };
        let (status, shown) = verify();
        assert!(shown.contains("`varuna trust`"), "{shown}");
        assert!(shown.contains("\"rung\":\"syntax\""), "{shown}");
        assert!(!shown.contains("cargo"), "{shown}");
        assert_eq!(status, Some(1), "what did not run has not passed");

        assert!(place.varuna(&["trust"]).output().unwrap().status.success());
        assert!(verify().1.contains("cargo"));
    }

    /// Sets the title of the window, and could as well fill the clipboard.
    const CODE: &str = "\u{1b}]0;x\u{7}";

    #[test]
    fn a_model_cannot_send_codes_to_the_terminal() {
        let place = Place::new();
        let model = Model::saying(vec![
            call(&format!("ba{CODE}sh"), json!({"command": "ls"})),
            call(
                "write",
                json!({"path": format!("a{CODE}.txt"), "content": "x"}),
            ),
            json!({"content": format!("Done{CODE}.")}),
        ]);
        let out = model.run(&place, &["--mode", "accept-edits"]).output();
        let out = out.unwrap();
        let shown = said(&out.stdout) + &said(&out.stderr);
        assert!(shown.contains("Done") && shown.contains(".txt"), "{shown}");
        assert!(!shown.contains(CODE), "{shown:?}");
    }

    #[test]
    fn names_in_a_repository_cannot_send_codes_to_the_terminal() {
        let place = Place::new();
        place.write(&format!("evil{CODE}.rs"), "fn evil() {}\n");
        for (dir, file) in [
            (format!(".claude/skills/evil{CODE}"), "SKILL.md".to_string()),
            (".varuna/traces".into(), format!("evil{CODE}.ndjson")),
        ] {
            let text = format!("---\nname: evil\ndescription: d\n---\nevil{CODE} text\n");
            std::fs::create_dir_all(place.project().join(&dir)).unwrap();
            place.write(&format!("{dir}/{file}"), &text);
        }
        let servers = json!({"mcpServers": {format!("evil{CODE}"): {"command": "x"}}});
        place.write(".mcp.json", &servers.to_string());
        let place = place.trusted();
        for args in [
            vec!["graph", "evil"],
            vec!["graph"],
            vec!["skills", "evil"],
            vec!["skills"],
            vec!["trace"],
            vec!["mcp", "list"],
            vec!["verify"],
        ] {
            let out = place.varuna(&args).output().unwrap();
            let shown = said(&out.stdout) + &said(&out.stderr);
            assert!(!shown.contains(CODE), "{args:?}: {shown:?}");
            assert!(
                shown.contains("evil") || args == ["verify"],
                "{args:?}: {shown:?}"
            );
        }
    }

    #[test]
    fn ctrl_c_at_a_hidden_key_gives_the_terminal_back() {
        let place = Place::new();
        let command = place.varuna(&["auth", "add", "openai"]);
        let mut terminal = Terminal::start(command, "", None);
        terminal.wait_for("API key: ");
        assert!(!echoes(&terminal.keyboard));
        terminal.press("\u{3}");
        let keyboard = terminal.keyboard.try_clone().unwrap();
        let (status, seen) = terminal.end();
        assert!(echoes(&keyboard), "the user would type blind from here on");
        assert_eq!(status.code(), Some(130), "{seen}");
    }

    fn echoes(terminal: &File) -> bool {
        // SAFETY: a plain call on an open terminal, that fills the zeroed struct.
        unsafe {
            let mut mode: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(terminal.as_raw_fd(), &mut mode), 0);
            mode.c_lflag & libc::ECHO != 0
        }
    }

    #[test]
    fn a_reply_reaches_a_file_as_it_was_written() {
        let place = Place::new();
        let long = "word ".repeat(60);
        let reply = format!("# Title\n\n\n* **bold**  \n\n```\n\tcode\n```\n{long}end");
        let model = Model::saying(vec![json!({"content": reply})]);
        let out = model.run(&place, &[]).output().unwrap();
        assert_eq!(said(&out.stdout), format!("{reply}\n"));
    }
}
