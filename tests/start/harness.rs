//! A project with a home of its own, a terminal to look at, and a model that says what it is told.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const LIMIT: Duration = Duration::from_secs(30);

/// A project, a home of its own, and a PATH with nothing on it but a shell and git.
pub struct Place(pub TempDir);

impl Place {
    pub fn new() -> Self {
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

    pub fn project(&self) -> std::path::PathBuf {
        self.0.path().join("project")
    }

    /// The settings of the user.
    pub fn config(&self, text: &str) {
        std::fs::write(self.0.path().join("home/config.toml"), text).unwrap();
    }

    pub fn write(&self, name: &str, text: &str) {
        std::fs::write(self.project().join(name), text).unwrap();
    }

    /// Put a script where it can be started from, such as `bin/codex`.
    pub fn program(&self, at: &str, script: &str) {
        let file = self.0.path().join(at);
        std::fs::write(&file, script).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Whether the user has said yes to this folder.
    pub fn is_trusted(&self) -> bool {
        self.0.path().join("home/trusted.json").exists()
    }

    pub fn varuna(&self, args: &[&str]) -> Command {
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

    /// The project becomes a repository with one commit.
    pub fn has_git(&self) {
        let run = |args: &[&str]| {
            let mut command = Command::new(self.0.path().join("bin/git"));
            let done = command
                .args(["-c", "user.name=x", "-c", "user.email=x@example.com"])
                .args(args)
                .current_dir(self.project())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output();
            assert!(done.unwrap().status.success());
        };
        run(&["init", "--quiet"]);
        run(&["commit", "--quiet", "--allow-empty", "-m", "first"]);
    }

    pub fn trusted(self) -> Self {
        assert!(self.varuna(&["trust"]).output().unwrap().status.success());
        self
    }
}

/// A vendor's program that asks for a code to sign in, and ends in the middle of a line.
pub const CODEX: &str = r#"#!/bin/sh
case "$*" in
"login status") test -e "$HOME/signed-in" ;;
login) printf 'type the code: '; read code; : > "$HOME/signed-in"; printf 'got %s' "$code" ;;
esac
"#;

/// The program with a terminal. What it writes there is collected.
pub struct Terminal {
    pub keyboard: File,
    pub child: Child,
    pub seen: Arc<Mutex<Vec<u8>>>,
    reader: std::thread::JoinHandle<()>,
    /// The reader lets go of the terminal after what it reads next.
    closing: Arc<AtomicBool>,
}

impl Terminal {
    /// `first` is typed before the program starts.
    pub fn start(command: Command, first: &str, stdout: Option<File>) -> Self {
        Self::with(command, first, [stdout, None])
    }

