//! What another vendor's agent asks in the middle of its work, in our words. The rules and the user decide,
//! in `permissions::consent`. Each vendor's own module translates, and what it cannot show whole is a no.

use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;

use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::parse::text;
use crate::permissions::{Consent, NO_RULE, Request};
use crate::protocol::{Inbox, Running, ToolCall};
use crate::tools::Subject;

/// How a no without words arrives from the user.
pub(super) const BARE_NO: &str = "The user said no.";

/// What the agent waits for.
pub(super) enum Question {
    /// It wants to do something.
    May(Box<Act>),
    /// It, or a tool of the user's, wants to know something.
    Know(Vec<Field>, Form),
    /// Nothing that can be put before the user. With what they should hear about it.
    Unclear(Option<String>),
}

/// Something the agent wants to do, as a call of ours.
pub(super) struct Act {
    pub call: ToolCall,
    pub subjects: Vec<Subject>,
    /// What the call does not show.
    pub more: String,
    /// What the agent hears when it may.
    yes: Value,
}

/// One question with the answers that it takes. With none, any text.
pub(super) struct Field {
    pub name: String,
    pub text: String,
    /// As the user sees them.
    pub options: Vec<String>,
    /// What goes back for each of them, when that is something else.
    pub values: Vec<String>,
    pub kind: String,
    /// The field for an answer in the user's own words.
    pub other: Option<String>,
}

/// How the answers go back.
#[derive(Clone, Copy)]
pub(super) enum Form {
    Codex,
    /// That of the Model Context Protocol, which the Agent Client Protocol has too.
    Mcp,
}

/// What was decided.
pub(super) enum Reply {
    Yes {
        /// What the agent gets back.
        answer: Value,
        /// Where it may write from now on.
        opened: Vec<PathBuf>,
    },
    No {
        /// What it wanted, in short. `None` when it only wanted to know something.
        what: Option<String>,
        why: String,
    },
}

/// The answer to one question, or nothing when the agent took it back.
pub(super) async fn answered(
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

pub(super) async fn next_message(inbox: Option<&Inbox>) -> String {
    match inbox {
        Some(inbox) => inbox.next().await,
        None => std::future::pending().await,
    }
}

impl Question {
    /// Dropping this takes the question back.
    pub(super) async fn put(self, consent: &Consent) -> Reply {
        let unanswered = || Reply::No {
            what: None,
            why: String::new(),
        };
        match self {
            Self::Unclear(_) => unanswered(),
            Self::May(act) => {
                let request = Request {
                    call: &act.call,
                    subjects: &act.subjects,
                    more: &act.more,
                };
                match consent.decide(&request).await {
                    Ok(()) => Reply::Yes {
                        opened: act.opens(),
                        answer: act.yes,
                    },
                    Err(why) => Reply::No {
                        what: Some(act.in_short()),
                        why,
                    },
                }
            }
            Self::Know(fields, form) => {
                let mut answers = Map::new();
                for field in fields {
                    let said = consent.question(&field.text, &field.options).await;
                    let Some((name, value)) = said.and_then(|said| field.answer(&said, form))
                    else {
                        return unanswered();
                    };
                    answers.insert(name, value);
                }
                let answer = match form {
                    Form::Codex => json!({"answers": answers}),
                    Form::Mcp => json!({"action": "accept", "content": answers, "_meta": null}),
                };
                Reply::Yes {
                    answer,
                    opened: Vec::new(),
                }
            }
        }
    }
}

impl Act {
    /// `id` is that of the card on the screen, if there is one, and `yes` what the agent hears when it may.
    pub(super) fn new(
        id: &str,
        name: &str,
        arguments: Value,
        subjects: Vec<Subject>,
        yes: Value,
    ) -> Self {
        let call = ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
        };
        Self {
            call,
            subjects,
            more: String::new(),
            yes,
        }
    }

    /// What is unknown here is in the question, and no rule and no earlier yes says anything about it.
    pub(super) fn add_unknown(&mut self, fields: &str) {
        if !fields.is_empty() {
            self.more += fields;
            self.subjects.push(Subject::External(NO_RULE.into()));
        }
    }

    fn opens(&self) -> Vec<PathBuf> {
        let written = self.subjects.iter().filter_map(|subject| match subject {
            Subject::Write(path) => Some(path.clone()),
            _ => None,
        });
        written.collect()
    }

    pub(super) fn in_short(&self) -> String {
        let mut told = ["command", "path", "url"]
            .map(|key| text(&self.call.arguments, key))
            .into_iter();
        let what = told.find(|what| !what.is_empty());
        what.unwrap_or(&self.call.name).to_owned()
    }
}

