//! One task for codex. `codex app-server` says all that it does and asks before it acts, so that is how it
//! is run. `codex exec` can do neither, and is for a codex too old for the other.

mod apart;
mod ask;
mod files;
mod limits;
mod news;
mod open;

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::parse::{Parsed, text};
use super::rpc::{self, Fault, Message, Peer};
use crate::backends::effort;
use crate::permissions::Consent;
use crate::process::{self, End, Placeholders};
use crate::protocol::{Delegation, Enclosed, Inbox, LiveSink, Running};
pub(crate) use apart::clear_leftovers;
pub(super) use apart::set_apart;
use ask::{Barred, Question, Reply};
pub(super) use files::Files;
use limits::Limits;
use news::News;
pub(super) use open::Home;

/// Each answer before the work begins. Codex gives them in a tenth of a second.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);
/// It reads the whole conversation first.
const RESUME_LIMIT: Duration = Duration::from_secs(30);
/// From our word to stop until it says that it has.
const STOP_LIMIT: Duration = Duration::from_secs(3);
/// For a command that does nothing. It takes a tenth of a second.
const TRIAL_LIMIT: Duration = Duration::from_secs(10);
/// Of what the sandbox says, in bytes.
const MAX_REASON: usize = 4 << 10;
/// What a user can do about a codex that is too old. A very old one does not have this command.
pub(super) const UPDATE: &str =
    "Update it with `codex update`, or the way you installed it if it does not know that.";
/// What codex says about a conversation that it does not have. It has no number for it.
const LOST: [&str; 2] = ["no rollout found for thread id", "invalid session id"];

/// The arguments of the program that `talk` talks to.
pub(super) fn server_args(task: &Delegation) -> Vec<OsString> {
    let mut args = vec!["app-server".into()];
    args.extend(limits::first_flags(task));
    args
}

/// What a codex that is only asked by `greets` starts with.
pub(super) fn greeting_args() -> Vec<OsString> {
    let mut args = vec!["app-server".into()];
    args.extend(limits::silent_flags());
    args
}

/// Whether this codex takes a conversation in which our limits stay between the two of us. An older one does
/// not know the command. Its settings can hold keys, so they are looked at here, where nothing is written down.
pub(super) async fn greets(command: Command, limit: Duration) -> bool {
    let limits = process::Limits::total(limit);
    // It has to be waited for: codex leaves without an answer when its input ends too early.
    let greet = async |peer: &mut Peer| {
        if peer.ask("initialize", about_us(), limit).await.is_err() {
            return false;
        }
        peer.tell("initialized");
        let settings = peer.ask("config/read", json!({}), limit).await;
        settings.is_ok_and(|settings| limits::is_silent(&settings["config"]))
    };
    let talked = rpc::converse(command, limits, |_| {}, greet).await;
    talked.is_ok_and(|(_, greeted)| greeted)
}

fn about_us() -> Value {
    json!({
        "clientInfo": {"name": "varuna", "title": "Varuna", "version": env!("CARGO_PKG_VERSION")},
        // Only then a question about a command says what it may do beyond the sandbox.
        "capabilities": {"experimentalApi": true},
    })
}

/// What the model has to know about its limits. `converses` is whether codex can ask us.
pub(super) fn in_words(task: &Delegation, converses: bool) -> String {
    let files = Files::default();
    let limits = match converses {
        true => Limits::of(task, &files),
        false => Limits::unasked(task, &files),
    };
    limits.in_words()
}

/// Why no command can run within the limits here, if so. Without this the user would only see each of them
/// fail: the sandbox needs something that this computer does not have, or a newer codex means something else.
pub(super) async fn stuck(
    mut command: Command,
    task: &Delegation,
    files: &Files,
) -> Option<String> {
    command
        .args(limits::trial(task, files))
        .current_dir(&task.workdir);
    // Codex counts there which of its sandboxes share a folder. The task itself says when it cannot be made.
    let _left = set_apart(&mut command, task).ok()?;
    let never = CancellationToken::new();
    let said = process::capture(command, None, TRIAL_LIMIT, MAX_REASON, &never);
    // Whoever cannot even start it hears that from the task itself, and a busy computer says nothing.
    let said = said.await.ok().filter(|said| said.end == End::Exited)?;
    if said.status.success() {
        return None;
    }
    let mut lines = said
        .stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    Some(
        lines
            .next_back()
            .map_or("it gave no reason".into(), without_paths),
    )
}

