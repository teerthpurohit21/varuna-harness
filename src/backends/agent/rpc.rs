//! JSON-RPC with a program that reads our lines and writes its own. Both sides may ask the other
//! something at any time.

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

use crate::process::{self, Finished, Limits};

/// The code of JSON-RPC for a method that the other side does not have.
const NO_SUCH_METHOD: i64 = -32601;
/// A program ends when we close its stdin. One that does not is ended after this.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq)]
pub(super) enum Message {
    /// It waits for an answer under this id, which is its own: ours are counted apart from it.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    News {
        method: String,
        params: Value,
    },
    /// What became of the request that we sent with this number.
    Answer {
        to: u64,
        result: Result<Value, Value>,
    },
}

/// Whether each message says that it is JSON-RPC 2.0. The Agent Client Protocol wants that, and codex leaves
/// it out.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Version {
    Said,
    Unsaid,
}

/// Why a request of ours has no result.
#[derive(Debug, PartialEq)]
pub(super) enum Fault {
    Refused {
        code: i64,
        /// In the program's own words.
        why: String,
    },
    Silent(Duration),
    /// The program has ended, or closed its side.
    Gone,
}

/// The program at the other end.
pub(super) struct Peer {
    say: UnboundedSender<Vec<u8>>,
    heard: UnboundedReceiver<Value>,
    /// What came while an answer was waited for, oldest first.
    kept: VecDeque<Message>,
    asked: u64,
    version: Version,
}

/// Starts the program, lets `talk` talk to it, and then says goodbye. `keep` sees each line as it came. The
/// end is `Cancelled` when the program did not go by itself.
pub async fn converse<T>(
    command: Command,
    version: Version,
    limits: Limits<'_>,
    mut keep: impl FnMut(&[u8]) + Send,
    talk: impl AsyncFnOnce(&mut Peer) -> T,
) -> std::io::Result<(Finished, T)> {
    let (say, said) = unbounded_channel();
    let (tell, heard) = unbounded_channel();
    let mut peer = Peer::new(say, heard, version);
    let force = CancellationToken::new();
    // It owns `tell`, so that the talk hears it when the program has ended.
    let program = process::lines(command, said, limits, &force, move |line| {
        keep(line);
        if let Ok(message) = serde_json::from_slice(line) {
            // It may still talk when we have heard enough.
            let _ = tell.send(message);
        }
    });
    let talk = async {
        let outcome = talk(&mut peer).await;
        if !peer.close(CLOSE_LIMIT).await {
            force.cancel();
        }
        outcome
    };
    let (finished, outcome) = tokio::join!(program, talk);
    Ok((finished?, outcome))
}

impl Peer {
    fn new(
        say: UnboundedSender<Vec<u8>>,
        heard: UnboundedReceiver<Value>,
        version: Version,
    ) -> Self {
        Self {
            say,
            heard,
            kept: VecDeque::new(),
            asked: 0,
            version,
        }
    }

    fn send(&self, mut message: Value) {
        if self.version == Version::Said {
            message["jsonrpc"] = json!("2.0");
        }
        // Where nobody reads any more, the end of the news says so.
        let _ = self.say.send(format!("{message}\n").into_bytes());
    }

