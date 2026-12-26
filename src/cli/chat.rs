//! The terminal side of a chat. There is one place at the bottom: the input box, a question or a list.
//! It stays usable while agents work, and everything finished moves up into the scrollback.

use std::collections::VecDeque;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::input::{Input, Typed};
use super::menu::{Answer, Item, Menu};
use super::screen::Screen;
use super::ui::{
    Asking, Paint, Prompter, Question, approval, chosen, plain, preview, visible, yes_or_no,
};
use super::view::View;
use super::{stop_signal, text};
use crate::permissions::{Approval, Approver};
use crate::protocol::{LiveEvent, LiveSink};
use crate::workspace::Workspace;
use crate::{Error, Result};

/// Someone still typing a message must not answer a question with it. A pause this long, with the
/// question on screen, means they have seen it.
const SETTLE: Duration = Duration::from_millis(500);
/// How long arriving events may hold up the next picture, and the keys with it.
const PICTURE: Duration = Duration::from_millis(20);
/// Longer than the engine gives its agents to end.
const LEAVE_LIMIT: Duration = Duration::from_secs(12);
/// What another program gets to end by itself after the terminal closed.
const GUEST_LIMIT: Duration = Duration::from_secs(2);
const LEAVE: &str = "ctrl-c again to leave";
const STOP_ALL: &str = "esc again stops all the agents";
const FRAME: Duration = Duration::from_millis(100);
const HINT: Duration = Duration::from_secs(2);
/// After this long the user may have gone to another window.
const LONG: Duration = Duration::from_secs(20);
const MAX_MENU: usize = 12;
/// Every built-in command fits.
const MAX_COMMANDS: usize = 14;
/// Rows of a permission question itself, below what it is about.
const QUESTION: usize = 8;
const MAX_BOX: usize = 8;

type Keys = BoxStream<'static, std::io::Result<Event>>;

pub struct Chat {
    screen: Screen,
    keys: Option<Keys>,
    pub paint: Paint,
    pub view: View,
    input: Input,
    seat: Seat,
    /// Completions for the word being typed.
    popup: Option<Menu>,
    /// The word whose completions were closed with Escape.
    unwanted: String,
    pub names: Vec<Item>,
    /// Messages for after the running turn.
    queue: VecDeque<String>,
    /// The turn before them was stopped or failed, so they wait for the user as well.
    held: bool,
    /// Facts under the input box, the most important first.
    pub status: Vec<String>,
    hint: Option<(String, Instant)>,
    last_key: Instant,
    busy: bool,
    /// The terminal closed, or the user wants out in the middle of a turn.
    pub leaving: bool,
    above: String,
    live: LiveSink,
    events: UnboundedReceiver<LiveEvent>,
    asked: UnboundedReceiver<Asking>,
    approver: Arc<dyn Approver>,
    stop: Pin<Box<dyn Future<Output = bool>>>,
}

/// Who has the place at the bottom.
enum Seat {
    Typing,
    Asked(Box<Asked>),
    Picking(String, Menu),
}

/// A question, with a box of its own so that the draft in the main one is left alone.
struct Asked {
    title: String,
    choices: String,
    input: Input,
    hidden: bool,
    /// When it was first on screen.
    since: Option<Instant>,
    /// The user has paused since, so keys are meant for it.
    ready: bool,
    to: To,
}

/// Who gets the answer.
enum To {
    Approver(Question),
    Model(Vec<String>, oneshot::Sender<String>),
    Caller,
}

/// What the user did that the chat itself cannot handle.
#[derive(Debug, PartialEq, Eq)]
pub enum Did {
    Sent(String),
    Picked(Option<usize>),
    Entered(Option<String>),
    /// Stop the running turn.
    Stop,
    /// Stop it, and do not wait for it.
    Quit,
    Leave,
    NextMode,
}

impl Chat {
    pub fn open(workspace: &Workspace) -> Result<Self> {
        let history = crate::config::user_data_dir().join("history.txt");
        let screen = Screen::open()?;
        let input = Input::with_history(history);
        let keys = EventStream::new().boxed();
        Ok(Self::on(
            screen,
            keys,
            Paint::detect(),
            input,
            workspace.root(),
        ))
    }