/// Everybody who looks at the screen reads it, and a path in there can be that of a private file.
fn without_paths(why: &str) -> String {
    let parts = why.split(": ").map(|part| {
        let slash = part.find(['/', '\\']);
        let path = slash.map(|at| part[..at].rfind(' ').map_or(0, |space| space + 1));
        let is_quote = |&(at, letter): &(usize, char)| {
            "\"'`‘“".contains(letter) && (at == 0 || part[..at].ends_with([' ', '(']))
        };
        let quoted = part.char_indices().find(is_quote).map(|(at, _)| at);
        // It can have spaces, so the rest of this part goes as well.
        match path.into_iter().chain(quoted).min() {
            Some(at) => format!("{}…", &part[..at]),
            None => part.to_owned(),
        }
    });
    parts.collect::<Vec<_>>().join(": ")
}

/// The arguments for `codex exec`.
pub(super) fn exec_args(task: &Delegation, files: &Files) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["exec", "--json", "--skip-git-repo-check", "-C"]
        .map(OsString::from)
        .into();
    args.push(task.workdir.clone().into());
    args.extend(Limits::unasked(task, files).as_flags(task));
    let (model, effort) = effort::of_agent(task.model.as_deref());
    args.extend(model.map(|m| format!("--model={m}").into()));
    if let Some(effort) = effort {
        args.push("-c".into());
        args.push(format!("model_reasoning_effort=\"{effort}\"").into());
    }
    for Enclosed { path, .. } in task.pictures() {
        // It splits at a comma. The task names the place as well.
        if !path.to_string_lossy().contains(',') {
            let mut arg = OsString::from("--image=");
            arg.push(path);
            args.push(arg);
        }
    }
    // `resume` has fewer flags of its own, so the ones above must come first.
    match &task.resume {
        Some(id) => args.extend(["resume", id, "-"].map(OsString::from)),
        None => args.push("-".into()),
    }
    args
}

/// What codex gets to do.
pub(super) struct Order<'a> {
    pub task: &'a Delegation,
    pub prompt: String,
    pub files: &'a Files,
}

/// Does the task with the codex at the other end of `peer`, up to the end of the turn or to a stop.
/// `waiting` counts what codex waits for, because it is silent meanwhile. `left` is what `set_apart` gave.
/// The caller closes `peer`.
pub(super) async fn talk(
    peer: &mut Peer,
    order: Order<'_>,
    live: &LiveSink,
    waiting: &AtomicUsize,
    left: &mut Placeholders,
    cancel: &CancellationToken,
) -> Parsed {
    let task = order.task;
    let limits = Limits::of(task, order.files);
    let writable = limits.writable(task);
    let started = tokio::select! {
        biased;
        // Codex stops by itself when nobody talks to it any more.
        () = cancel.cancelled() => return Parsed { cancelled: true, ..Parsed::default() },
        started = start(peer, order, &limits, live) => started,
    };
    let mut news = match started {
        Ok(news) => news,
        Err(failed) => return *failed,
    };
    let consent = task.consent.as_ref();
    let mut turn = Turn {
        peer,
        news: &mut news,
        left,
        open: HashMap::new(),
        told: HashSet::new(),
        steers: HashSet::new(),
        writable,
        inbox: task.messages.as_ref(),
        said: None,
    };
    turn.follow(consent, waiting, cancel).await;
    news.finish()
}