    /// Says something that has no answer.
    pub fn tell(&self, method: &str, params: Value) {
        let mut message = json!({ "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        self.send(message);
    }

    /// Asks without waiting. The answer comes with the other messages, under the number returned here.
    pub fn request(&mut self, method: &str, params: Value) -> u64 {
        self.asked += 1;
        self.send(json!({"id": self.asked, "method": method, "params": params}));
        self.asked
    }

    pub fn answer(&self, id: &Value, result: Value) {
        self.send(json!({"id": id, "result": result}));
    }

    /// For a question that we do not know. To every agent this is a no.
    pub fn refuse(&self, id: &Value) {
        let error = json!({"code": NO_SUCH_METHOD, "message": "not supported"});
        self.send(json!({"id": id, "error": error}));
    }

    /// Asks and waits. What else comes meanwhile is kept for `next`.
    pub async fn ask(
        &mut self,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, Fault> {
        let number = self.request(method, params);
        let deadline = Instant::now() + limit;
        loop {
            let heard = timeout_at(deadline, self.heard.recv()).await;
            let heard = heard.map_err(|_| Fault::Silent(limit))?;
            match read(heard.ok_or(Fault::Gone)?) {
                Some(Message::Answer { to, result }) if to == number => {
                    return result.map_err(|error| Fault::Refused {
                        code: error["code"].as_i64().unwrap_or_default(),
                        why: why(&error),
                    });
                }
                other => self.kept.extend(other),
            }
        }
    }

    /// `None` when the program has ended. Dropping the wait loses nothing.
    pub async fn next(&mut self) -> Option<Message> {
        if let Some(kept) = self.kept.pop_front() {
            return Some(kept);
        }
        loop {
            if let Some(message) = read(self.heard.recv().await?) {
                return Some(message);
            }
        }
    }

    /// Nothing more to say. A program that is well ends at that; `false` when it did not in time.
    async fn close(self, limit: Duration) -> bool {
        let Self { say, mut heard, .. } = self;
        drop(say);
        let end = async { while heard.recv().await.is_some() {} };
        timeout(limit, end).await.is_ok()
    }
}

/// `None` for what is no message at all.
fn read(mut value: Value) -> Option<Message> {
    let id = value.get("id").cloned();
    let method = value["method"].as_str().map(String::from);
    match (id, method) {
        (Some(id), Some(method)) => Some(Message::Request {
            id,
            method,
            params: value["params"].take(),
        }),
        (None, Some(method)) => Some(Message::News {
            method,
            params: value["params"].take(),
        }),
        (Some(id), None) => Some(Message::Answer {
            to: id.as_u64()?,
            result: match value.get_mut("error") {
                Some(error) => Err(error.take()),
                None => Ok(value["result"].take()),
            },
        }),
        (None, None) => None,
    }
}

/// The sentence in an error, or all of it.
pub(super) fn why(error: &Value) -> String {
    let message = error["message"].as_str().map(String::from);
    message.unwrap_or_else(|| error.to_string())
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    const LIMIT: Duration = Duration::from_secs(5);

    fn pair() -> (Peer, UnboundedSender<Value>, UnboundedReceiver<Vec<u8>>) {
        let (say, said) = unbounded_channel();
        let (tell, heard) = unbounded_channel();
        (Peer::new(say, heard, Version::Unsaid), tell, said)
    }

    #[tokio::test]
    async fn what_comes_before_an_answer_is_kept_in_its_order() {
        let (mut peer, tell, mut said) = pair();
        for message in [
            json!({"method": "first", "params": 1}),
            json!("no message"),
            // Its own number 1 is not ours.
            json!({"id": 1, "method": "may", "params": {}}),
            json!({"id": 9, "result": "of nobody"}),
            json!({"id": 1, "result": "ours"}),
        ] {
            tell.send(message).unwrap();
        }
        let answer = peer.ask("start", json!({"a": 1}), LIMIT).await;
        assert_eq!(answer, Ok(json!("ours")));
        let line = said.recv().await.unwrap();
        assert_eq!(line.last(), Some(&b'\n'));
        let sent: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(
            sent,
            json!({"id": 1, "method": "start", "params": {"a": 1}})
        );

        let news = |method: &str, params| Message::News {
            method: method.into(),
            params,
        };
        assert_eq!(peer.next().await, Some(news("first", json!(1))));
        let asks = peer.next().await;
        assert!(matches!(&asks, Some(Message::Request { id, .. }) if id == 1));
        let answer = peer.next().await;
        assert!(matches!(&answer, Some(Message::Answer { to: 9, .. })));
        drop(tell);
        assert_eq!(peer.next().await, None);
    }

    #[tokio::test]
    async fn a_request_that_is_refused_ignored_or_cut_off_is_no_result() {
        let (mut peer, tell, _said) = pair();
        let error = json!({"code": -32600, "message": "unknown variant"});
        tell.send(json!({"id": 1, "error": error})).unwrap();
        let refused = peer.ask("a", Value::Null, LIMIT).await;
        let (code, why) = (-32600, "unknown variant".into());
        assert_eq!(refused, Err(Fault::Refused { code, why }));
        let short = Duration::from_millis(20);
        let silent = peer.ask("b", Value::Null, short).await;
        assert_eq!(silent, Err(Fault::Silent(short)));
        drop(tell);
        assert_eq!(peer.ask("c", Value::Null, LIMIT).await, Err(Fault::Gone));
    }

    #[tokio::test]
    async fn each_message_says_its_version_where_the_program_wants_that() {
        let (mut peer, _tell, mut said) = pair();
        let id = json!("a");
        let mut say_all = |version| {
            peer.version = version;
            peer.tell("bare", Value::Null);
            peer.tell("news", json!({"a": 1}));
            peer.request("start", json!({}));
            peer.answer(&id, json!("yes"));
            peer.refuse(&id);
            std::iter::from_fn(|| said.try_recv().ok())
                .map(|line| serde_json::from_slice(&line).unwrap())
                .collect::<Vec<Value>>()
        };
        let unsaid = say_all(Version::Unsaid);
        assert_eq!(unsaid[0], json!({"method": "bare"}));
        assert_eq!(unsaid[1], json!({"method": "news", "params": {"a": 1}}));
        assert!(unsaid.iter().all(|message| message["jsonrpc"].is_null()));
        let said = say_all(Version::Said);
        assert_eq!(said.len(), 5);
        assert!(said.iter().all(|message| message["jsonrpc"] == "2.0"));
    }

    #[tokio::test]
    async fn closing_ends_what_we_say_and_waits_for_the_end_of_the_other_side() {
        let (peer, tell, mut said) = pair();
        let program = async {
            assert_eq!(said.recv().await, None);
            drop(tell);
        };
        assert!(tokio::join!(peer.close(LIMIT), program).0);

        let (peer, _tell, _said) = pair();
        assert!(!peer.close(Duration::from_millis(20)).await);
    }
}