    fn on(screen: Screen, keys: Keys, paint: Paint, input: Input, root: &Path) -> Self {
        let (live, events) = unbounded_channel();
        let (asking, asked) = unbounded_channel();
        Self {
            view: View::new(paint, screen.size().0, root),
            screen,
            keys: Some(keys),
            paint,
            input,
            seat: Seat::Typing,
            popup: None,
            unwanted: String::new(),
            names: Vec::new(),
            queue: VecDeque::new(),
            held: false,
            status: Vec::new(),
            hint: None,
            last_key: Instant::now(),
            busy: false,
            leaving: false,
            above: String::new(),
            live: LiveSink::new(live),
            events,
            asked,
            approver: Arc::new(Prompter(asking)),
            stop: Box::pin(stop_signal()),
        }
    }

    pub fn live(&self) -> LiveSink {
        self.live.clone()
    }

    pub fn approver(&self) -> Arc<dyn Approver> {
        self.approver.clone()
    }

    pub fn columns(&self) -> usize {
        self.screen.size().0
    }

    pub fn rows(&self) -> usize {
        self.screen.size().1
    }

    /// Put finished lines above the input box.
    pub fn say(&mut self, lines: &str) {
        let columns = self.columns();
        let lines = lines.replace('\t', "    ");
        for line in lines.strip_suffix('\n').unwrap_or(&lines).split('\n') {
            // Broken between words, except where that would tear an address or a path.
            if text::width(line) > columns && line.split(' ').all(|w| text::width(w) < columns) {
                let bare = plain(line);
                let indent = bare.len() - bare.trim_start().len();
                self.above += &text::wrap(line, columns, indent).join("\n");
            } else {
                self.above += line;
            }
            self.above.push('\n');
        }
    }

    /// A warning for a question whose subject, said just before it, does not fit on the screen.
    pub fn too_tall(&self) -> String {
        let columns = self.columns().max(1);
        let rows = |line: &str| text::width(line).div_ceil(columns).max(1);
        let rows: usize = self.above.lines().map(rows).sum();
        if rows + QUESTION <= self.rows() {
            return String::new();
        }
        format!(" It is {rows} rows long, scroll up to read all of it.")
    }

    /// A question, with its lines broken between words.
    fn words(&mut self, text: &str) {
        for line in plain(text).lines() {
            self.say(&self.paint.yellow(line));
        }
    }

    pub fn hint(&mut self, text: &str) {
        self.hint = Some((text.into(), Instant::now()));
    }

    /// The next message: one that was waiting, or what the user sends now. `None` means leave.
    pub fn waiting(&mut self) -> Option<String> {
        if self.held {
            return None;
        }
        self.queue.pop_front()
    }

    /// Give back a message whose turn did not run. It goes again when the user says so.
    pub fn give_back(&mut self, message: &str) {
        self.queue.push_front(message.into());
        self.held = true;
    }

    /// Whatever is waiting was written for after a finished turn, and this one is not.
    pub fn hold(&mut self) {
        self.held = !self.queue.is_empty();
    }

    /// `during`, for work that may be dropped half way.
    pub async fn wait<T>(&mut self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let cancel = CancellationToken::new();
        self.during(&cancel, or_cancelled(&cancel, work)).await
    }

    /// Show work until it ends. The user can go on typing, answer questions, and stop it.
    pub async fn during<T>(
        &mut self,
        cancel: &CancellationToken,
        work: impl Future<Output = T>,
    ) -> T {
        let begun = Instant::now();
        let mut limit = None;
        self.busy = true;
        self.hint = None;
        self.view.begin(begun);
        tokio::pin!(work);
        let result = loop {
            tokio::select! {
                result = &mut work => break result,
                () = at(limit) => {
                    self.screen.pause();
                    super::quit();
                }
                did = self.next() => match did {
                    Did::Sent(message) if ["/exit", "/quit"].contains(&message.as_str()) => {
                        self.leaving = true;
                        cancel.cancel();
                    }
                    Did::Sent(message) => self.queue.push_back(message),
                    Did::Quit if cancel.is_cancelled() => {
                        self.screen.pause();
                        super::quit();
                    }
                    Did::Leave => {
                        self.leaving = true;
                        cancel.cancel();
                        limit = limit.or(Some(Instant::now() + LEAVE_LIMIT));
                    }
                    Did::Stop | Did::Quit => {
                        cancel.cancel();
                        self.hint("stopping, ctrl-c again to quit now");
                    }
                    Did::NextMode => self.hint("change the mode when this is done"),
                    Did::Picked(_) | Did::Entered(_) => {}
                },
            }
        };
        self.drain(Duration::MAX);
        self.above += &self.view.end();
        self.busy = false;
        self.hint = None;
        if begun.elapsed() > LONG {
            self.screen.bell();
        }
        // A question nobody waits for any more.
        self.seat = Seat::Typing;
        self.held = !self.queue.is_empty() && (self.held || cancel.is_cancelled());
        result
    }