    /// `elsewhere` is where stdout and stderr go instead of to the terminal.
    pub fn with(mut command: Command, first: &str, elsewhere: [Option<File>; 2]) -> Self {
        let (mut near, mut far) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: two valid places for the descriptors, and null for what is not wanted.
        let made = unsafe { libc::openpty(&mut near, &mut far, none, none.cast(), none.cast()) };
        assert_eq!(made, 0);
        // Another test's child would keep this terminal open.
        for end in [near, far] {
            // SAFETY: a plain call on a descriptor that is open.
            unsafe { libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        // SAFETY: both are new and owned by nobody else.
        let (mut keyboard, far) = unsafe { (File::from_raw_fd(near), OwnedFd::from_raw_fd(far)) };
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
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (mut screen, shown) = (keyboard.try_clone().unwrap(), seen.clone());
        let closing = Arc::new(AtomicBool::new(false));
        let last = closing.clone();
        let reader = std::thread::spawn(move || {
            let mut chunk = [0; 4096];
            while let Ok(count @ 1..) = screen.read(&mut chunk) {
                shown.lock().unwrap().extend(&chunk[..count]);
                if last.load(Ordering::Relaxed) {
                    break;
                }
            }
        });
        Self {
            keyboard,
            child,
            seen,
            reader,
            closing,
        }
    }

    pub fn seen(&self) -> String {
        said(&self.seen.lock().unwrap())
    }

    /// What a window of this size shows, after everything that was written since `from`.
    pub fn window(&self, from: usize, columns: u16, rows: u16) -> vt100::Parser {
        let [rows, columns] = [rows, columns].map(|n| std::num::NonZeroU16::new(n).unwrap());
        let mut window = vt100::Parser::new(rows, columns, 0);
        window.process(&self.seen.lock().unwrap()[from..]);
        window
    }

    /// Until `text` is in the window, which gets `keys` again and again. Each time after a pause, as
    /// from somebody who reads first.
    pub fn press_until(&mut self, keys: &str, text: &str) -> String {
        const READS: Duration = Duration::from_millis(700);
        let begun = Instant::now();
        loop {
            let shown = self.window(0, 80, 24).screen().contents();
            if shown.contains(text) {
                return shown;
            }
            if begun.elapsed() > LIMIT {
                let _ = self.child.kill();
                panic!("{text:?} was not shown: {shown}");
            }
            self.press(keys);
            std::thread::sleep(READS);
        }
    }

    pub fn resize(&self, columns: u16, rows: u16) {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: a plain call on an open terminal with a filled struct.
        let set = unsafe { libc::ioctl(self.keyboard.as_raw_fd(), libc::TIOCSWINSZ, &size) };
        assert_eq!(set, 0);
    }

    pub fn wait_for(&mut self, text: &str) {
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

    pub fn press(&mut self, keys: &str) {
        self.keyboard.write_all(keys.as_bytes()).unwrap();
    }

    /// The window is closed while somebody types in it, and the program ends by itself.
    pub fn close(mut self) {
        self.closing.store(true, Ordering::Relaxed);
        while !self.reader.is_finished() {
            self.press("abc");
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(self.keyboard);
        ended(&mut self.child, &self.seen);
    }

    pub fn end(mut self) -> (ExitStatus, String) {
        let status = ended(&mut self.child, &self.seen);
        let _ = self.reader.join();
        (status, said(&self.seen.lock().unwrap()))
    }
}

fn ended(child: &mut Child, seen: &Mutex<Vec<u8>>) -> ExitStatus {
    let begun = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if begun.elapsed() > LIMIT {
            let _ = child.kill();
            panic!("it did not end: {}", said(&seen.lock().unwrap()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A stand-in for Ollama. Each request for an answer gets the next one: a tool call, or text.
pub struct Model {
    server: MockServer,
    runtime: tokio::runtime::Runtime,
}

impl Model {
    pub fn saying(answers: Vec<Value>) -> Self {
        let next = AtomicUsize::new(0);
        Self::with(move |_: &wiremock::Request| {
            let at = next.fetch_add(1, Ordering::Relaxed);
            says(&answers[at.min(answers.len() - 1)])
        })
    }

    /// One that looks at each request for an answer.
    pub fn with(respond: impl wiremock::Respond + 'static) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(async {
            let server = MockServer::start().await;
            let about =
                json!({"capabilities": ["tools"], "model_info": {"x.context_length": 32768}});
            Mock::given(path("/api/show"))
                .respond_with(ResponseTemplate::new(200).set_body_json(about))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .respond_with(respond)
                .mount(&server)
                .await;
            server
        });
        Self { server, runtime }
    }

    pub fn address(&self) -> String {
        self.server.uri()
    }

    /// Everything it was asked so far.
    pub fn requests(&self) -> Vec<wiremock::Request> {
        let requests = self.runtime.block_on(self.server.received_requests());
        requests.unwrap()
    }

    pub fn run(&self, place: &Place, args: &[&str]) -> Command {
        let mut command = place.varuna(&["run", "x", "--model", "ollama/x"]);
        command.args(args).env("OLLAMA_HOST", self.server.uri());
        command
    }

    /// A chat, in a window that is ready for the first message.
    pub fn chat(&self, place: &Place) -> Terminal {
        let mut terminal = self.start(place);
        terminal.wait_for("what shall we make?");
        terminal
    }

    /// A chat that may have a question first.
    pub fn start(&self, place: &Place) -> Terminal {
        Terminal::start(self.command(place), "", None)
    }

    pub fn command(&self, place: &Place) -> Command {
        let mut command = place.varuna(&["--model", "ollama/x"]);
        command.env("OLLAMA_HOST", self.server.uri());
        command
    }
}

/// The answer of a provider with this in it.
pub fn says(delta: &Value) -> ResponseTemplate {
    let answer = json!({"choices": [{"index": 0, "delta": delta}]});
    let done = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    let body = format!("data: {answer}\n\ndata: {done}\n\ndata: [DONE]\n\n");
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

pub fn call(name: &str, arguments: Value) -> Value {
    let function = json!({"name": name, "arguments": arguments.to_string()});
    json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function", "function": function}]})
}

pub fn said(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn read(file: &Path) -> String {
    std::fs::read_to_string(file).unwrap()
}

pub fn echoes(terminal: &File) -> bool {
    // SAFETY: a plain call on an open terminal, that fills the zeroed struct.
    unsafe {
        let mut mode: libc::termios = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(terminal.as_raw_fd(), &mut mode), 0);
        mode.c_lflag & libc::ECHO != 0
    }
}

/// What another agent gets for a tool call through `varuna mcp serve`.
pub fn over_mcp(place: &Place, args: &[&str], tool: &str, arguments: Value) -> Value {
    let mut command = place.varuna(&[&["mcp", "serve"], args].concat());
    let mut server = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let params = json!({"name": tool, "arguments": arguments});
    let request = json!({"id": 1, "method": "tools/call", "params": params});
    let mut input = server.stdin.take().unwrap();
    writeln!(input, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    drop(input);
    server.wait().unwrap();
    let mut reply: Value = serde_json::from_str(&line).unwrap();
    reply["result"].take()
}