/// From the first word to a turn that runs, with the limits that we asked for or not at all.
async fn start<'a>(
    peer: &mut Peer,
    order: Order<'_>,
    limits: &Limits<'_>,
    live: &'a LiveSink,
) -> Result<News<'a>, Box<Parsed>> {
    let Order { task, prompt, .. } = order;
    peer.ask("initialize", about_us(), ANSWER_LIMIT)
        .await
        .map_err(|fault| not_started(fault, "It did not answer the first message."))?;
    peer.tell("initialized");
    let account = json!({"refreshToken": false});
    let account = peer.ask("account/read", account, ANSWER_LIMIT).await;
    let account =
        account.map_err(|fault| not_started(fault, "It did not say who is signed in."))?;
    if account["account"].is_null() && account["requiresOpenaiAuth"] == true {
        return Err(Box::new(Parsed {
            auth_failed: true,
            ..*failed("nobody is signed in to codex".into())
        }));
    }

    let mut params = limits.of_thread(task);
    let opened = if let Some(id) = &task.resume {
        params["threadId"] = json!(id);
        params["excludeTurns"] = json!(true);
        peer.ask("thread/resume", params, RESUME_LIMIT).await
    } else {
        peer.ask("thread/start", params, ANSWER_LIMIT).await
    };
    let opened = opened.map_err(|fault| match fault {
        Fault::Refused(why) if task.resume.is_some() && LOST.iter().any(|l| why.contains(l)) => {
            Box::new(Parsed {
                lost: true,
                ..*failed(why)
            })
        }
        fault => not_started(
            fault,
            "It did not open a conversation with the limits for this run.",
        ),
    })?;
    let differs = |difference| {
        failed(format!(
            "codex did not accept the limits for this run ({difference}). Nothing was started."
        ))
    };
    limits.check(&opened).map_err(differs)?;
    let thread = text(&opened["thread"], "id").to_owned();
    let features = limits::features_of(&thread);
    let features = peer.ask("experimentalFeature/list", features, ANSWER_LIMIT);
    let features = features
        .await
        .map_err(|fault| not_started(fault, "It did not say which features are on."))?;
    limits.check_features(&features).map_err(differs)?;
    if let Some(started) = &task.started {
        // Nobody listening just means nobody needs it early.
        let _ = started.send(thread.clone());
    }

    let mut input = vec![json!({"type": "text", "text": prompt})];
    input.extend(
        task.pictures()
            .map(|one| json!({"type": "localImage", "path": one.path})),
    );
    let mut params = json!({"threadId": thread, "input": input});
    let (model, effort) = effort::of_agent(task.model.as_deref());
    for (key, value) in [("model", model), ("effort", effort)] {
        if let Some(value) = value {
            params[key] = json!(value);
        }
    }
    let turn = peer.ask("turn/start", params, ANSWER_LIMIT).await;
    let turn = turn.map_err(|fault| {
        Box::new(Parsed {
            session: Some(thread.clone()),
            ..*not_started(fault, "It did not take the task.")
        })
    })?;
    let turn = text(&turn["turn"], "id").to_owned();
    Ok(News::new(thread, turn, live, task.resume.is_none()))
}

/// A run that failed before codex did anything.
fn failed(why: String) -> Box<Parsed> {
    Box::new(Parsed {
        error: Some(why),
        finished: true,
        ..Parsed::default()
    })
}

fn not_started(fault: Fault, what: &str) -> Box<Parsed> {
    match fault {
        Fault::Refused(why) => failed(format!("codex: {why}. {what} Nothing was started.")),
        Fault::Silent(limit) => failed(format!(
            "codex said nothing for {} seconds. {what} Nothing was started. {UPDATE}",
            limit.as_secs()
        )),
        // How it ended says more than this could.
        Fault::Gone => Box::default(),
    }
}

/// A question of codex that has no answer yet.
struct Open {
    id: Value,
    method: String,
    /// Codex does not need the answer any more.
    withdrawn: CancellationToken,
}

/// What the user said in the middle of the turn. Codex has it, and its model does not yet.
struct Said {
    /// Comes back with the message when the model gets it.
    name: String,
    request: u64,
}

struct Turn<'a, 'b> {
    peer: &'a mut Peer,
    news: &'a mut News<'b>,
    left: &'a mut Placeholders,
    /// By the id that codex gave them, as text.
    open: HashMap<String, Open>,
    /// Why something was refused, as codex has heard it.
    told: HashSet<String>,
    /// Those messages that codex has not confirmed.
    steers: HashSet<u64>,
    /// Where codex may write by now.
    writable: Vec<PathBuf>,
    inbox: Option<&'a Inbox>,
    said: Option<Said>,
}

