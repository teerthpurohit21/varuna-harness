//! What the agents of a team said, made ready for the chat: each under its own name only, with its
//! files where the user has them, and with a plain reason when it did not finish.

use std::collections::BTreeMap;

use unicode_width::UnicodeWidthChar;

use super::{TaskReport, TaskState};
use crate::backends::{self, split};
use crate::protocol::DelegateStatus;
use crate::vcs::git::COPIES;
use crate::workspace::{Workspace, slashed};

pub(super) struct Voices {
    /// Holds the agents' copies of the checkout, each named after its task.
    copies: String,
    /// How many bytes of `copies` name the top of the user's own checkout.
    top: usize,
    /// What each member is called, by its task.
    names: BTreeMap<String, String>,
    /// Whether the user can look at the branches of this run.
    has_branches: bool,
}

impl Voices {
    /// `depth` is how many folders the workspace is below the top of the checkout.
    pub fn new(
        workspace: &Workspace,
        swarm: &str,
        depth: usize,
        names: BTreeMap<String, String>,
        has_branches: bool,
    ) -> Self {
        let top = workspace.root().ancestors().nth(depth);
        let top = top.map_or_else(String::new, slashed);
        Self {
            copies: slashed(&workspace.state_dir().join(COPIES).join(swarm)),
            top: top.trim_end_matches('/').len(),
            names,
            has_branches,
        }
    }

    pub fn name<'a>(&'a self, task: &'a str) -> &'a str {
        self.names.get(task).map_or(task, String::as_str)
    }

    /// The final answer of one agent.
    pub fn answer(&self, report: &TaskReport) -> String {
        let said = self.said(report);
        if matches!(report.state, TaskState::Merged | TaskState::NoChange) {
            let copy = report.worktree.as_ref();
            return match copy.filter(|_| !report.unrecorded.is_empty()) {
                Some(copy) => format!(
                    "{said}\n\nNOT in your files, because git does not record it: {}. It is in {}",
                    report.unrecorded.join(", "),
                    copy.display()
                ),
                None => said,
            };
        }
        let mut out = match failed_run(report) {
            // This is the reason and what it had said by then.
            Some(why) => format!("It did not finish: {}", self.clean(report, why)),
            None if said.is_empty() => reason(report),
            None => format!("{said}\n\n{}", reason(report)),
        };
        if let Some(branch) = &report.branch {
            let place = match report.worktree.as_ref().filter(|_| !self.has_branches) {
                Some(copy) => format!("in {}", copy.display()),
                None => format!("on branch {branch}"),
            };
            out.push_str(&format!("\nWhat it did is kept {place}."));
        }
        out
    }

    /// What an agent said, for one that starts after it in the copy named `to`.
    pub fn handed_on(&self, report: &TaskReport, to: &str) -> String {
        let said = report.result.as_ref().map_or("", |r| &r.summary);
        let said = self.under_one_name(said, report);
        if report.worktree.is_some() {
            return said;
        }
        let copies = format!("{}/", self.copies);
        moved(&said, &format!("{copies}{}", report.id), copies.len(), to)
    }

    fn under_one_name(&self, text: &str, report: &TaskReport) -> String {
        let own = [self.name(&report.id), &report.agent];
        let team: Vec<&str> = self.names.values().map(String::as_str).collect();
        under_one_name(text, own, &team)
    }

    fn said(&self, report: &TaskReport) -> String {
        let said = report.result.as_ref().map_or("", |r| &r.summary);
        self.clean(report, said)
    }

    fn clean(&self, report: &TaskReport, text: &str) -> String {
        let text = self.under_one_name(text, report);
        if report.worktree.is_some() {
            // The files it names are still there.
            return text;
        }
        let copy = format!("{}/{}", self.copies, report.id);
        moved(&text, &copy, self.top, "")
    }
}

/// What an agent that ended by itself without finishing left as its last words.
fn failed_run(report: &TaskReport) -> Option<&str> {
    let ended = [DelegateStatus::Completed, DelegateStatus::Cancelled];
    let run = report.result.as_ref()?;
    (report.state == TaskState::AgentFailed && !ended.contains(&run.status))
        .then_some(run.summary.as_str())
}

