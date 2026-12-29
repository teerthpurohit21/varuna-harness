//! The terminal side of a chat: what the user does, and what agents say meanwhile. How it looks is in
//! `window`, and what the mouse does in `mouse`.

use std::io::Write;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::{FutureExt, StreamExt};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::actions::Action;
use super::aside::{self, Answered, Beside};
use super::attach::{self, Reading};
use super::back::Undos;
use super::complete::{self, Used};
use super::input::Input;
use super::keys::{Keys, keys};
use super::line::{Line, Lines};
use super::menu::{Answer, Item, Menu};
use super::mouse::Drag;
use super::page::Page;
use super::panel::{Panel, Reply};
use super::question::{After, Asked, SETTLE};
use super::repl::refusal;
use super::screen::{self, Screen};
use super::ui::{Asking, Paint, Prompter, plain};
use super::view::View;
use super::window::{Areas, Opening};
use super::{commands, stop_signal};
use crate::config::Mode;
use crate::engine::{Aside, Gate};
use crate::pending::{Pending, When};
use crate::permissions::Approver;
use crate::protocol::{Attachment, LiveEvent, LiveSink};
use crate::tools::background::Commands;
use crate::workspace::Workspace;
use crate::{Error, Result};

/// How long arriving events may hold up the next picture, and the keys with it.
const PICTURE: Duration = Duration::from_millis(20);
/// Longer than the engine gives its agents to end.
const LEAVE_LIMIT: Duration = Duration::from_secs(12);
/// What another program gets to end by itself after the terminal closed.
const GUEST_LIMIT: Duration = Duration::from_secs(2);
const UNDO: &str = "/undo";
const LEAVE: &str = "ctrl-c again to leave";
const YOUR_TURN: &str = "now you can answer, your message waits in the box";
const IN_THE_BOX: &str = "what you pasted waits in the box";
const KEPT: &str = "your message waits in the box, first pick one of these";
/// An agent gets its rights once, when it starts.
const BOUND: &str = "an agent that works already keeps what it may do, all others follow this now";
const TOO_EARLY: &str = "that key came too early to be an answer, wait a moment";
const STOP_ALL: &str = "esc again stops all the agents";
/// How often something that moves is drawn again.
const FRAME: Duration = Duration::from_millis(100);
/// While the opening moves.
const QUICK: Duration = Duration::from_millis(30);
const HINT: Duration = Duration::from_secs(2);
/// After this long the user may have gone to another window.
const LONG: Duration = Duration::from_secs(20);

pub struct Chat {
    pub(super) screen: Screen,
    keys: Option<Keys>,
    pub paint: Paint,
    pub view: View,
    /// The conversation.
    pub(super) page: Page,
    /// So many lines at its end are the last message as it was typed, with nothing after them yet.
    pub(super) echoed: usize,
    pub(super) undone: Undos,
    /// So many agents have their section in it.
    seated: usize,
    /// The agent whose own page is in its place.
    pub(super) opened: Option<usize>,
    /// The agent the user points at in the list above the box.
    pub(super) pointed: Option<usize>,
    /// Until the first message.
    pub opening: Option<Opening>,
    /// Where everything is, as it was drawn last.
    pub(super) areas: Areas,
    pub(super) drag: Option<Drag>,
    /// Copied text on its way to the clipboard.
    pub(super) copying: Option<JoinHandle<bool>>,
    pub(super) input: Input,
    /// Files for the message in it.
    pub(super) reading: Reading,
    pub(super) seat: Seat,
    /// Completions for the word being typed.
    pub(super) popup: Option<Menu>,
    /// The word whose completions were closed with Escape.
    unwanted: String,
    pub names: Vec<Item>,
    /// The project's, for after `@`.
    pub files: Vec<String>,
    used: Used,
    /// For questions beside the work.
    pub aside: Option<Aside>,
    pub(super) beside: Option<Beside>,
    pub(super) answered: Option<Answered>,
    /// What each line of the open list does, when it is that of ctrl-p.
    pub(super) actions: Option<Vec<Action>>,
    /// What the user wrote while something ran.
    pub pending: Pending,
    /// The turn before them was stopped or failed, so they wait for the user as well.
    pub(super) held: bool,
    /// So many events the session had before the turn that runs, or that `/undo` has stopped.
    pub(super) turn: Option<u64>,
    /// The user wants that turn undone, and that comes before anything that waits.
    undo_next: bool,
    /// What agents may do now.
    pub mode: Mode,
    /// Who works, and where: in the top edge of the box, the most important first.
    pub status: Vec<String>,
    /// What it costs.
    pub cost: String,
    /// What runs in the background.
    pub commands: Option<Commands>,
    /// What the user has allowed, to look at and take back also during a turn.
    pub gate: Option<Gate>,
    pub(super) hint: Option<(String, Instant)>,
    last_key: Instant,
    /// That key was for the box, and not for a question or a list.
    at_the_box: bool,
    /// The name of the project's folder.
    folder: String,
    /// How the last work ended, for a user who is elsewhere. `None` when they stopped it themselves.
    ended: Option<&'static str>,
    pub(super) busy: bool,
    /// The user said in a question that they trust the folder. What that switches on waits for the end
    /// of the turn that asked.
    pub trusted: bool,
    /// The terminal closed, or the user wants out in the middle of a turn.
    pub leaving: bool,
    /// What the terminal says when the chat has gone, however it ends. The conversation is not in there.
    pub parting: Option<String>,
    live: LiveSink,
    events: UnboundedReceiver<LiveEvent>,
    asked: UnboundedReceiver<Asking>,
    approver: Arc<dyn Approver>,
    stop: Pin<Box<dyn Future<Output = bool>>>,
}