impl Field {
    /// The answer as the one who asked takes it, and under which name. `None` when it does not fit.
    fn answer(self, said: &str, form: Form) -> Option<(String, Value)> {
        let said = said.trim();
        if let Form::Codex = form {
            return Some((self.name, json!({"answers": [said]})));
        }
        let value = match self.kind.as_str() {
            "boolean" => match said {
                "yes" => Some(json!(true)),
                "no" => Some(json!(false)),
                _ => None,
            },
            "integer" => said.parse::<i64>().ok().map(Value::from),
            "number" => said.parse::<f64>().ok().map(Value::from),
            "array" => self.several(said).map(Value::from),
            _ if self.options.is_empty() => Some(json!(said)),
            _ => self.value_of(said).map(Value::from),
        };
        match (value, self.other) {
            (Some(value), _) => Some((self.name, value)),
            (None, Some(other)) if !said.is_empty() => Some((other, json!(said))),
            _ => None,
        }
    }

    fn several(&self, said: &str) -> Option<Vec<String>> {
        // One whose own words have a comma in them.
        if let Some(value) = self.value_of(said) {
            return Some(vec![value]);
        }
        said.split(',').map(|one| self.value_of(one)).collect()
    }

    fn value_of(&self, said: &str) -> Option<String> {
        let said = said.trim();
        let at = self.options.iter().position(|one| one == said)?;
        self.values.get(at).or(self.options.get(at)).cloned()
    }
}

/// The fields of a form, each with `head` before its own words. `None` for one that cannot be shown.
pub(super) fn fields(schema: &Value, head: &str) -> Option<Vec<Field>> {
    let mut fields = Vec::new();
    for (name, about) in schema["properties"].as_object()? {
        let kind = text(about, "type");
        let (options, values): (Vec<String>, Vec<String>) = match kind {
            "boolean" => (vec!["yes".into(), "no".into()], Vec::new()),
            "string" | "integer" | "number" => choices(about).unzip(),
            "array" => choices(&about["items"]).unzip(),
            _ => return None,
        };
        if kind == "array" && options.is_empty() {
            return None;
        }
        let title = [text(about, "title"), text(about, "description")];
        let title = title.into_iter().find(|words| !words.is_empty());
        let several = match kind {
            "array" => "\nMore than one is possible, with commas between them.",
            _ => "",
        };
        fields.push(Field {
            name: name.clone(),
            text: format!("{head}{}{several}", title.unwrap_or(name)),
            options,
            values,
            kind: kind.into(),
            other: None,
        });
    }
    (!fields.is_empty()).then_some(fields)
}

/// What can be chosen, as the user sees it, and what goes back for it.
fn choices(about: &Value) -> impl Iterator<Item = (String, String)> {
    let listed = |key: &str| about[key].as_array().into_iter().flatten();
    let plain = listed("enum").filter_map(Value::as_str);
    let plain = plain.map(|one| (one.to_owned(), one.to_owned()));
    let titled = listed("oneOf").chain(listed("anyOf")).filter_map(|one| {
        let value = one["const"].as_str()?;
        let title = one["title"].as_str().unwrap_or(value);
        Some((title.to_owned(), value.to_owned()))
    });
    plain.chain(titled)
}

/// Fields that a question does not show otherwise. A newer version may add one that matters.
pub(super) fn unshown(fields: &Value, known: &[&str]) -> String {
    let fields = fields.as_object().into_iter().flatten();
    fields
        .filter(|(key, value)| !value.is_null() && !known.contains(&key.as_str()))
        .map(|(key, value)| format!(", with {key}: {value}"))
        .collect()
}
