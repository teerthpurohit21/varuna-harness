//! Every skill the user already has, found in place, loaded on demand.

use std::path::PathBuf;

use crate::Result;
use crate::config::Config;
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Skill {
    /// `name`, or `plugin:name` for plugin skills.
    pub name: String,
    pub description: String,
    /// "builtin", "project", "user", "plugin:<name>".
    pub source: String,
    /// Directory holding SKILL.md and its references. `None` for built-ins.
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct SkillSet {
    pub skills: Vec<Skill>,
}

impl SkillSet {
    /// Precedence on a name clash: project > user > plugin > builtin. Project skills need `trusted`.
    pub fn discover(_workspace: &Workspace, _config: &Config, _trusted: bool) -> Self {
        todo!("group G")
    }

    /// Accepts a full name or an unambiguous short one.
    pub fn get(&self, _name: &str) -> Option<&Skill> {
        todo!("group G")
    }

    /// The SKILL.md body without frontmatter, plus the directory so references resolve.
    pub fn load(&self, _name: &str) -> Result<String> {
        todo!("group G")
    }

    /// One line per skill for the system prompt, within a token budget. Built-ins are always listed.
    pub fn index(&self, _max_tokens: usize) -> String {
        todo!("group G")
    }
}