    /// Let the user pick from a list. `None` when they went back.
    pub async fn pick(&mut self, title: &str, menu: Menu) -> Option<usize> {
        self.show_menu(title, menu);
        loop {
            if let Some(answer) = self.picked().await {
                self.close_menu();
                return answer;
            }
        }
    }

    /// The list stays open until `picked` returns an answer, so that late items can be added to it.
    pub fn show_menu(&mut self, title: &str, menu: Menu) {
        self.seat = Seat::Picking(title.into(), menu);
    }

    pub fn menu(&mut self) -> Option<&mut Menu> {
        match &mut self.seat {
            Seat::Picking(_, menu) => Some(menu),
            _ => None,
        }
    }

    pub async fn picked(&mut self) -> Option<Option<usize>> {
        // A closed terminal says so only once, and nobody is left to answer.
        if !self.leaving {
            match self.next().await {
                Did::Picked(answer) => return Some(answer),
                Did::Leave => {}
                _ => return None,
            }
        }
        self.seat = Seat::Typing;
        Some(None)
    }

    /// Ask the user something. `None` when they went back. `hidden` is for keys and passwords.
    pub async fn ask(&mut self, title: &str, choices: &str, hidden: bool) -> Option<String> {
        self.seat = Seat::Asked(Box::new(Asked {
            title: title.into(),
            choices: choices.into(),
            input: Input::default(),
            hidden,
            since: None,
            // A key or a password must never land in the draft, where it can be read.
            ready: hidden,
            to: To::Caller,
        }));
        while !self.leaving {
            if let Did::Entered(answer) = self.next().await {
                return answer;
            }
        }
        self.seat = Seat::Typing;
        None
    }

    /// Give the terminal to another program and take it back afterwards.
    pub async fn lend<T>(&mut self, work: impl Future<Output = T>) -> Result<T> {
        self.redraw();
        self.keys = None;
        self.screen.pause();
        let result = self.beside(work).await;
        self.screen.resume()?;
        self.keys = Some(EventStream::new().boxed());
        self.resized();
        result
    }

    /// Wait for a program that has the terminal, and gets its signals too.
    async fn beside<T>(&mut self, work: impl Future<Output = T>) -> Result<T> {
        tokio::pin!(work);
        let mut limit = None;
        let result = loop {
            tokio::select! {
                result = &mut work => break Ok(result),
                () = at(limit) => break Err(Error::Cancelled),
                // Ctrl-C is meant for the other program, a closed terminal for both.
                interrupt = &mut self.stop, if limit.is_none() => {
                    limit = (!interrupt).then(|| Instant::now() + GUEST_LIMIT);
                    self.stop = Box::pin(stop_signal());
                }
            }
        };
        self.stop = if limit.is_some() {
            Box::pin(std::future::ready(false))
        } else {
            Box::pin(stop_signal())
        };
        result
    }

    /// Show lines that change by themselves while `work` begins. A key, a paste or a new window size
    /// ends them, and is handled as always.
    pub async fn play<T>(
        &mut self,
        cancel: &CancellationToken,
        work: impl Future<Output = T>,
        frame: impl Fn(Duration) -> Option<Vec<String>>,
    ) -> T {
        let begun = Instant::now();
        let mut done = None;
        tokio::pin!(work);
        while let Some(lines) = frame(begun.elapsed()) {
            self.screen.draw("", &lines, None);
            tokio::select! {
                result = &mut work, if done.is_none() => done = Some(result),
                event = next_key(&mut self.keys) => {
                    if let Some(Did::Sent(message)) = self.terminal(event) {
                        self.queue.push_back(message);
                    }
                    break;
                }
                // Kept for `next`, which stops the work and then leaves.
                leave = &mut self.stop => {
                    self.stop = Box::pin(std::future::ready(leave));
                    break;
                }
                () = tokio::time::sleep(Duration::from_millis(30)) => {}
            }
        }
        match done {
            Some(result) => result,
            None => self.during(cancel, work).await,
        }
    }

