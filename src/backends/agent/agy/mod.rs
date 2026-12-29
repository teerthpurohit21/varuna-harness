//! One task for agy. `agy acp` says all that it does and asks before it acts, so that is how it is run.
//! `agy -p` can do neither, and is for an agy too old for the other.

mod ask;
mod news;
mod settings;

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::parse::{Parsed, text};
use super::question::{Question, Reply, answered, next_message};
use super::rpc::{self, Fault, Message, Peer, Version};
use crate::backends::effort;
use crate::process;
use crate::protocol::{Delegation, Inbox, LiveSink};
use ask::{FORM, PERMISSION, Scene};
use news::News;
pub(super) use settings::{Folder, clear_leftovers};

/// Each short answer before the work begins. agy gives them in a tenth of a second.
const ANSWER_LIMIT: Duration = Duration::from_secs(20);
/// It asks the network who the user is, and starts the servers with their tools.
const OPEN_LIMIT: Duration = Duration::from_secs(60);
/// From our word to stop until it says that it has.
const STOP_LIMIT: Duration = Duration::from_secs(3);
/// How often agy is told in one run why something was refused. Its model is paid each time.
const MAX_REASONS: usize = 25;
/// The version of the Agent Client Protocol that this speaks.
const PROTOCOL: u64 = 1;
/// agy's number for "nobody is signed in".
const SIGNED_OUT: i64 = -32000;
/// Its number for a conversation that it does not have, and what it says for one that it cannot read.
const NOT_FOUND: i64 = -32002;
const LOST: &str = "Failed to read session";
/// What a user can do about an agy that is too old.
pub(super) const UPDATE: &str = "Update it with `agy update`.";
/// The flags that its settings for a run need. A newer one could drop them.
const NEEDED: [&str; 2] = ["--cli_dir_name", "--add-dir"];
const MAX_HELP: usize = 64 << 10;
/// What only agy has to know, at the start of a conversation.
pub(super) const HINT: &str = "\n\nPut the complete answer in your reply, not in a file of your own. The second folder that you were given only holds settings of Varuna, and nothing of the project.";
/// The way in which a turn ends that nothing went wrong in.
const END: &str = "end_turn";

/// The arguments of the program that `talk` talks to.
pub(super) fn server_args(folder: &Folder) -> Vec<OsString> {
    let mut args = vec!["acp".into()];
    args.extend(folder.args());
    args
}

/// Whether this agy takes a conversation with settings for one run. `agy` gives the program without
/// arguments.
pub(super) async fn greets(agy: impl Fn() -> Command, limit: Duration) -> bool {
    let mut help = agy();
    help.args(["acp", "--help"]);
    let never = CancellationToken::new();
    let Ok(help) = process::capture(help, None, limit, MAX_HELP, &never).await else {
        return false;
    };
    // agy prints its help as if it were an error.
    let help = String::from_utf8_lossy(&help.stdout) + help.stderr.as_str();
    if !NEEDED.iter().all(|flag| help.contains(flag)) {
        return false;
    }
    let limits = process::Limits {
        total: limit,
        idle: None,
        busy: &|| false,
        family: None,
    };
    let mut server = agy();
    server.arg("acp");
    let greet = async |peer: &mut Peer| {
        let hello = peer.ask("initialize", about_us(), limit).await;
        hello.is_ok_and(|hello| hello["protocolVersion"] == PROTOCOL)
    };
    let talked = rpc::converse(server, Version::Said, limits, |_| {}, greet).await;
    talked.is_ok_and(|(_, greeted)| greeted)
}

fn about_us() -> Value {
    json!({
        "protocolVersion": PROTOCOL,
        // It reads and writes files itself, after a question.
        "clientCapabilities": {
            "fs": {"readTextFile": false, "writeTextFile": false},
            "terminal": false,
            "elicitation": {"form": {}},
        },
        "clientInfo": {"name": "varuna", "title": "Varuna", "version": env!("CARGO_PKG_VERSION")},
    })
}