impl Turn<'_, '_> {
    /// Up to the end of the turn, a stop, or the end of the program.
    async fn follow(
        &mut self,
        consent: Option<&Consent>,
        waiting: &AtomicUsize,
        cancel: &CancellationToken,
    ) {
        let mut asked = FuturesUnordered::new();
        loop {
            tokio::select! {
                // In this order: a stop before everything, and that a question was taken back before its answer.
                biased;
                () = cancel.cancelled() => {
                    // The user need not answer any more.
                    asked.clear();
                    return self.stop().await;
                }
                message = self.peer.next() => match message {
                    None => return,
                    Some(Message::Request { id, method, .. }) if self.open.contains_key(&id.to_string()) => {
                        self.refuse_both(&id, &method);
                    }
                    Some(Message::Request { id, method, params }) => {
                        if let Some((question, consent)) = self.question(&id, &method, &params, consent) {
                            let withdrawn = CancellationToken::new();
                            asked.push(answered(id.to_string(), question, consent, waiting, withdrawn.clone()));
                            self.open.insert(id.to_string(), Open { id, method, withdrawn });
                        }
                    }
                    Some(Message::News { method, params }) if method == "serverRequest/resolved" => {
                        if let Some(open) = self.open.remove(&params["requestId"].to_string()) {
                            open.withdrawn.cancel();
                        }
                    }
                    Some(Message::News { method, params }) => {
                        self.message_read(&method, &params).await;
                        if self.news.hear(&method, &params) {
                            return self.unheard();
                        }
                    }
                    Some(Message::Answer { to, result: Ok(_) }) => drop(self.steers.remove(&to)),
                    Some(Message::Answer { to, result: Err(_) }) => self.message_refused(to),
                },
                Some((id, reply)) = asked.next(), if !asked.is_empty() => {
                    // One that was taken back is no longer in there, and another may have its number by now.
                    if let Some(reply) = reply && let Some(open) = self.open.remove(&id) {
                        self.reply(&open, reply, consent);
                    }
                }
                words = next_message(self.inbox), if self.said.is_none() => self.pass_on(&words),
            }
        }
    }

    fn pass_on(&mut self, words: &str) {
        let name = Uuid::new_v4().to_string();
        let mut steer = self.news.steer(words);
        steer["clientUserMessageId"] = json!(name);
        let request = self.peer.request("turn/steer", steer);
        self.said = Some(Said { name, request });
    }

    /// Codex says yes to a message long before its model gets it. A stop in between loses it there, so
    /// it is the user's until then.
    async fn message_read(&mut self, method: &str, params: &Value) {
        let read = |said: &mut Said| news::is_read(method, params, &said.name);
        if let (Some(_), Some(inbox)) = (self.said.take_if(read), self.inbox) {
            inbox.taken();
            // Whoever keeps the conversation writes it down before the next news.
            tokio::task::yield_now().await;
        }
    }

    fn message_refused(&mut self, request: u64) {
        let refused = self.said.take_if(|said| said.request == request);
        if let (Some(_), Some(inbox)) = (refused, self.inbox) {
            inbox.refused();
        }
    }

