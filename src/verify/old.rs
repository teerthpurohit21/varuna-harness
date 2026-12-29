//! Whoever did the work is asked once about checks that nobody can blame on it.

use super::{Evidence, Status};
use crate::process::clip;
use crate::redaction::redact_text;

/// The question whether to repair these failures.
pub fn question(old: &[Evidence]) -> String {
    let what = match old.iter().all(|e| e.status == Status::FailedBefore) {
        true => "These checks failed before this work too, and they still fail.",
        false => {
            "These checks fail. Each says whether it failed before this work too, or why nobody knows."
        }
    };
    let mut out = format!(
        "{what} If repairing them is part of what the user asked for, go on until they pass. If it is not, change nothing and say so in one line.\n\n[verification]"
    );
    for item in old {
        let rung = format!("{:?}", item.rung).to_lowercase();
        let output = clip(&redact_text(&item.output, &[]), 6_000);
        out.push_str(&format!("\n{rung}: fails ({})\n{output}", item.command));
    }
    out
}
