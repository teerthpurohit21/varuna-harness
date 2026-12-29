//! A stand-in for a vendor's program that talks with us, and for the user who answers its questions.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_util::sync::CancellationToken;

use super::tests::{fake, task};
use super::{CLIS, CliAgent, mode_for};
use crate::config::{Mode, PermissionConfig};
use crate::pending::{Pending, Reader, When};
use crate::permissions::{Approval, Approver, Consent, Policy, Wish};
use crate::protocol::{
    AgentBackend, DelegateAccess, Delegation, DelegationResult, LiveEvent, LiveSink, Outcome,
};
use crate::workspace::Workspace;

pub const LIMIT: Duration = Duration::from_secs(20);

/// Gives these answers one after the other, and thinks for ever when there is no more.
#[derive(Default)]
pub struct User {
    pub answers: Mutex<VecDeque<Approval>>,
    pub words: Option<&'static str>,
    pub asked: Mutex<Vec<Wish>>,
    pub was_asked: Notify,
}

#[async_trait]
impl Approver for User {
    async fn approve(&self, wish: Wish) -> Approval {
        self.asked.lock().unwrap().push(wish);
        self.was_asked.notify_one();
        let answer = self.answers.lock().unwrap().pop_front();
        match answer {
            Some(answer) => answer,
            None => std::future::pending().await,
        }
    }

    async fn question(&self, _: Option<&str>, _: &str, _: &[String]) -> Option<String> {
        self.words.map(String::from)
    }

    fn lasts(&self) -> bool {
        true
    }
}

pub fn user(answers: &[Approval]) -> Arc<User> {
    Arc::new(User {
        answers: Mutex::new(answers.iter().cloned().collect()),
        ..User::default()
    })
}

pub fn consent(dir: &Path, access: DelegateAccess, user: &Arc<User>) -> Consent {
    let mode = mode_for(access, Mode::Ask);
    Consent {
        policy: Policy::new(mode, PermissionConfig::default(), false),
        workspace: Workspace::at(dir).unwrap(),
        who: None,
        approver: Arc::clone(user) as Arc<dyn Approver>,
        saved: None,
        turn: Arc::default(),
        records: unbounded_channel().0,
        live: LiveSink::null(),
    }
}

pub struct Stage {
    pub dir: tempfile::TempDir,
    pub agent: CliAgent,
    pub user: Arc<User>,
    pub cancel: CancellationToken,
}

impl Stage {
    pub fn of(id: &str, script: &str, answers: &[Approval]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let agent = CliAgent {
            cli: CLIS.iter().find(|cli| cli.id == id).unwrap(),
            ..fake(dir.path(), script)
        };
        Self {
            dir,
            agent,
            user: user(answers),
            cancel: CancellationToken::new(),
        }
    }

    pub fn task(&self, access: DelegateAccess) -> Delegation {
        Delegation {
            consent: Some(consent(self.dir.path(), access, &self.user)),
            ..task(self.dir.path(), access)
        }
    }

    pub async fn run(&self) -> (DelegationResult, Vec<LiveEvent>) {
        let (result, events) = self.try_run(self.task(DelegateAccess::Ask)).await;
        (result.unwrap(), events)
    }

    pub async fn try_run(
        &self,
        task: Delegation,
    ) -> (crate::Result<DelegationResult>, Vec<LiveEvent>) {
        let (live, mut events) = unbounded_channel();
        let run = self
            .agent
            .run(task, LiveSink::new(live), self.cancel.clone());
        let result = tokio::time::timeout(LIMIT, run).await.expect("it hangs");
        (
            result,
            std::iter::from_fn(|| events.try_recv().ok()).collect(),
        )
    }

    /// All that the stand-in heard from us, the first greeting of the version check included. Without the line
    /// that it is writing down at this moment.
    pub fn heard(&self) -> Vec<Value> {
        let heard = self.agent.program.with_extension("heard");
        let heard = std::fs::read_to_string(heard).unwrap_or_default();
        let lines = heard.split_inclusive('\n');
        let whole = lines.filter(|line| line.ends_with('\n'));
        whole.map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    /// Our answer to its question with this number.
    pub fn answer(&self, id: impl Into<Value>) -> Option<Value> {
        let id = id.into();
        let heard = self.heard();
        let mut answers = heard
            .iter()
            .filter(|m| m["id"] == id && m["method"].is_null());
        let answer = answers.next().cloned();
        assert!(answers.next().is_none(), "answered twice");
        answer
    }

    pub fn requests(&self, method: &str) -> Vec<Value> {
        let heard = self.heard().into_iter();
        heard.filter(|m| m["method"] == method).collect()
    }

    /// Until the stand-in has made the file with this ending.
    pub async fn signalled(&self, name: &str) {
        while !self.agent.program.with_extension(name).exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub fn asked(&self) -> Vec<Wish> {
        self.user.asked.lock().unwrap().clone()
    }
}

pub fn notices(events: &[LiveEvent]) -> Vec<&str> {
    let notices = events.iter().filter_map(|event| match event {
        LiveEvent::Notice { text } => Some(text.as_str()),
        _ => None,
    });
    notices.collect()
}

pub fn ends(events: &[LiveEvent]) -> Vec<(&str, Outcome)> {
    let ends = events.iter().filter_map(|event| match event {
        LiveEvent::ToolEnd { result } => Some((result.call_id.as_str(), result.outcome)),
        _ => None,
    });
    ends.collect()
}

/// What the user writes while the agent works, and what of it the agent has read.
pub struct Talk {
    pub pending: Pending,
    pub read: UnboundedReceiver<String>,
    pub task: Delegation,
    pub _reader: Reader,
}

impl Talk {
    pub fn with(stage: &Stage, messages: &[&str]) -> Self {
        let pending = Pending::default();
        for message in messages {
            pending.add(message, When::NextStep);
        }
        let (sender, read) = unbounded_channel();
        let reader = pending.read_by(|_| true);
        let task = Delegation {
            messages: Some(reader.inbox(sender)),
            ..stage.task(DelegateAccess::Ask)
        };
        Self {
            pending,
            read,
            task,
            _reader: reader,
        }
    }
}

pub fn all<T>(events: &mut UnboundedReceiver<T>) -> Vec<T> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

#[test]
fn a_line_that_is_still_being_written_was_not_heard_yet() {
    let stage = Stage::of("codex", "", &[]);
    let log = stage.agent.program.with_extension("heard");
    std::fs::write(log, "{\"id\":1}\n{\"id\":2,\"resu").unwrap();
    assert_eq!(stage.heard(), [serde_json::json!({"id": 1})]);
}