/// Why there is no work of this agent, or not all of it.
fn reason(report: &TaskReport) -> String {
    let note = report.note.trim();
    match report.state {
        TaskState::Cancelled => {
            let answered = report.result.as_ref().map(|r| r.status);
            let how = if report.attempts.is_empty() {
                "It was stopped before it started."
            } else if answered == Some(DelegateStatus::Completed) {
                "It was stopped after it had answered, so nothing it changed is in your files."
            } else {
                "It was stopped before it was finished."
            };
            // The first line of the note only says that it was cancelled.
            match note.split_once('\n') {
                Some((_, more)) => format!("{how}\n{more}"),
                None => how.to_owned(),
            }
        }
        TaskState::Blocked => format!("It was not started: it {note}."),
        TaskState::AgentFailed => format!("It did not finish: {note}"),
        _ => format!("Its work is not in your files: {note}"),
    }
}

/// An answer in which nobody else seems to speak. In the chat a heading with an agent's name says who
/// does, so here the agent's own at the start is dropped and any other becomes bold text.
fn under_one_name(text: &str, own: [&str; 2], team: &[&str]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut code: Option<&str> = None;
    let mut lines = text.trim_end().lines().peekable();
    while let Some(line) = lines.next() {
        let edge = fence(line);
        if let Some(mark) = code {
            let ends = edge.is_some_and(|run| run.starts_with(mark) && line.trim() == run);
            code = code.filter(|_| !ends);
        } else if edge.is_some() {
            code = edge;
        } else if let Some(title) = heading(line, lines.peek().copied())
            && is_agent(&title, team)
        {
            // The line under it, where that is what makes it a heading.
            lines.next_if(|_| level(line).is_none());
            let mine = own.iter().any(|name| is_called(&title, name));
            if !(mine && out.iter().all(|line| line.trim().is_empty())) {
                out.push(format!("**{title}**"));
            }
            continue;
        }
        out.push(line.to_owned());
    }
    if let Some(mark) = code {
        // Or the next agent's answer would be part of the code.
        out.push(mark.to_owned());
    }
    out.join("\n").trim().to_owned()
}

/// The backticks or tildes that begin or end a block of code.
fn fence(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|c| "`~".contains(*c))?;
    let rest = line.trim_start_matches(mark);
    let run = &line[..line.len() - rest.len()];
    (run.len() >= 3).then_some(run)
}

/// What a line says as a heading: with `#` before it, or with a line of `=` or `-` under it.
fn heading(line: &str, under: Option<&str>) -> Option<String> {
    let title = match level(line) {
        Some(level) => &line.trim_start()[level..],
        None if under.is_some_and(underlines) => line,
        None => return None,
    };
    // Nobody sees these, so they do not make it another name.
    let seen = |c: &char| c.is_whitespace() || c.width().is_some_and(|width| width > 0);
    let title: String = title.chars().filter(seen).collect();
    let decorated = |c: char| c.is_whitespace() || "#*_`:@".contains(c);
    Some(title.trim_matches(decorated).to_owned())
}

/// How many `#` a heading begins with.
fn level(line: &str) -> Option<usize> {
    let line = line.trim_start();
    let title = line.trim_start_matches('#');
    let level = line.len() - title.len();
    ((1..=6).contains(&level) && title.starts_with(char::is_whitespace)).then_some(level)
}

fn underlines(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty()
        && ['=', '-']
            .iter()
            .any(|mark| line.trim_matches(*mark).is_empty())
}

/// Also one with its model or its part behind the name: `Claude (reviewer)`, `codex - review`.
fn is_agent(title: &str, team: &[&str]) -> bool {
    let (name, rest) = title.split_once(char::is_whitespace).unwrap_or((title, ""));
    let bare = name.trim_end_matches([':', ',', ';', '-', '–', '—', '|', '/']);
    // `Codex setup` is about it, and `Codex - setup` is by it.
    let by_it = bare.len() < name.len() || !rest.trim_start().starts_with(char::is_alphanumeric);
    let member = |agent: &&str| is_called(bare, agent);
    by_it && (team.iter().any(member) || backends::agent(&bare.to_ascii_lowercase()).is_some())
}

/// By its whole name, or without its model.
fn is_called(name: &str, agent: &str) -> bool {
    [agent, split(agent).0]
        .iter()
        .any(|agent| name.eq_ignore_ascii_case(agent))
}

/// `text` with every path that starts with `from` starting with the first `keep` bytes of it and `to`.
fn moved(text: &str, from: &str, keep: usize, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(next) = rest.chars().next() {
        if let Some((kept, end)) = written(rest.as_bytes(), from.as_bytes(), keep) {
            out.push_str(&rest[..kept]);
            out.push_str(to);
            rest = &rest[end..];
        } else {
            out.push(next);
            rest = &rest[next.len_utf8()..];
        }
    }
    out
}

