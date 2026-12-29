//! What an engine knows from the durable events of its session, and from nothing else: when a session is
//! opened again, and when the user went back in it.

use super::*;
use crate::session::Origin;
use crate::session::back::Now;

pub(super) struct Past {
    pub messages: Vec<Message>,
    /// Vendor session to continue, per agent.
    pub agent_sessions: HashMap<String, String>,
    pub agent_skills: HashMap<String, BTreeSet<String>>,
    pub agents_seen: HashMap<String, usize>,
    pub todos: Vec<Todo>,
    /// The user has said yes to a plan.
    pub approved: bool,
    pub left: behind::Left,
}

impl Past {
    pub fn of(session: &Session) -> Self {
        let mut now = Now::of(session.events());
        let ours = now.events.iter().copied();
        let ours: Vec<&Event> = ours.filter(|e| session.is_ours(e)).collect();
        // Whoever goes on is told anew what is different from the beginning of the chat now.
        now.events.retain(|event| !instructions::is_news(event));
        let mut past = Self {
            messages: rebuild(&now.events),
            agent_sessions: agent_sessions(&ours),
            agent_skills: agent_skills(&now.events),
            agents_seen: agents_seen(&now.events),
            todos: todos(&now.events),
            approved: ours.iter().any(|e| e.kind == PLAN_APPROVED),
            left: behind::Left::of(session.events(), &now.events),
        };
        // An agent keeps its own conversation, where nothing can be taken back. It starts anew with ours.
        for agent in remembering(&now) {
            past.agent_sessions.remove(&agent);
            past.agents_seen.remove(&agent);
        }
        past
    }
}

/// The agents that worked on a part which was taken back, and have not started anew since.
fn remembering(now: &Now) -> HashSet<String> {
    let mut last: HashMap<String, (u64, bool)> = HashMap::new();
    for (list, gone) in [(&now.events, false), (&now.gone, true)] {
        for event in list.iter().filter(|e| e.kind == "delegation") {
            let Some(agent) = text(&event.payload, "agent") else {
                continue;
            };
            let known = last.entry(agent).or_default();
            *known = (*known).max((event.sequence, gone));
        }
    }
    let gone = last.into_iter().filter(|(_, (_, gone))| *gone);
    gone.map(|(agent, _)| agent).collect()
}

fn agent_sessions(events: &[&Event]) -> HashMap<String, String> {
    let told = events.iter().filter(|e| e.kind == "delegation");
    told.filter_map(|e| Some((text(&e.payload, "agent")?, text(&e.payload, "session_ref")?)))
        .collect()
}

/// The list of tasks as the model wrote it last.
fn todos(events: &[&Event]) -> Vec<Todo> {
    let calls = events.iter().filter(|e| e.kind == "tool_call_emitted");
    let calls: HashSet<String> = calls
        .filter(|e| e.payload["name"] == "todo")
        .filter_map(|e| call_id(e))
        .collect();
    let mut results = events.iter().rev().filter(|e| {
        let id = text(&e.payload, "call_id");
        e.kind == "tool_result_recorded" && id.is_some_and(|id| calls.contains(&id))
    });
    // One that failed left the list as it was, and has none.
    results
        .find_map(|e| serde_json::from_value(e.payload["data"]["todos"].clone()).ok())
        .unwrap_or_default()
}

impl Engine {
    /// What the user has to know before they go on with a chat that somebody else may have written.
    pub fn warning(&self) -> Option<String> {
        let begin = match self.session.origin() {
            Origin::Here => return None,
            Origin::Project => "This chat came with the project.".to_owned(),
            Origin::Unknown(why) => {
                format!("Git could not tell whether this chat came with the project ({why}).")
            }
        };
        Some(format!(
            "{begin} Somebody else can have written it, and the model reads all of it. An approved plan in it \
             does not count, nor does the model that it names."
        ))
    }

    /// The conversation is another one now, because the user went back in it or forward again.
    pub(super) fn begin_from(&mut self, past: Past) {
        self.messages = past.messages;
        self.measured = None;
        self.instructions.forget();
        self.agent_sessions = past.agent_sessions;
        self.agent_skills = past.agent_skills;
        self.agents_seen = past.agents_seen;
        self.policy.plan_pending = self.config.require_plan && !past.approved;
        // They failed with changes that may be gone.
        self.failed_tests.clear();
        if let Ok(mut state) = self.state.lock() {
            state.seen.clear();
            state.todos = past.todos;
        }
        if let Some(context) = &self.given_context {
            let block = context_block(context);
            let said = self.session.now().events;
            let mut said = said.iter().filter_map(|e| text(&e.payload, "text"));
            let is_there = said.any(|said| said.ends_with(&block));
            self.pending_context = (!is_there).then(|| context.clone());
        }
    }

    /// The last plan that was made in this chat, while it waits for a yes.
    pub fn open_plan(&self) -> Option<String> {
        let (mut plan, mut said) = (None, None);
        for event in self.session.now().events {
            match event.kind.as_str() {
                "assistant_message" => said = text(&event.payload, "text"),
                "turn_ended" if event.payload["planned"] == true => plan.clone_from(&said),
                PLAN_APPROVED if self.session.is_ours(event) => plan = None,
                _ => {}
            }
        }
        plan
    }
}