    /// What codex asks, for the user or for the rules. `None` when it has been refused already.
    fn question<'c>(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        consent: Option<&'c Consent>,
    ) -> Option<(Question, &'c Consent)> {
        let changes = self.news.changes(text(params, "itemId"));
        // Without anybody to ask codex was told to ask nothing. This is for one that does all the same.
        let read = consent.map(|consent| {
            let question = ask::read(method, params, changes, &consent.workspace);
            (question, consent)
        });
        let notice = match read {
            Some((Ok(Question::Unclear(notice)), _)) => notice,
            Some((Ok(question), consent)) => {
                match question.holds(&self.writable, &consent.workspace) {
                    Ok(()) => return Some((question, consent)),
                    Err(barred) => {
                        self.bar(id, method, &barred);
                        return None;
                    }
                }
            }
            Some((Err(error), _)) => Some(format!("{error}. So it was refused")),
            None => None,
        };
        if let Some(notice) = notice {
            self.news.notice(&notice);
        }
        self.refuse(id, method);
        None
    }

    fn refuse(&self, id: &Value, method: &str) {
        match ask::no(method) {
            Some(no) => self.peer.answer(id, no),
            None => self.peer.refuse(id),
        }
    }

    /// An answer names nothing but the number. So with two questions under one, a yes to the first could count
    /// for the second, which nobody has seen.
    fn refuse_both(&mut self, id: &Value, method: &str) {
        let Some(first) = self.open.remove(&id.to_string()) else {
            return;
        };
        first.withdrawn.cancel();
        match first.method == method {
            true => self.refuse(id, method),
            false => self.peer.refuse(id),
        }
        self.news
            .notice("asked for two things under one number, so both were refused");
    }

    fn reply(&mut self, open: &Open, reply: Reply, consent: Option<&Consent>) {
        match reply {
            Reply::Yes {
                answer,
                what,
                opened,
                places,
            } => {
                let held = consent.map_or(Ok(()), |consent| {
                    ask::hold(&places, &self.writable, &consent.workspace)
                });
                if let Err(why) = held {
                    return self.bar(&open.id, &open.method, &Barred { what, why });
                }
                apart::watch(self.left, &opened);
                let written = places.into_iter().filter(|place| place.writes);
                self.writable.extend(written.map(|place| place.path));
                self.peer.answer(&open.id, answer);
            }
            Reply::Barred(barred) => self.bar(&open.id, &open.method, &barred),
            Reply::No { what, why } => {
                self.refuse(&open.id, &open.method);
                self.news.parsed.denied.extend(what.clone());
                // Codex's own answer for a no has no room for the reason.
                let bare = why == BARE_NO || why.is_empty();
                if !bare && self.told.insert(why.clone()) {
                    let what = what.unwrap_or_else(|| "That".into());
                    self.explain(&format!("`{what}` was not allowed. {why}"));
                }
            }
        }
    }

    fn explain(&mut self, why: &str) {
        let steer = self.news.steer(why);
        self.steers.insert(self.peer.request("turn/steer", steer));
    }

    /// Refuses what no yes can be given to. The model does not hear what it was, because that can say where a
    /// link of the user's leads.
    fn bar(&mut self, id: &Value, method: &str, barred: &Barred) {
        let Barred { what, why } = barred;
        self.refuse(id, method);
        self.news.notice(&format!("`{what}` was refused. {why}"));
        if self.told.insert((*why).to_owned()) {
            self.explain(&format!("What you asked for was not allowed. {why}"));
        }
    }

    /// The turn is over, and codex did not take everything that the user said in it.
    fn unheard(&mut self) {
        if !self.steers.is_empty() {
            self.news
                .notice("it had ended before it could read why something was refused");
        }
    }

    /// Everything that is asked is refused, and codex gets a moment to end its turn, so that the
    /// conversation can go on later.
    async fn stop(&mut self) {
        self.news.parsed.cancelled = true;
        for (_, open) in self.open.drain().collect::<Vec<_>>() {
            self.refuse(&open.id, &open.method);
        }
        self.peer.request("turn/interrupt", self.news.of_turn());
        let last_words = async {
            while let Some(message) = self.peer.next().await {
                match message {
                    Message::Request { id, method, .. } => self.refuse(&id, &method),
                    Message::News { method, params } => {
                        // Before this it had no turn that could be stopped, and said so.
                        if method == "turn/started" {
                            self.peer.request("turn/interrupt", self.news.of_turn());
                        }
                        self.message_read(&method, &params).await;
                        if self.news.hear(&method, &params) {
                            break;
                        }
                    }
                    Message::Answer { .. } => {}
                }
            }
        };
        // One that does not listen is ended by the caller.
        let _ = timeout(STOP_LIMIT, last_words).await;
    }
}

async fn next_message(inbox: Option<&Inbox>) -> String {
    match inbox {
        Some(inbox) => inbox.next().await,
        None => std::future::pending().await,
    }
}

/// How a no without words arrives from the user.
const BARE_NO: &str = "The user said no.";

/// The answer to one question, or nothing when codex took it back.
async fn answered(
    id: String,
    question: Question,
    consent: &Consent,
    waiting: &AtomicUsize,
    withdrawn: CancellationToken,
) -> (String, Option<Reply>) {
    let _waits = Running::new(waiting);
    let reply = tokio::select! {
        biased;
        () = withdrawn.cancelled() => None,
        reply = question.put(consent) => Some(reply),
    };
    (id, reply)
}

#[cfg(test)]
mod tests;