/// Where `path` ends in a text that starts with it, and where its first `keep` bytes end. In a link
/// any byte may be escaped, and which ones are depends on who wrote it.
fn written(text: &[u8], path: &[u8], keep: usize) -> Option<(usize, usize)> {
    let (mut at, mut kept) = (0, 0);
    for (done, &want) in path.iter().enumerate() {
        if done == keep {
            kept = at;
        }
        at += match text.get(at..at + 3).and_then(unescaped) {
            Some(byte) if byte == want => 3,
            _ => {
                let byte = *text.get(at)?;
                // Windows has two ways to write a path, and an agent may use either.
                let same = byte == want || (want == b'/' && byte == b'\\');
                same.then_some(1)?
            }
        };
    }
    // `claude-2` is another copy than `claude`.
    let longer = text
        .get(at)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-');
    (!longer).then_some((kept, at))
}

/// The byte that `%20` stands for.
fn unescaped(text: &[u8]) -> Option<u8> {
    let digits = std::str::from_utf8(text.strip_prefix(b"%")?).ok()?;
    u8::from_str_radix(digits, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaned(text: &str) -> String {
        let own = ["claude:opus-2", "claude:opus"];
        under_one_name(text, own, &["claude:opus", "claude:opus-2", "local/one"])
    }

    #[test]
    fn only_the_agents_own_heading_at_the_start_is_dropped() {
        for (said, shown) in [
            ("# Claude\n\nIt is safe.", "It is safe."),
            ("## claude:opus\n## claude\nIt is safe.", "It is safe."),
            (
                "It is safe.\n## claude\nReally.",
                "It is safe.\n**claude**\nReally.",
            ),
            ("  ### @codex:\nNo.", "**codex**\nNo."),
            ("## agy (tester)\nNo.", "**agy (tester)**\nNo."),
            ("## local/one\nNo.", "**local/one**\nNo."),
            ("## Claude's plan\nOne step.", "## Claude's plan\nOne step."),
            ("## Codex setup\nOne step.", "## Codex setup\nOne step."),
            ("## codex - review\nNo.", "**codex - review**\nNo."),
            ("## codex: review\nNo.", "**codex: review**\nNo."),
            ("## codex — review\nNo.", "**codex — review**\nNo."),
            ("# claude:opus-2\nYes.", "Yes."),
            ("codex\n=====\nNo.", "**codex**\nNo."),
            ("claude\n---\nYes.\n\nagy\n-\nNo.", "Yes.\n\n**agy**\nNo."),
            ("a plan\n===\nOne step.", "a plan\n===\nOne step."),
            ("## \u{200b}co\u{2060}dex\nNo.", "**codex**\nNo."),
            ("##claude is a tag", "##claude is a tag"),
        ] {
            assert_eq!(cleaned(said), shown, "{said}");
        }
    }

    #[test]
    fn code_is_left_alone_and_always_ends() {
        for (said, shown) in [
            (
                "```md\n## codex\n```\n## codex",
                "```md\n## codex\n```\n**codex**",
            ),
            ("~~~\n```\n## codex", "~~~\n```\n## codex\n~~~"),
            ("````\n```\n````", "````\n```\n````"),
        ] {
            assert_eq!(cleaned(said), shown, "{said}");
        }
    }

    #[test]
    fn a_path_is_found_however_it_is_written_and_only_as_a_whole() {
        let copy = "/a b/ü/.varuna/worktrees/1/claude";
        let top = "/a b/ü".len();
        for (said, shown) in [
            (
                "in /a b/ü/.varuna/worktrees/1/claude/x.rs",
                "in /a b/ü/x.rs",
            ),
            (
                "file:///a%20b/%C3%BC/%2evaruna/worktrees/1/claude/x%20y",
                "file:///a%20b/%C3%BC/x%20y",
            ),
            (r"\a b\ü\.varuna\worktrees\1\claude\x", r"\a b\ü\x"),
            ("`/a b/ü/.varuna/worktrees/1/claude`", "`/a b/ü`"),
            (
                "/a b/ü/.varuna/worktrees/1/claude-2/x",
                "/a b/ü/.varuna/worktrees/1/claude-2/x",
            ),
            ("100% of /a b/ü/src, 5%2", "100% of /a b/ü/src, 5%2"),
        ] {
            assert_eq!(moved(said, copy, top, ""), shown, "{said}");
        }
    }
}
