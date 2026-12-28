//! Checks that failed before the turn. Whoever did the work is asked about them once. When it then
//! changes files it has taken them on, and they count like failures of its own.

use super::*;

/// What became of the old failures in this turn.
#[derive(Default)]
pub(super) enum Old {
    #[default]
    NotAsked,
    Asked(Asked),
    Taken,
}

/// The work as it was when the question was asked.
pub(super) struct Asked {
    question: String,
    answer: String,
    checks: Status,
    /// As in `Engine`, at that time.
    tested: Option<String>,
    ran_commands: bool,
    /// A snapshot of the files, if one could be taken.
    files: Option<String>,
}

impl Old {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Asked(_))
    }
}

impl Engine {
    /// The question whether to repair the failures that are not this work's own. `None` when there
    /// are none, or when it was asked in this turn already.
    pub(super) async fn ask_about_old(
        &mut self,
        answer: &str,
        checks: Status,
    ) -> Result<Option<String>> {
        let old = self.before.unclaimed();
        if old.is_empty() || !matches!(self.old, Old::NotAsked) {
            return Ok(None);
        }
        let question = question(&old);
        // The checks may have written files of their own.
        let files = checkpoint::create(&self.workspace, "after turn", "unknown").await;
        self.old = Old::Asked(Asked {
            question: question.clone(),
            answer: answer.into(),
            checks,
            tested: self.tested.clone(),
            ran_commands: std::mem::take(&mut self.ran_commands),
            files: files.ok().map(|point| point.id),
        });
        self.checking("asking about what failed before");
        self.push_user(&question, "verify")?;
        Ok(Some(question))
    }

    /// Whether files were changed since the question, by a command or an agent. A change that came
    /// from neither is the user's.
    pub(super) async fn went_on(&self) -> bool {
        let Old::Asked(Asked {
            files: Some(then), ..
        }) = &self.old
        else {
            return false;
        };
        if !self.ran_commands {
            return false;
        }
        let Ok(now) = checkpoint::create(&self.workspace, "after turn", "unknown").await else {
            return false;
        };
        let changed = checkpoint::changed(&self.workspace, then, &now.id).await;
        changed.is_ok_and(|files| !files.is_empty())
    }

    /// The old failures are this work's own from here on. Returns its first try: what it had
    /// changed when it was asked, and what failed.
    pub(super) async fn take_old(&mut self) -> (String, Vec<Evidence>) {
        let Old::Asked(asked) = std::mem::replace(&mut self.old, Old::Taken) else {
            return Default::default();
        };
        self.ran_commands |= asked.ran_commands;
        let evidence = self.before.take();
        self.remember_failed(&evidence);
        let diff = match self.checkpoint.as_ref().zip(asked.files) {
            Some((before, then)) => checkpoint::diff(&self.workspace, before, &then).await.ok(),
            None => None,
        };
        (diff.unwrap_or_default(), evidence)
    }

    /// Work that was asked about old failures and left them alone ends as it had before, however the
    /// question went. Returns what was said and what the checks were.
    pub(super) async fn left_alone(&mut self, said: &str) -> Result<Option<(String, Status)>> {
        if !self.old.is_open() || self.went_on().await {
            return Ok(None);
        }
        self.drop_question()?;
        let Old::Asked(asked) = std::mem::take(&mut self.old) else {
            return Ok(None);
        };
        self.ran_commands |= asked.ran_commands;
        self.tested = asked.tested;
        let parts = [asked.answer.trim(), said.trim()];
        let text = parts.into_iter().filter(|part| !part.is_empty());
        let text = text.collect::<Vec<_>>().join("\n\n");
        Ok(Some((text, asked.checks)))
    }

    /// A question that nobody has read must not stand before the user's next message.
    pub(super) fn drop_question(&mut self) -> Result<()> {
        let Old::Asked(Asked { question, .. }) = &self.old else {
            return Ok(());
        };
        if take_back(&mut self.messages, question) {
            self.session
                .append("message_dropped", json!({"text": question}))?;
        }
        Ok(())
    }

    /// What whoever did the work is told when checks fail that are its own to repair.
    pub(super) fn repair(&self, evidence: &[Evidence]) -> String {
        let why = match self.old {
            Old::Taken => {
                "These checks still fail. You went on after you were asked about them, so they are yours to repair now."
            }
            _ => "The checks found problems that were not there before your change.",
        };
        format!("{why} Fix the cause.\n\n{}", describe(evidence))
    }
}

fn question(old: &[Evidence]) -> String {
    let what = match old.iter().all(|e| e.status == Status::FailedBefore) {
        true => "These checks failed before this message too, and they still fail.",
        false => {
            "These checks fail. Each says whether it failed before this message too, or why nobody knows."
        }
    };
    let mut out = format!(
        "{what} If repairing them is part of what the user asked for, go on until they pass. If it is not, change nothing and say so in one line.\n\n[verification]"
    );
    for item in old {
        let rung = format!("{:?}", item.rung).to_lowercase();
        let output = redact_text(&item.output, &[]);
        let output = prompt::cut(&output, 6_000);
        out.push_str(&format!("\n{rung}: fails ({})\n{output}", item.command));
    }
    out
}