    /// Wait for one thing to happen, and handle it here if possible. Safe to drop at any time.
    pub async fn next(&mut self) -> Did {
        loop {
            self.redraw();
            let did = tokio::select! {
                biased;
                event = next_key(&mut self.keys) => self.terminal(event),
                Some(event) = self.events.recv() => {
                    self.take(&event);
                    self.drain(PICTURE);
                    // The work runs in this same task, and must also get its turn.
                    tokio::task::yield_now().await;
                    None
                }
                // Only once everything streamed before it is on screen.
                Some(asking) = self.asked.recv(), if matches!(self.seat, Seat::Typing) => {
                    self.asked(asking);
                    None
                }
                () = gone(&mut self.seat) => {
                    self.seat = Seat::Typing;
                    None
                }
                _ = &mut self.stop => {
                    self.stop = Box::pin(stop_signal());
                    self.leaving = true;
                    Some(Did::Leave)
                }
                () = tokio::time::sleep(FRAME), if self.busy || self.hint.is_some() => None,
            };
            if let Some(did) = did {
                return did;
            }
        }
    }

    fn take(&mut self, event: &LiveEvent) {
        self.above += &self.view.event(event, Instant::now());
    }

    /// What has already arrived goes into the next picture together.
    fn drain(&mut self, limit: Duration) {
        let begun = Instant::now();
        while begun.elapsed() < limit
            && let Ok(event) = self.events.try_recv()
        {
            self.take(&event);
        }
    }

    fn asked(&mut self, asking: Asking) {
        let paint = self.paint;
        self.popup = None;
        let (title, choices, to) = match asking {
            Asking::Approval(question) => {
                // In full and in the scrollback, however long it is: this is what gets approved.
                let command = question.call.arguments["command"].as_str();
                let command = format!("run `{}`", command.unwrap_or_default());
                self.say("");
                self.words(&visible(
                    &question.reason.replace(&command, "run this command"),
                ));
                let preview = preview(&question.call).unwrap_or_default();
                let change = matches!(question.call.name.as_str(), "edit" | "write");
                for line in preview.lines() {
                    self.say(&match line.get(..4) {
                        Some("  - ") if change => paint.red(line),
                        Some("  + ") if change => paint.green(line),
                        _ => paint.dim(line),
                    });
                }
                // The rule holds the command alone.
                let anywhere = match question.call.arguments["cwd"] {
                    Value::String(_) => ", in any folder",
                    _ => "",
                };
                let choices = format!(
                    "y once   a from now on in this chat: {}{anywhere}   n no   or type why not",
                    self.short(&question.rule)
                );
                let title = format!("Allow this?{}", self.too_tall());
                (title, choices, To::Approver(question))
            }
            Asking::Open {
                text,
                options,
                answer,
            } => {
                self.say("");
                self.words(&text);
                for (number, option) in options.iter().enumerate() {
                    self.say(&format!("  {}. {}", number + 1, plain(option)));
                }
                let choices = if options.is_empty() {
                    "type your answer"
                } else {
                    "a number, or your own answer"
                };
                (String::new(), choices.into(), To::Model(options, answer))
            }
        };
        self.screen.bell();
        self.seat = Seat::Asked(Box::new(Asked {
            title,
            choices,
            input: Input::default(),
            hidden: false,
            since: None,
            ready: false,
            to,
        }));
    }