/// Who has the place at the bottom.
pub(super) enum Seat {
    Typing,
    Asked(Box<Asked>),
    Picking(String, Menu),
}

/// What the user did that the chat itself cannot handle.
#[derive(Debug, PartialEq, Eq)]
pub enum Did {
    Sent(String),
    /// The same for after what runs now.
    Kept(String),
    Picked(Option<usize>),
    /// The answer to a question of the chat itself.
    Told(Option<Reply>),
    /// Open the user's editor with these words, or with what is in the box.
    Edit(Option<String>),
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
        let keys = keys();
        let used = crate::config::user_data_dir().join("files.jsonl");
        let mut chat = Self::on(screen, keys, Paint::detect(), input, workspace.root());
        chat.used = Used::in_file(used, workspace.root());
        Ok(chat)
    }

    fn on(screen: Screen, keys: Keys, paint: Paint, input: Input, root: &Path) -> Self {
        let (live, events) = unbounded_channel();
        let (asking, asked) = unbounded_channel();
        Self {
            view: View::new(paint, root),
            screen,
            keys: Some(keys),
            paint,
            page: Page::default(),
            echoed: 0,
            undone: Undos::new(),
            seated: 0,
            opened: None,
            pointed: None,
            opening: None,
            areas: Areas::default(),
            drag: None,
            copying: None,
            input,
            reading: Reading::default(),
            seat: Seat::Typing,
            popup: None,
            unwanted: String::new(),
            names: Vec::new(),
            files: Vec::new(),
            used: Used::default(),
            aside: None,
            beside: None,
            answered: None,
            actions: None,
            pending: Pending::default(),
            held: false,
            turn: None,
            undo_next: false,
            mode: Mode::Ask,
            status: Vec::new(),
            cost: String::new(),
            commands: None,
            gate: None,
            hint: None,
            last_key: Instant::now(),
            at_the_box: false,
            folder: root.file_name().unwrap_or_default().display().to_string(),
            ended: None,
            busy: false,
            trusted: false,
            leaving: false,
            parting: None,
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

    /// Put lines at the end of the conversation.
    pub fn show(&mut self, lines: Lines) {
        if !lines.is_empty() {
            self.echoed = 0;
        }
        self.page.add(lines);
    }

    /// The same for text from Varuna itself.
    pub fn say(&mut self, text: &str) {
        let text = text.replace('\t', "    ");
        let lines = text.strip_suffix('\n').unwrap_or(&text).split('\n');
        for line in lines.map(Line::said) {
            self.view.shown(&line);
            self.show(vec![line]);
        }
    }

    /// Everything in the window so far, for a terminal that keeps it.
    pub fn said(&self) -> String {
        self.page.printed(self.paint, screen::size().0)
    }

    /// What the user wrote, as part of the conversation.
    pub fn echo(&mut self, message: &str) {
        let held = self.input.files.named_in(message).into_iter();
        self.echo_with(message, &held.map(|held| held.file).collect::<Vec<_>>());
    }

    pub(super) fn echo_with(&mut self, message: &str, files: &[Attachment]) {
        self.opening = None;
        let gap = (!self.page.ends_blank()).then(Line::blank);
        let message = Line::message(message);
        self.view.shown(&message);
        self.view.next_reply();
        let lines = gap.into_iter().chain([message]);
        let lines: Lines = lines.chain(attach::lines(self.paint, files)).collect();
        let count = lines.len();
        self.show(lines);
        self.echoed = count;
        self.go_to_end();
    }

    /// A finished reply that did not arrive piece by piece.
    pub fn answer(&mut self, text: &str) {
        let lines = self.view.reply(text);
        self.show(lines);
    }

    /// Begin again with an empty window.
    pub fn clear(&mut self) {
        self.page = Page::default();
        self.echoed = 0;
        self.undone.clear();
        self.seated = 0;
        self.view.clear();
        self.opened = None;
        self.pointed = None;
        self.drag = None;
    }

    /// Back to the conversation, and to its end.
    pub(super) fn go_to_end(&mut self) {
        self.opened = None;
        self.pointed = None;
        self.page.go_to_end();
    }

    /// Put the box back in its place. A question that nobody waits for any more ends here.
    fn clear_seat(&mut self) {
        // These have nothing to do with the work that has ended.
        let is_beside = match &self.seat {
            Seat::Asked(asked) => asked.is_to_read(),
            Seat::Picking(..) => self.actions.is_some(),
            Seat::Typing => false,
        };
        if is_beside {
            return;
        }
        let seat = std::mem::replace(&mut self.seat, Seat::Typing);
        if let Seat::Asked(asked) = seat {
            let lines = asked.dropped(self.paint);
            self.card(lines);
        }
    }

    /// A question and its answer, as they stay in the conversation.
    fn card(&mut self, lines: Lines) {
        if lines.is_empty() {
            return;
        }
        let gap = !self.page.ends_blank();
        self.show(gap.then(Line::blank).into_iter().chain(lines).collect());
        self.view.stepped();
    }

    pub fn hint(&mut self, text: &str) {
        self.hint = Some((plain(text), Instant::now()));
    }

    /// The next message: one that was waiting, or what the user sends now. `None` means leave.
    pub fn waiting(&mut self) -> Option<String> {
        if std::mem::take(&mut self.undo_next) {
            return Some(UNDO.into());
        }
        if self.held {
            return None;
        }
        self.pending.take_first()
    }

    /// Give back a message whose turn did not run. It goes again when the user says so.
    pub fn give_back(&mut self, message: &str) {
        self.pending.put_back(message);
        self.held = true;
    }

    /// Go on with what was held, because its trouble is gone.
    pub fn release(&mut self) {
        self.held = false;
    }

    /// Whatever is waiting was written for after a finished turn, and this one is not.
    pub fn hold(&mut self) {
        self.held = !self.pending.is_empty();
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
                () = at(limit) => self.quit(),
                did = self.next() => match did {
                    Did::Sent(message) if ["/exit", "/quit"].contains(&message.as_str()) => {
                        self.leaving = true;
                        cancel.cancel();
                    }
                    Did::Sent(message) if message == UNDO && self.turn.is_some() => {
                        self.undo_next = true;
                        cancel.cancel();
                        self.hint("stopping, and then this goes back");
                    }
                    Did::Sent(message) => {
                        self.go_to_end();
                        if !self.permissions(&message) && !self.ask_beside(&message) {
                            self.pending.add(&message, When::NextStep);
                        }
                    }
                    Did::Kept(message) => self.pending.add(&message, When::Afterwards),
                    Did::Quit if cancel.is_cancelled() => self.quit(),
                    Did::Leave => {
                        self.leaving = true;
                        cancel.cancel();
                        limit = limit.or(Some(Instant::now() + LEAVE_LIMIT));
                    }
                    Did::Stop | Did::Quit => {
                        cancel.cancel();
                        self.hint("stopping, ctrl-c again to quit now");
                    }
                    Did::NextMode => self.next_mode(),
                    Did::Edit(words) => {
                        if let Some(result) = self.write_beside(words, &mut work).await {
                            break result;
                        }
                    }
                    Did::Picked(_) | Did::Told(_) => {}
                },
            }
        };
        self.drain(Duration::MAX);
        let last = self.view.end(Instant::now());
        self.show(last);
        self.busy = false;
        self.pointed = None;
        self.hint = None;
        if begun.elapsed() > LONG {
            self.screen.bell();
        }
        self.ended = (!cancel.is_cancelled()).then_some("It is done.");
        self.clear_seat();
        self.pending.settle();
        self.held = !self.pending.is_empty() && (self.held || cancel.is_cancelled());
        self.turn = self.turn.filter(|_| self.undo_next);
        result
    }

    /// The next mode in the middle of a turn.
    fn next_mode(&mut self) {
        let Some(gate) = &self.gate else {
            return;
        };
        let policy = gate.policy();
        policy.set_mode(policy.mode().next());
        self.mode = policy.mode();
        // One that may still write is named as long as it does.
        if policy.is_bound() && !policy.leaves_a_writer() {
            self.hint(BOUND);
        }
    }

    /// `/permissions` in the middle of a turn. A yes that is taken back must not hold until the end of it.
    fn permissions(&mut self, message: &str) -> bool {
        let wish = message.strip_prefix("/permissions");
        let wish = wish.filter(|rest| rest.is_empty() || rest.starts_with(' '));
        let (Some(wish), Some(gate)) = (wish, &self.gate) else {
            return false;
        };
        let done = commands::permissions(gate, wish.trim());
        let said = done.unwrap_or_else(|error| refusal(self.paint, &error));
        self.echo(message);
        self.say(&said);
        true
    }

    /// Leave now, with the terminal as it was.
    fn quit(&mut self) -> ! {
        self.part();
        super::quit()
    }

    /// Give the terminal back for good, and say there how to go on.
    fn part(&mut self) {
        self.screen.pause();
        if let Some(line) = self.parting.take() {
            // Not `println`, whose failure would be a crash on the way out.
            let _ = writeln!(std::io::stdout(), "{line}");
        }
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
        self.actions = None;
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

    /// Ask the user something. `None` when they went back.
    pub async fn ask(&mut self, panel: Panel) -> Option<Reply> {
        self.popup = None;
        self.tell("There is a question for you.");
        let mut asked = Asked::by_chat(panel);
        // It mostly follows something the user has just picked. The box would show a password.
        if self.at_the_box && !self.input.is_empty() && !asked.panel.hidden() {
            asked.panel.let_write();
        }
        self.seat = Seat::Asked(Box::new(asked));
        while !self.leaving {
            if let Did::Told(answer) = self.next().await {
                return answer;
            }
        }
        self.seat = Seat::Typing;
        None
    }

    /// The last work ended before it was done.
    pub fn cut_short(&mut self) {
        self.ended = self.ended.and(Some("It stopped before it was done."));
    }

    /// Nothing goes on without the user now. Say so if they are elsewhere.
    pub fn tell_the_end(&mut self) {
        if let Some(how) = self
            .ended
            .take()
            .filter(|_| self.pending.is_empty() || self.held)
        {
            self.tell(how);
        }
    }

    /// A message for a user who is elsewhere. It can be read on a locked screen, so it says nothing of
    /// what is in the chat.
    pub fn tell(&self, text: &str) {
        self.screen
            .tell(&format!("Varuna in {}", self.folder), text);
    }

    /// Give the terminal to another program and take it back afterwards. `what` it is stands above it.
    pub async fn lend<T>(&mut self, what: &str, work: impl Future<Output = T>) -> Result<T> {
        self.keys = None;
        self.screen.pause();
        // It is only a title: the program itself says if the terminal has gone.
        let _ = writeln!(std::io::stdout(), "{}", self.paint.dim(what));
        let result = self.beside(work).await;
        // It may have stopped in the middle of a line, and the next words out here are ours.
        let _ = write!(std::io::stdout(), "\r\n");
        if let Err(error) = self.screen.resume() {
            // The terminal has gone, and without keys nobody could ever end the chat.
            self.leaving = true;
            return Err(error);
        }
        self.keys = Some(keys());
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
        // A terminal that closes ends the other program too, and its end may be seen before the signal.
        // The new listener is there before the old one is asked for the last time, so none gets lost.
        let before = std::mem::replace(&mut self.stop, Box::pin(stop_signal()));
        if limit.is_some() || before.now_or_never() == Some(false) {
            self.stop = Box::pin(std::future::ready(false));
        }
        result
    }

    /// Wait for one thing to happen, and handle it here if possible. Safe to drop at any time.
    pub async fn next(&mut self) -> Did {
        loop {
            self.redraw();
            let beat = self.beat();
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
                done = aside::answered(&mut self.beside), if matches!(self.seat, Seat::Typing) => {
                    self.answered_beside(done);
                    None
                }
                () = gone(&mut self.seat) => {
                    self.clear_seat();
                    None
                }
                // A message that waits for it goes to whoever reads what the user types.
                (text, found) = self.reading.next(), if matches!(self.seat, Seat::Typing) => {
                    self.has_read(&text, found)
                }
                taken = copied(&mut self.copying) => {
                    self.copied(taken);
                    None
                }
                _ = &mut self.stop => {
                    self.stop = Box::pin(stop_signal());
                    self.leaving = true;
                    Some(Did::Leave)
                }
                () = pause(beat) => {
                    self.drag_on();
                    None
                }
            };
            if let Some(did) = did {
                return did;
            }
        }
    }

    /// How long the picture stays as it is when nothing happens. `None` when nothing in it moves.
    fn beat(&self) -> Option<Duration> {
        if self.opening.as_ref().is_some_and(Opening::moves) {
            return Some(QUICK);
        }
        let moves = self.busy || self.hint.is_some() || self.drag.is_some();
        moves.then_some(FRAME)
    }

    pub(super) fn take(&mut self, event: &LiveEvent) {
        self.take_at(event, Instant::now());
    }

    pub(super) fn take_at(&mut self, event: &LiveEvent, now: Instant) {
        // The agents get their places when the first of them begins, and not when they are named: the
        // user may have to allow it first.
        if self.view.meet(event, now) {
            self.seat_team();
        }
        if let LiveEvent::Answer { agent, text } = event {
            let (at, lines) = self.view.answer(agent, text, now);
            self.page.answer(at, lines);
            return;
        }
        if let LiveEvent::Message {
            text,
            events,
            files,
        } = event
        {
            let (before, said) = self.view.heard(text, files);
            self.show(before);
            // It can be taken back without what came before it.
            self.page.mark(self.page.len(), *events);
            self.show(said);
            return;
        }
        let lines = self.view.event(event, now);
        self.show(lines);
    }

    /// Give each new agent its section in the conversation.
    fn seat_team(&mut self) {
        // Those of an earlier turn that never began have none.
        self.seated = self.seated.max(self.view.team.first());
        while self.seated < self.view.team.len() {
            let before = self.view.pause();
            self.show(before);
            self.page.add_agent(self.seated);
            self.echoed = 0;
            self.view.team_shown();
            self.seated += 1;
        }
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
        self.popup = None;
        // Whatever was said or done before it stays above it.
        let before = self.view.pause();
        self.show(before);
        let paint = self.paint;
        // Behind an answer the user is answering. After a pause nobody knows, and a message may go on.
        let is_answering = !self.at_the_box && self.last_key.elapsed() < SETTLE;
        let mut asked = match asking {
            Asking::Approval(question) => {
                let who = self.view.asker(question.wish.who.as_deref()).to_owned();
                self.tell(&format!("{who} needs your permission."));
                let careful = !self.input.is_empty();
                Asked::permission(*question, &who, careful, paint)
            }
            Asking::Open {
                who,
                text,
                options,
                answer,
            } => {
                let who = self.view.asker(who.as_deref()).to_owned();
                self.tell(&format!("{who} has a question for you."));
                Asked::by_model(&text, options, answer, &who, paint)
            }
        };
        if !self.input.is_empty() && !is_answering {
            asked.panel.let_write();
        }
        self.screen.bell();
        self.seat = Seat::Asked(Box::new(asked));
    }

    fn terminal(&mut self, event: Event) -> Option<Did> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let quiet = self.last_key.elapsed();
                self.last_key = Instant::now();
                self.key(&key, quiet)
            }
            // Older versions of the Windows Terminal do this for a picture (from opencode).
            Event::Paste(text) if text.is_empty() => {
                self.paste_copied();
                None
            }
            Event::Paste(text) => {
                let quiet = std::mem::replace(&mut self.last_key, Instant::now()).elapsed();
                match &mut self.seat {
                    Seat::Asked(asked) if asked.panel.hears_a_message() => {
                        self.at_the_box = true;
                        self.paste(&text);
                    }
                    Seat::Asked(asked) => match asked.settled(quiet) {
                        true => {
                            asked.panel.paste(&text);
                            let stray = asked.panel.stray();
                            if !stray.is_empty() {
                                self.paste(&stray);
                                self.hint(IN_THE_BOX);
                            }
                        }
                        // The box would show it.
                        false if asked.panel.hidden() => self.hint(TOO_EARLY),
                        false => {
                            self.paste(&text);
                            self.hint(IN_THE_BOX);
                        }
                    },
                    Seat::Picking(..) => {}
                    Seat::Typing => {
                        self.at_the_box = true;
                        self.pointed = None;
                        self.paste(&text);
                        self.suggest();
                    }
                }
                None
            }
            Event::Mouse(event) => self.mouse(&event),
            Event::FocusLost => {
                self.screen.is_in_front(false);
                None
            }
            Event::FocusGained => {
                self.screen.is_in_front(true);
                if let Seat::Asked(asked) = &mut self.seat {
                    asked.seen_anew();
                }
                None
            }
            Event::Resize(..) => {
                self.drag = None;
                self.screen.resized();
                None
            }
            _ => None,
        }
    }

    /// `quiet` is how long no key had been pressed before this one.
    pub(super) fn key(&mut self, key: &KeyEvent, quiet: Duration) -> Option<Did> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && key.code == KeyCode::Char('o') {
            let shown = self.view.toggle_details();
            if !shown.is_empty() {
                self.show(shown);
                self.view.stepped();
                self.go_to_end();
            }
            self.hint(if self.view.details {
                "showing everything from now on"
            } else {
                "showing the short form from now on"
            });
            return None;
        }
        if control && key.code == KeyCode::Char('t') {
            if !self.fold_todos() {
                self.hint("there is no list of tasks to open");
            }
            return None;
        }
        // Some terminals keep ctrl-v for themselves, so alt-v does the same.
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if control != alt && key.code == KeyCode::Char('v') {
            self.paste_copied();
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
        if let Seat::Asked(asked) = &mut self.seat {
            // Someone who scrolls in it after a pause has seen it too.
            asked.settled(quiet);
        }
        if self.scrolling(key) {
            return None;
        }
        if matches!(self.seat, Seat::Picking(..)) {
            self.at_the_box = false;
        }
        match std::mem::replace(&mut self.seat, Seat::Typing) {
            Seat::Typing => {
                self.at_the_box = true;
                self.typing(key)
            }
            Seat::Asked(asked) => self.answering(asked, key, quiet),
            Seat::Picking(title, mut menu)
                if menu.is_message() && matches!(key.code, KeyCode::Enter | KeyCode::Esc) =>
            {
                if !self.input.is_empty() {
                    self.input.paste(" ");
                }
                self.input.paste(&menu.take_message());
                self.hint(KEPT);
                self.seat = Seat::Picking(title, menu);
                None
            }
            Seat::Picking(title, mut menu) => match menu.key(key) {
                Answer::Open => {
                    self.seat = Seat::Picking(title, menu);
                    None
                }
                Answer::Closed if self.actions.is_some() => self.act(None),
                Answer::Picked(at) if self.actions.is_some() => self.act(Some(at)),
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

    /// Keys that go back and forth in what is in view. Whether this was one.
    fn scrolling(&mut self, key: &KeyEvent) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Seat::Asked(asked) = &mut self.seat {
            let place = &self.areas.panel;
            let height = place.body.len();
            let long = place.long;
            if let Some(by) = asked.panel.moves(key, height).filter(|_| long) {
                asked.panel.scroll(by, self.paint, place.wide, height);
                return true;
            }
        }
        let typing = matches!(self.seat, Seat::Typing);
        let free = typing && self.input.is_empty();
        let page = isize::try_from(self.areas.page.len().saturating_sub(1).max(1)).unwrap_or(1);
        match key.code {
            KeyCode::PageUp => self.scroll(-page),
            KeyCode::PageDown => self.scroll(page),
            KeyCode::Home if control || free => self.with_page(|page, _| page.go_to_start()),
            KeyCode::End if control || free => self.with_page(|page, _| page.go_to_end()),
            _ => return false,
        }
        true
    }

    /// Move the page in view, back when `by` is negative.
    pub(super) fn scroll(&mut self, by: isize) {
        self.with_page(|page, pane| page.scroll(by, pane));
    }

    fn answering(&mut self, mut asked: Box<Asked>, key: &KeyEvent, quiet: Duration) -> Option<Did> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let stop = control && matches!(key.code, KeyCode::Char('c' | 'd'));
        if stop && asked.is_to_read() {
            return self.replied(asked, Some(Reply::Back));
        }
        if stop {
            let who = asked.agent();
            let after = asked.stopped(self.paint);
            return self.after(after, who).or(Some(Did::Quit));
        }
        let hidden = asked.panel.hidden();
        if asked.panel.hears_a_message() {
            let handled = match key.code {
                KeyCode::Char(_) | KeyCode::Backspace => {
                    self.at_the_box = true;
                    self.input.key(key);
                    true
                }
                // It was to send the message. Whoever presses it twice has still not read the question.
                KeyCode::Enter => {
                    self.at_the_box = false;
                    asked.panel.attend();
                    asked.seen_anew();
                    self.hint(YOUR_TURN);
                    true
                }
                _ => false,
            };
            if handled {
                self.seat = Seat::Asked(asked);
                return None;
            }
        }
        if !asked.settled(quiet) {
            // A hasty "y" with no message begun is not the start of one.
            let writing = !self.input.is_empty() && !hidden;
            let letter = match key.code {
                KeyCode::Char(letter) if !control => Some(letter),
                _ => None,
            };
            if writing && !matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
                self.at_the_box = true;
                self.input.key(key);
            } else if let Some(words) = letter.and_then(|letter| asked.panel.too_early(letter)) {
                self.at_the_box = true;
                self.input.paste(&words);
            } else {
                self.hint(TOO_EARLY);
            }
            self.seat = Seat::Asked(asked);
            return None;
        }
        let reply = asked.panel.key(key);
        self.input.paste(&asked.panel.stray());
        self.replied(asked, reply)
    }

    /// Go on after a key or a click in a question.
    pub(super) fn replied(&mut self, asked: Box<Asked>, reply: Option<Reply>) -> Option<Did> {
        self.at_the_box = false;
        let who = asked.agent();
        let after = match reply {
            Some(reply) => asked.answered(reply, self.paint),
            None => After::Open(asked),
        };
        self.after(after, who)
    }

    /// `who` asked, as in `Wish`.
    fn after(&mut self, after: After, who: Option<String>) -> Option<Did> {
        match after {
            After::Open(asked) => self.seat = Seat::Asked(asked),
            After::Told(answer) => return Some(Did::Told(answer)),
            After::Read(text) => {
                if let Some(text) = text {
                    self.copy(text);
                }
            }
            After::Done {
                lines,
                call,
                trusted,
            } => {
                self.trusted |= trusted;
                self.card(lines);
                if let Some((id, allowed)) = call {
                    self.view
                        .answered(who.as_deref(), &id, allowed, Instant::now());
                }
            }
        }
        None
    }

    /// Whether this is what the user was last told, a moment ago.
    pub(super) fn told(&self, hint: &str) -> bool {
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
        if let Some(did) = self.about_waiting(key).or_else(|| self.completing(key)) {
            return did;
        }
        if self.among_agents(key) {
            return None;
        }
        match key.code {
            _ if self.input.sends(key) => return self.send(false),
            KeyCode::Esc if self.stop_reading() => return None,
            KeyCode::Char('p') if control => {
                self.show_actions();
                return None;
            }
            KeyCode::Char('c') if control && self.busy => return Some(Did::Quit),
            KeyCode::Char('c') if control => {
                if !self.input.is_empty() {
                    self.stop_reading();
                    self.input.set("");
                    self.popup = None;
                } else if self.told(LEAVE) {
                    return Some(Did::Leave);
                } else {
                    self.hint(LEAVE);
                }
                return None;
            }
            KeyCode::Char('d') if control && self.input.is_empty() => {
                return Some(Did::Leave);
            }
            KeyCode::Esc if self.input.is_for_shell() => {
                self.input.leave_shell();
                self.suggest();
                return None;
            }
            // The work of several agents is a lot to throw away by mistake.
            KeyCode::Esc if self.busy && self.view.team.size() > 1 && !self.told(STOP_ALL) => {
                self.hint(STOP_ALL);
                return None;
            }
            KeyCode::Esc if self.busy => return Some(Did::Stop),
            KeyCode::Esc if !self.page.follows() => {
                self.page.go_to_end();
                return None;
            }
            KeyCode::BackTab => {
                // It would cover the name of the new mode.
                self.hint = None;
                return Some(Did::NextMode);
            }
            _ => {}
        }
        self.go_on_writing();
        self.input.key(key);
        // The arrows go through earlier messages, and a list would take them over.
        if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.suggest();
        }
        self.read_mentions(false);
        None
    }

    /// Keys for the list of agents above the box, and for the page of one of them. Whether this was one.
    fn among_agents(&mut self, key: &KeyEvent) -> bool {
        let team = &self.view.team;
        let empty = self.input.is_empty() && key.modifiers.is_empty();
        let (first, last) = (team.first(), team.len().saturating_sub(1));
        match (self.pointed, self.opened, key.code) {
            (Some(at), _, KeyCode::Up) if at > first => self.pointed = Some(at - 1),
            (Some(_), _, KeyCode::Up | KeyCode::Esc) => self.pointed = None,
            (Some(at), _, KeyCode::Down) => self.pointed = Some((at + 1).min(last)),
            (Some(at), _, KeyCode::Enter) => self.open_agent(at),
            (None, Some(_), KeyCode::Esc) => self.opened = None,
            (None, Some(at), KeyCode::Left) if empty => self.open_agent(at.max(1) - 1),
            (None, Some(at), KeyCode::Right) if empty => self.open_agent((at + 1).min(last)),
            (None, _, KeyCode::Down) if empty && team.size() > 0 => {
                self.pointed = Some(self.opened.unwrap_or(first).max(first));
            }
            _ => {
                self.pointed = None;
                return false;
            }
        }
        true
    }

    /// Show all that one agent of a team says and does.
    pub(super) fn open_agent(&mut self, at: usize) {
        self.pointed = None;
        self.opened = Some(at);
        self.drag = None;
    }

    /// Keys for the list of completions. The outer `None` means the key was not for it.
    fn completing(&mut self, key: &KeyEvent) -> Option<Option<Did>> {
        let popup = self.popup.as_mut()?;
        let current = popup.current().map(|at| popup.items[at].clone());
        let exact = current
            .as_ref()
            .is_some_and(|item| item.label == self.input.word());
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                popup.key(key);
            }
            KeyCode::Esc => {
                self.popup = None;
                self.unwanted = self.input.word().into();
            }
            // What is in a folder comes next.
            KeyCode::Tab
                if !exact && let Some(folder) = current.as_ref().filter(|item| opens(item)) =>
            {
                self.input.complete(&folder.label);
                self.suggest();
            }
            KeyCode::Tab => self.complete(&current?),
            KeyCode::Enter if key.modifiers.is_empty() && !exact => self.complete(&current?),
            _ => return None,
        }
        Some(None)
    }

    fn complete(&mut self, item: &Item) {
        if let Some((path, _)) = complete::file_of(item) {
            self.used.pick(path);
        }
        self.input.complete(&format!("{} ", item.label));
        self.popup = None;
        self.read_mention(&item.label);
    }

    pub(super) fn suggest(&mut self) {
        let word = self.input.word().to_string();
        let command = word.starts_with('/') && self.input.at_first_word();
        let known = command || word.starts_with('@');
        if !known || word == self.unwanted || self.input.is_for_shell() {
            self.popup = None;
            return;
        }
        self.unwanted.clear();
        let items = complete::offered(&self.names, &self.files, &self.used, &word);
        self.popup = (!items.is_empty()).then(|| Menu::new(items, 0));
    }

    #[cfg(unix)]
    fn suspend(&mut self) {
        self.screen.pause();
        // SAFETY: raising a signal on ourselves; the shell continues us later.
        unsafe { libc::raise(libc::SIGTSTP) };
        // Without a terminal there is nothing left to draw on, and the next read says so.
        let _ = self.screen.resume();
    }

    fn redraw(&mut self) {
        let old = |(_, at): &(String, Instant)| at.elapsed() > HINT;
        if self.hint.as_ref().is_some_and(old) {
            self.hint = None;
        }
        let (rows, cursor) = self.compose();
        self.screen.draw(&rows, cursor);
        if let Seat::Asked(asked) = &mut self.seat
            && !self.areas.panel.unseen
        {
            asked.shown();
        }
    }

    /// Copied text has reached the clipboard here, or only the terminal was asked.
    fn copied(&mut self, taken: bool) {
        self.hint(match taken {
            true => "copied",
            false => "copied, if your terminal allows it. shift and drag always works",
        });
    }
}

/// A folder whose name can be typed on. In quotes it could not.
fn opens(item: &Item) -> bool {
    let is_folder = complete::file_of(item).is_some_and(|(_, is_folder)| is_folder);
    is_folder && !item.label.ends_with('"')
}

impl Drop for Chat {
    fn drop(&mut self) {
        self.part();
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

async fn pause(time: Option<Duration>) {
    match time {
        Some(time) => tokio::time::sleep(time).await,
        None => std::future::pending().await,
    }
}

/// Resolves when nobody waits for the answer to the open question any more.
async fn gone(seat: &mut Seat) {
    match seat {
        Seat::Asked(asked) => asked.gone().await,
        _ => std::future::pending().await,
    }
}

/// Whether the clipboard took what was copied.
async fn copied(copying: &mut Option<JoinHandle<bool>>) -> bool {
    let Some(task) = copying else {
        return std::future::pending().await;
    };
    let taken = task.await.unwrap_or(false);
    *copying = None;
    taken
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
pub mod tests;