/// Does the task with the agy at the other end of `peer`, up to the end of the turn or to a stop. `waiting`
/// counts what agy waits for, because it is silent meanwhile. The caller closes `peer`, and keeps `folder`
/// until agy has ended.
pub(super) async fn talk(
    peer: &mut Peer,
    task: &Delegation,
    prompt: String,
    live: &LiveSink,
    waiting: &AtomicUsize,
    folder: &Folder,
    cancel: &CancellationToken,
) -> Parsed {
    // agy asks about everything, also when nobody watches. Then the rules answer alone.
    let unattended;
    let consent = match &task.consent {
        Some(consent) => consent,
        None => match super::unattended(task) {
            Ok(consent) => {
                unattended = consent;
                &unattended
            }
            Err(error) => return *failed(format!("agy was not started: {error}")),
        },
    };
    let started = tokio::select! {
        biased;
        // agy stops by itself when nobody talks to it any more.
        () = cancel.cancelled() => return Parsed { cancelled: true, ..Parsed::default() },
        started = start(peer, task, folder) => started,
    };
    let conversation = match started {
        Ok(conversation) => conversation,
        Err(failed) => return *failed,
    };
    if let Some(started) = &task.started {
        // Nobody listening just means nobody needs it early.
        let _ = started.send(conversation.clone());
    }
    let mut turn = Turn {
        peer,
        news: News::new(&conversation, live),
        scene: Scene {
            consent,
            folder,
            conversation,
        },
        inbox: task.messages.as_ref(),
        prompts: Vec::new(),
        open: HashMap::new(),
        refused: Vec::new(),
        reasons: 0,
        ended: String::new(),
    };
    turn.prompt(&prompt, Words::Task);
    turn.follow(waiting, cancel).await;
    turn.news.finish()
}

/// From the first word to a conversation in which agy asks. Its id, for `session/resume`.
async fn start(peer: &mut Peer, task: &Delegation, folder: &Folder) -> Result<String, Box<Parsed>> {
    let hello = peer.ask("initialize", about_us(), ANSWER_LIMIT).await;
    let hello =
        hello.map_err(|fault| not_started(fault, "It did not answer the first message."))?;
    if hello["protocolVersion"] != PROTOCOL {
        let version = &hello["protocolVersion"];
        return Err(failed(format!(
            "This agy wants to talk in a way that this Varuna does not know (version {version}). Nothing was started. Update Varuna."
        )));
    }

    let servers = task.tools.iter().map(|tools| {
        json!({"name": folder.name(), "command": tools.command, "args": tools.args, "env": []})
    });
    let servers: Vec<Value> = servers.collect();
    let mut params = json!({"cwd": task.workdir, "mcpServers": servers});
    let method = match &task.resume {
        Some(id) => {
            params["sessionId"] = json!(id);
            "session/resume"
        }
        None => "session/new",
    };
    let opened = peer.ask(method, params, OPEN_LIMIT).await;
    let opened = opened.map_err(|fault| match fault {
        Fault::Refused { code, why } if code == SIGNED_OUT => Box::new(Parsed {
            auth_failed: true,
            ..*failed(format!("agy: {why}"))
        }),
        Fault::Refused { code, why }
            if task.resume.is_some() && (code == NOT_FOUND || why.starts_with(LOST)) =>
        {
            Box::new(Parsed {
                lost: true,
                ..*failed(why)
            })
        }
        fault => not_started(fault, "It did not open a conversation."),
    })?;
    let conversation = match &task.resume {
        Some(id) => id.clone(),
        None => text(&opened, "sessionId").to_owned(),
    };

    let mode = json!({"sessionId": conversation, "modeId": "default"});
    let mode = peer.ask("session/set_mode", mode, ANSWER_LIMIT).await;
    mode.map_err(|fault| not_started(fault, "It did not take the mode in which it asks."))?;
    let (model, effort) = effort::of_agent(task.model.as_deref());
    // In this order, because each model has efforts of its own.
    for (option, value) in [("model", model), ("thought_level", effort)] {
        let Some(value) = value else { continue };
        let set = json!({"sessionId": conversation, "configId": option, "value": value});
        let set = peer
            .ask("session/set_config_option", set, ANSWER_LIMIT)
            .await;
        set.map_err(|fault| not_started(fault, "It did not take the model for this run."))?;
    }
    Ok(conversation)
}

/// A run that failed before agy did anything.
fn failed(why: String) -> Box<Parsed> {
    Box::new(Parsed {
        error: Some(why),
        finished: true,
        ..Parsed::default()
    })
}

fn not_started(fault: Fault, what: &str) -> Box<Parsed> {
    match fault {
        Fault::Refused { why, .. } => failed(format!("agy: {why}. {what} Nothing was started.")),
        Fault::Silent(limit) => failed(format!(
            "agy said nothing for {} seconds. {what} Nothing was started. {UPDATE}",
            limit.as_secs()
        )),
        // How it ended says more than this could.
        Fault::Gone => Box::default(),
    }
}