    fn terminal(&mut self, event: Event) -> Option<Did> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let quiet = self.last_key.elapsed();
                self.last_key = Instant::now();
                self.key(&key, quiet)
            }
            Event::Paste(text) => {
                let quiet = std::mem::replace(&mut self.last_key, Instant::now()).elapsed();
                match &mut self.seat {
                    Seat::Asked(asked) => {
                        let seen = asked.settled(quiet);
                        let input = if seen {
                            &mut asked.input
                        } else {
                            &mut self.input
                        };
                        input.paste(&text);
                    }
                    Seat::Picking(..) => {}
                    Seat::Typing => {
                        self.input.paste(&text);
                        self.suggest();
                    }
                }
                None
            }
            Event::Resize(..) => {
                self.resized();
                None
            }
            _ => None,
        }
    }

    fn resized(&mut self) {
        self.screen.resized();
        self.view.resize(self.columns());
    }

    /// `quiet` is how long no key had been pressed before this one.
    fn key(&mut self, key: &KeyEvent, quiet: Duration) -> Option<Did> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && key.code == KeyCode::Char('o') {
            let shown = self.view.toggle_details();
            self.above += &shown;
            self.hint(if self.view.details {
                "showing everything from now on"
            } else {
                "showing the short form from now on"
            });
            return None;
        }
        #[cfg(unix)]
        if control && key.code == KeyCode::Char('z') {
            // Agents would go on alone, with nobody to check or stop them.
            if self.busy {
                self.hint("esc stops this, then ctrl-z works");
            } else {
                self.suspend();
            }
            return None;
        }
        match std::mem::replace(&mut self.seat, Seat::Typing) {
            Seat::Typing => self.typing(key),
            Seat::Asked(asked) => self.answering(asked, key, quiet),
            Seat::Picking(title, mut menu) => match menu.key(key) {
                Answer::Open => {
                    self.seat = Seat::Picking(title, menu);
                    None
                }
                Answer::Closed => Some(Did::Picked(None)),
                Answer::Picked(at) => {
                    let menu_answer = Did::Picked(Some(at));
                    // The caller still reads the turned dials.
                    self.seat = Seat::Picking(title, menu);
                    Some(menu_answer)
                }
            },
        }
    }

    fn answering(&mut self, mut asked: Box<Asked>, key: &KeyEvent, quiet: Duration) -> Option<Did> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let stop = control && matches!(key.code, KeyCode::Char('c' | 'd'));
        if !asked.settled(quiet) && !stop {
            // A hasty "y" with no message begun is not the start of one.
            let writing = !self.input.text().is_empty();
            if writing && !matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
                self.input.key(key);
            }
            self.seat = Seat::Asked(asked);
            return None;
        }
        if stop || key.code == KeyCode::Esc {
            return match asked.to {
                To::Approver(question) => {
                    self.reply(question, "n");
                    stop.then_some(Did::Quit)
                }
                // Dropping the sender is "no answer".
                To::Model(..) => stop.then_some(Did::Quit),
                To::Caller => Some(Did::Entered(None)),
            };
        }
        let Typed::Send(line) = asked.input.key(key) else {
            self.seat = Seat::Asked(asked);
            return None;
        };
        match asked.to {
            To::Approver(question) => self.reply(question, &line),
            To::Model(options, answer) => {
                if let Some(reply) = chosen(&line, &options) {
                    let shown = format!("  {} {}", self.paint.accent("›"), plain(&reply));
                    self.say(&shown);
                    let _ = answer.send(reply);
                }
            }
            To::Caller => return Some(Did::Entered(Some(line))),
        }
        None
    }

    /// Answer a question about permission, and leave a line about it in the scrollback.
    fn reply(&mut self, question: Question, line: &str) {
        let paint = self.paint;
        let approval = approval(line, &question.rule);
        let told = match &approval {
            Approval::Once => paint.green("allowed once"),
            Approval::Session(rule) => {
                paint.green(&format!("allowed in this chat: {}", self.short(rule)))
            }
            Approval::Deny(_) if yes_or_no(line).is_none() => {
                paint.yellow(&format!("not allowed: {}", plain(line)))
            }
            Approval::Deny(_) => paint.yellow("not allowed"),
        };
        self.say(&format!("  {told}"));
        self.view.allowed(&question.call.id, Instant::now());
        let _ = question.answer.send(approval);
    }

    /// A rule for one long command only repeats what is already on screen. Any other rule allows more
    /// than what is on screen, so it is spelled out.
    fn short(&self, rule: &str) -> String {
        let rule = visible(rule);
        let exact = rule.starts_with("bash(") && (!rule.ends_with("*)") || rule.ends_with("\\*)"));
        if exact && (rule.contains('\n') || text::width(&rule) > self.columns()) {
            return "exactly this".into();
        }
        rule
    }

    /// Whether this is what the user was last told, a moment ago.
    fn told(&self, hint: &str) -> bool {
        self.hint.as_ref().is_some_and(|(shown, _)| shown == hint)
    }

    /// Close an open list after its answer was read.
    pub fn close_menu(&mut self) -> Option<Menu> {
        match std::mem::replace(&mut self.seat, Seat::Typing) {
            Seat::Picking(_, menu) => Some(menu),
            other => {
                self.seat = other;
                None
            }
        }
    }

    fn typing(&mut self, key: &KeyEvent) -> Option<Did> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(did) = self.completing(key) {
            return did;
        }
        match key.code {
            KeyCode::Char('c') if control && self.busy => return Some(Did::Quit),
            KeyCode::Char('c') if control => {
                if !self.input.text().is_empty() {
                    self.input.set("");
                    self.popup = None;
                } else if self.told(LEAVE) {
                    return Some(Did::Leave);
                } else {
                    self.hint(LEAVE);
                }
                return None;
            }
            KeyCode::Char('d') if control && self.input.text().is_empty() => {
                return Some(Did::Leave);
            }
            // The work of several agents is a lot to throw away by mistake.
            KeyCode::Esc if self.busy && self.view.team_size() > 1 && !self.told(STOP_ALL) => {
                self.hint(STOP_ALL);
                return None;
            }
            KeyCode::Esc if self.busy => return Some(Did::Stop),
            KeyCode::BackTab => return Some(Did::NextMode),
            KeyCode::Enter if self.input.text().is_empty() && self.held && !self.busy => {
                self.held = false;
                return self.queue.pop_front().map(Did::Sent);
            }
            // Take back the last one that is still waiting.
            KeyCode::Up if self.input.text().is_empty() && !self.queue.is_empty() => {
                let message = self.queue.pop_back()?;
                self.input.set(&message);
                self.held &= !self.queue.is_empty();
                return None;
            }
            _ => {}
        }
        let typed = self.input.key(key);
        // The arrows go through earlier messages, and a list would take them over.
        if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.suggest();
        }
        match typed {
            Typed::Send(message) => Some(Did::Sent(message)),
            _ => None,
        }
    }

    /// Keys for the list of completions. The outer `None` means the key was not for it.
    fn completing(&mut self, key: &KeyEvent) -> Option<Option<Did>> {
        let popup = self.popup.as_mut()?;
        let current = popup.current().map(|at| popup.items[at].label.clone());
        let exact = current.as_deref() == Some(self.input.word());
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                popup.key(key);
            }
            KeyCode::Esc => {
                self.popup = None;
                self.unwanted = self.input.word().into();
            }
            KeyCode::Tab => {
                self.input.complete(&format!("{} ", current?));
                self.popup = None;
            }
            KeyCode::Enter if key.modifiers.is_empty() && !exact => {
                self.input.complete(&format!("{} ", current?));
                self.popup = None;
            }
            _ => return None,
        }
        Some(None)
    }

    fn suggest(&mut self) {
        let word = self.input.word().to_string();
        let command = word.starts_with('/') && self.input.at_first_word();
        if !(command || word.starts_with('@')) || word == self.unwanted {
            self.popup = None;
            return;
        }
        self.unwanted.clear();
        let lower = word.to_lowercase();
        let fits = |item: &&Item| item.label.to_lowercase().starts_with(&lower);
        let items: Vec<Item> = self.names.iter().filter(fits).cloned().collect();
        self.popup = (!items.is_empty()).then(|| Menu::new(items, 0));
    }

    #[cfg(unix)]
    fn suspend(&mut self) {
        self.screen.pause();
        // SAFETY: raising a signal on ourselves; the shell continues us later.
        unsafe { libc::raise(libc::SIGTSTP) };
        // Without a terminal there is nothing left to draw on, and the next read says so.
        let _ = self.screen.resume();
        self.resized();
    }

    fn redraw(&mut self) {
        if self
            .hint
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > HINT)
        {
            self.hint = None;
        }
        let (lines, cursor) = self.picture();
        let above = std::mem::take(&mut self.above);
        self.screen.draw(&above, &lines, cursor);
        if let Seat::Asked(asked) = &mut self.seat {
            asked.since.get_or_insert_with(Instant::now);
        }
    }

    fn picture(&self) -> (Vec<String>, Option<(usize, usize)>) {
        let paint = self.paint;
        // The screen keeps the last column free.
        let columns = self.columns().saturating_sub(1);
        // Nothing goes on while the user is being asked.
        let mut lines = match self.seat {
            Seat::Asked(_) => Vec::new(),
            _ => self.view.live(Instant::now()),
        };
        for message in &self.queue {
            let line = message.lines().next().unwrap_or_default();
            let when = if self.held { "held" } else { "next" };
            lines.push(paint.dim(&format!("  {when}: {line}")));
        }
        lines.push(String::new());
        let room = self.rows().saturating_sub(6).max(1);
        let most = MAX_MENU.min(room);
        let mut cursor = None;
        match &self.seat {
            Seat::Typing => {
                let empty = match (self.input.text().is_empty(), self.busy) {
                    (false, _) => "",
                    (true, true) => "type ahead, it is sent when this is done",
                    (true, false) if self.held => "enter sends what is held, up takes it back",
                    (true, false) => "what should be done?  @ names an agent, / lists commands",
                };
                cursor = Some(self.type_box(&mut lines, &self.input, "›", empty));
                match &self.popup {
                    Some(popup) => lines.extend(popup.rows(paint, MAX_COMMANDS.min(room))),
                    None => lines.push(self.status_line()),
                }
            }
            Seat::Asked(asked) => {
                if !asked.title.is_empty() {
                    let title = text::wrap(&asked.title, columns, 2);
                    lines.extend(title.iter().map(|line| paint.yellow(line)));
                }
                let choices = text::wrap(&asked.choices, columns, 2);
                lines.extend(choices.iter().map(|line| paint.dim(line)));
                if asked.hidden {
                    // The length would help someone looking over the shoulder.
                    let empty = asked.input.text().is_empty();
                    let shown = if empty {
                        ""
                    } else {
                        "••••••••"
                    };
                    lines.push(format!("{} {shown}", paint.accent("›")));
                    cursor = Some((lines.len() - 1, 2 + text::width(shown)));
                } else {
                    cursor = Some(self.type_box(&mut lines, &asked.input, "›", ""));
                }
            }
            Seat::Picking(title, menu) => {
                lines.push(match menu.filter() {
                    "" => paint.dim(title),
                    typed => format!("{} {typed}", paint.dim("search:")),
                });
                lines.extend(menu.rows(paint, most));
            }
        }
        (lines, cursor)
    }

    fn type_box(
        &self,
        lines: &mut Vec<String>,
        input: &Input,
        sign: &str,
        empty: &str,
    ) -> (usize, usize) {
        let paint = self.paint;
        let indent = text::width(sign) + 1;
        let (rows, (row, column)) = input.rows(self.columns().saturating_sub(indent + 1).max(4));
        let from = (row + 1).saturating_sub(MAX_BOX);
        let top = lines.len();
        for (n, text) in rows.iter().enumerate().skip(from).take(MAX_BOX) {
            let start = if n == 0 {
                format!("{} ", paint.accent(sign))
            } else {
                " ".repeat(indent)
            };
            lines.push(format!("{start}{text}"));
        }
        if !empty.is_empty()
            && input.text().is_empty()
            && let Some(line) = lines.last_mut()
        {
            *line += &paint.dim(empty);
        }
        (top + row - from, indent + column)
    }

    /// As many facts as fit, whole.
    fn status_line(&self) -> String {
        if let Some((hint, _)) = &self.hint {
            return format!("  {}", self.paint.yellow(hint));
        }
        let mut line = String::new();
        for fact in &self.status {
            let next = if line.is_empty() {
                format!("  {fact}")
            } else {
                format!("{line}  ·  {fact}")
            };
            if text::width(&next) >= self.columns() {
                break;
            }
            line = next;
        }
        self.paint.dim(&line)
    }
}