/// What a prompt is for.
#[derive(Clone, Copy, PartialEq)]
enum Words {
    Task,
    /// Something the user said in the middle of the turn. agy may still refuse it.
    Message,
    /// The same, and agy has it.
    TakenMessage,
    /// Why something was refused.
    Reasons,
}

/// A question of agy's that has no answer yet.
struct Open {
    id: Value,
    method: String,
    /// The answer that lets nothing happen.
    no: Value,
    /// agy's id of the call that it is about.
    call: String,
    /// agy does not need the answer any more.
    withdrawn: CancellationToken,
}

struct Turn<'a> {
    peer: &'a mut Peer,
    news: News<'a>,
    scene: Scene<'a>,
    inbox: Option<&'a Inbox>,
    /// Those that agy has not answered, by their number.
    prompts: Vec<(u64, Words)>,
    /// By the id that agy gave them, as text.
    open: HashMap<String, Open>,
    /// What agy may not do and why, until it can be told. A no ends its turn, and has no room for a reason.
    refused: Vec<String>,
    /// How often it was told.
    reasons: usize,
    /// How agy ended the last prompt that it has answered.
    ended: String,
}

impl Turn<'_> {
    fn prompt(&mut self, words: &str, what: Words) {
        let prompt = json!({
            "sessionId": self.scene.conversation,
            "prompt": [{"type": "text", "text": words}],
        });
        let number = self.peer.request("session/prompt", prompt);
        self.prompts.push((number, what));
    }

    /// Up to the end of the turn, a stop, or the end of the program.
    async fn follow(&mut self, waiting: &AtomicUsize, cancel: &CancellationToken) {
        let consent = self.scene.consent;
        let mut asked = FuturesUnordered::new();
        while !self.is_over() {
            let is_said = self.prompts.iter().all(|(_, what)| *what != Words::Message);
            // agy takes no prompt while it waits for an answer.
            let listens = is_said && self.open.is_empty();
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
                    Some(Message::Request { id, method, params }) => {
                        if let Some((question, open)) = self.question(&id, &method, &params) {
                            let withdrawn = open.withdrawn.clone();
                            asked.push(answered(id.to_string(), question, consent, waiting, withdrawn));
                            self.open.insert(id.to_string(), open);
                        }
                    }
                    Some(Message::News { method, params }) => self.hear(&method, &params["update"]),
                    Some(Message::Answer { to, result }) => self.prompt_answered(to, result).await,
                },
                Some((id, reply)) = asked.next(), if !asked.is_empty() => {
                    if let Some((open, reply)) = self.open.remove(&id).zip(reply) {
                        self.reply(&open, reply);
                    }
                }
                words = next_message(self.inbox), if listens => self.prompt(&words, Words::Message),
            }
        }
    }

    /// Whether the turn is. agy hears first why something was refused.
    fn is_over(&mut self) -> bool {
        if !self.prompts.is_empty() {
            return false;
        }
        if self.refused.is_empty() || self.ended != END {
            self.news.end(&self.ended);
            return true;
        }
        // A helper of agy's still wants to know something.
        if !self.open.is_empty() {
            return false;
        }
        if self.reasons == MAX_REASONS {
            self.news.fail(&format!(
                "agy tried {MAX_REASONS} times to do something that is not allowed, and was stopped."
            ));
            return true;
        }
        self.reasons += 1;
        let refused = std::mem::take(&mut self.refused).join("\n");
        self.news.go_on();
        self.prompt(
            &format!("{refused}\n\nGo on with the task without that."),
            Words::Reasons,
        );
        false
    }

    fn hear(&mut self, method: &str, update: &Value) {
        if method != "session/update" {
            return;
        }
        self.news.hear(update, &self.scene);
        if ["completed", "failed"].contains(&text(update, "status")) {
            let call = text(update, "toolCallId");
            for (_, open) in self.open.extract_if(|_, open| open.call == call) {
                open.withdrawn.cancel();
            }
        }
    }

    async fn prompt_answered(&mut self, to: u64, result: Result<Value, Value>) {
        let Some((_, what)) = self.prompts.iter().find(|(number, _)| *number == to) else {
            return;
        };
        match result {
            Ok(answer) => {
                self.news.pay(&answer);
                self.ended = text(&answer, "stopReason").into();
                // It answers an older prompt as soon as it has a newer one, so this is true for that too.
                self.message_accepted().await;
            }
            Err(error) => self.prompt_refused(*what, &rpc::why(&error)),
        }
        self.prompts.retain(|(number, _)| *number != to);
    }

    /// From now on it is in agy's conversation, also when the user stops the turn.
    async fn message_accepted(&mut self) {
        let mut prompts = self.prompts.iter_mut();
        let message = prompts.find(|(_, what)| *what == Words::Message);
        if let (Some((_, what)), Some(inbox)) = (message, self.inbox) {
            *what = Words::TakenMessage;
            inbox.taken();
            // Whoever keeps the conversation writes it down before the next news.
            tokio::task::yield_now().await;
        }
    }

    fn prompt_refused(&mut self, what: Words, why: &str) {
        match what {
            Words::Task => self.news.fail(&format!("agy: {why}")),
            Words::Message => {
                if let Some(inbox) = self.inbox {
                    inbox.refused();
                }
            }
            Words::TakenMessage => self
                .news
                .notice(&format!("did not take your last message: {why}")),
            Words::Reasons => self
                .news
                .notice("had ended before it could read why something was refused"),
        }
    }

    /// What agy asks, for the user or for the rules. `None` when it has been refused already.
    fn question(&mut self, id: &Value, method: &str, params: &Value) -> Option<(Question, Open)> {
        let Some(no) = ask::no(method, params) else {
            self.news.notice(&format!(
                "asked for something this Varuna does not know ({method}), so it was refused"
            ));
            self.peer.refuse(id);
            return None;
        };
        let about = match method {
            PERMISSION => &params["toolCall"],
            _ => params,
        };
        let open = Open {
            id: id.clone(),
            method: method.into(),
            no,
            call: text(about, "toolCallId").into(),
            withdrawn: CancellationToken::new(),
        };
        if method == FORM {
            let question = ask::form(params);
            if question.is_none() {
                self.news
                    .notice("asked something that cannot be shown here, so it got no answer");
                self.peer.answer(id, open.no);
                return None;
            }
            return question.zip(Some(open));
        }
        self.news.asks(&open.call);
        match ask::read(params, &self.scene) {
            Ok(question) => Some((question, open)),
            Err(error) => {
                self.news.notice(&format!(
                    "wanted something that cannot be shown whole, so it was refused. {error}"
                ));
                self.refuse(&open, &format!("That was not allowed. {error}"));
                None
            }
        }
    }

    fn reply(&mut self, open: &Open, reply: Reply) {
        match reply {
            // agy has no sandbox here in which something could be opened.
            Reply::Yes { answer, .. } => self.peer.answer(&open.id, answer),
            Reply::No { what: None, .. } => self.peer.answer(&open.id, open.no.clone()),
            Reply::No {
                what: Some(what),
                why,
            } => {
                self.refuse(open, &format!("`{what}` was not allowed. {why}"));
                self.news.parsed.denied.push(what);
            }
        }
    }

    fn refuse(&mut self, open: &Open, reason: &str) {
        self.peer.answer(&open.id, open.no.clone());
        self.news.refuse(&open.call);
        // A helper has a turn of its own, and agy tells the one that it helps how that ended.
        let is_helpers = open.call.contains(':');
        if !is_helpers {
            self.refused.push(reason.into());
        }
    }

    /// Everything that is asked is taken back, and agy gets a moment to end its turn, so that the
    /// conversation can go on later.
    async fn stop(&mut self) {
        self.news.parsed.cancelled = true;
        for (_, open) in self.open.drain().collect::<Vec<_>>() {
            self.take_back(&open.id, &open.method);
        }
        let conversation = json!({"sessionId": self.scene.conversation});
        self.peer.tell("session/cancel", conversation);
        let last_words = async {
            while !self.prompts.is_empty() {
                match self.peer.next().await {
                    None => break,
                    Some(Message::Request { id, method, .. }) => self.take_back(&id, &method),
                    Some(Message::News { method, params }) => self.hear(&method, &params["update"]),
                    Some(Message::Answer { to, result }) => self.prompt_answered(to, result).await,
                }
            }
        };
        // One that does not listen is ended by the caller.
        let _ = timeout(STOP_LIMIT, last_words).await;
    }

    fn take_back(&self, id: &Value, method: &str) {
        match ask::taken_back(method) {
            Some(answer) => self.peer.answer(id, answer),
            None => self.peer.refuse(id),
        }
    }
}

#[cfg(test)]
mod tests;