impl Asked {
    /// Whether the user has seen it: a pause this long came after it was on screen.
    fn settled(&mut self, quiet: Duration) -> bool {
        let seen = self.since.is_some_and(|since| since.elapsed() >= SETTLE);
        self.ready |= seen && quiet >= SETTLE;
        self.ready
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        let above = std::mem::take(&mut self.above);
        self.screen.draw(&above, &[], None);
    }
}

pub async fn or_cancelled<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        result = work => result,
        () = cancel.cancelled() => Err(Error::Cancelled),
    }
}

async fn at(limit: Option<Instant>) {
    match limit {
        Some(limit) => tokio::time::sleep_until(limit.into()).await,
        None => std::future::pending().await,
    }
}

/// Resolves when nobody waits for the answer to the open question any more.
async fn gone(seat: &mut Seat) {
    if let Seat::Asked(asked) = seat {
        match &mut asked.to {
            To::Approver(question) => return question.answer.closed().await,
            To::Model(_, answer) => return answer.closed().await,
            To::Caller => {}
        }
    }
    std::future::pending().await
}

async fn next_key(keys: &mut Option<Keys>) -> Event {
    if let Some(stream) = keys {
        if let Some(Ok(event)) = stream.next().await {
            return event;
        }
        // The terminal is gone. Its hang-up signal ends the chat.
        *keys = None;
    }
    std::future::pending().await
}

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
