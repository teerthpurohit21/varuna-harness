//! Every skill the user already has, found in place, loaded on demand.

use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::backends::agent::account;
use crate::config::Config;
use crate::protocol::ToolSpec;
use crate::tools::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use crate::workspace::{Workspace, elsewhere, real_path};
use crate::{Error, Result};

use super::{builtin, floor, frontmatter, read_small};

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
    /// `disable-model-invocation`: loadable by name, never advertised.
    hidden: BTreeSet<String>,
}

/// Where the user's own skills, commands and plugins live. Injected in tests.
#[derive(Debug, Clone, Default)]
pub struct Dirs {
    pub home: Option<PathBuf>,
    /// Of the Claude account in use, unless that is `~/.claude`.
    pub claude_config: Option<PathBuf>,
    /// `$CODEX_HOME`.
    pub codex_home: Option<PathBuf>,
}

impl Dirs {
    pub fn from_env() -> Self {
        let var = |name| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            home: dirs::home_dir(),
            claude_config: match account::current() {
                account::Home::At(dir) => Some(dir),
                account::Home::Default => None,
            },
            codex_home: var("CODEX_HOME"),
        }
    }

    fn under_home(&self, path: &str) -> Option<PathBuf> {
        self.home.as_ref().map(|home| home.join(path))
    }

    /// The folder of the Claude account in use.
    pub(crate) fn active_claude(&self) -> Option<PathBuf> {
        self.claude_config
            .clone()
            .or_else(|| self.under_home(".claude"))
    }

    /// The active config dir first, then `~/.claude`.
    pub(crate) fn claude_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = [self.claude_config.clone(), self.under_home(".claude")]
            .into_iter()
            .flatten()
            .collect();
        dirs.dedup();
        dirs
    }
}

impl SkillSet {
    /// Precedence on a name clash: project > user > plugin > builtin. Project skills need `trusted`.
    pub fn discover(workspace: &Workspace, config: &Config, trusted: bool) -> Self {
        // What the user of this computer has installed must not decide how a test ends.
        let dirs = if cfg!(test) {
            Dirs::default()
        } else {
            Dirs::from_env()
        };
        Self::discover_in(&dirs, workspace, config, trusted)
    }

    pub fn discover_in(dirs: &Dirs, workspace: &Workspace, config: &Config, trusted: bool) -> Self {
        let mut found = Finder::default();
        if trusted {
            for dir in [".claude/skills", ".agents/skills"] {
                found.scan(&workspace.root().join(dir), "project", None);
            }
        }
        for dir in &config.skill_dirs {
            let dir = match dir.strip_prefix("~/") {
                Some(rest) => dirs.under_home(rest),
                None => Some(workspace.root().join(dir)),
            };
            if let Some(dir) = dir {
                found.scan(&dir, "user", None);
            }
        }
        for dir in dirs.claude_dirs() {
            found.scan(&dir.join("skills"), "user", None);
            for bucket in subdirs(&dir.join("skills/synced")) {
                found.scan(&bucket, "user", None);
            }
        }
        if let Some(dir) = dirs.under_home(".agents/skills") {
            found.scan(&dir, "user", None);
        }
        if let Some(codex) = dirs
            .codex_home
            .clone()
            .or_else(|| dirs.under_home(".codex"))
        {
            found.scan(&codex.join("skills"), "user", None);
            found.scan(&codex.join("skills/.system"), "user", None);
        }
        if let Some(config_dir) = dirs.active_claude() {
            found.plugins(&config_dir, workspace, trusted);
        }
        for (name, text) in builtin::SKILLS {
            found.add(text, name, "builtin", None, None);
        }
        found.set
    }

    /// Accepts a full name or an unambiguous short one.
    pub fn get(&self, name: &str) -> Option<&Skill> {
        if let Some(skill) = self.skills.iter().find(|s| s.name == name) {
            return Some(skill);
        }
        let mut short = self.skills.iter().filter(|s| {
            s.name
                .split_once(':')
                .is_some_and(|(_, short)| short == name)
        });
        short.next().filter(|_| short.next().is_none())
    }

    /// The SKILL.md body without frontmatter, plus the directory so references resolve.
    pub fn load(&self, name: &str) -> Result<String> {
        let skill = self.get(name).ok_or_else(|| {
            let near: Vec<&str> = self
                .skills
                .iter()
                .filter(|s| s.name.contains(name))
                .take(10)
                .map(|s| s.name.as_str())
                .collect();
            Error::tool(if near.is_empty() {
                format!("No skill named '{name}'. Use a name from the skill list.")
            } else {
                format!(
                    "No single skill named '{name}'. Use one of: {}",
                    near.join(", ")
                )
            })
        })?;
        let text = match &skill.dir {
            Some(dir) => read_small(&dir.join("SKILL.md")),
            None => builtin::SKILLS
                .iter()
                .find(|(n, _)| *n == skill.name)
                .map(|(_, t)| t.to_string()),
        };
        let text = text.ok_or_else(|| {
            Error::tool(format!(
                "Skill '{}' can no longer be read. Restart to rescan.",
                skill.name
            ))
        })?;
        let body = frontmatter(&text).map_or(text.as_str(), |(_, body)| body);
        Ok(match &skill.dir {
            Some(dir) => format!("{body}\n\nBase directory: {}", dir.display()),
            None => body.to_string(),
        })
    }

    /// One line per skill for the system prompt, within a token budget. Built-ins are always listed.
    pub fn index(&self, max_tokens: usize) -> String {
        let max = max_tokens.saturating_mul(4);
        let mut listed: Vec<&Skill> = self
            .skills
            .iter()
            .filter(|s| !self.hidden.contains(&s.name))
            .collect();
        // Stable: built-ins first, the rest stay in precedence order.
        listed.sort_by_key(|s| s.source != "builtin");
        let line = |s: &Skill, width: usize| {
            let description = s
                .description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            match width {
                0 => format!("- {}\n", s.name),
                _ => format!(
                    "- {}: {}\n",
                    s.name,
                    &description[..floor(&description, width)]
                ),
            }
        };
        // Shorter descriptions beat dropped skills.
        for width in [200, 100, 50] {
            let out: String = listed.iter().map(|s| line(s, width)).collect();
            if out.len() <= max {
                return out;
            }
        }
        let mut out = String::new();
        for (i, skill) in listed.iter().enumerate() {
            let next = line(skill, if skill.source == "builtin" { 100 } else { 0 });
            if skill.source != "builtin" && out.len() + next.len() + 40 > max {
                out.push_str(&format!("({} more skills not listed)\n", listed.len() - i));
                break;
            }
            out.push_str(&next);
        }
        out
    }
}

#[derive(Default)]
struct Finder {
    set: SkillSet,
    names: HashSet<String>,
}

/// Visible subdirectories (symlinks followed), sorted so precedence is stable.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    found.sort();
    found
}

fn json_file(path: &Path) -> Value {
    read_small(path)
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

impl Finder {
    fn scan(&mut self, root: &Path, source: &str, plugin: Option<&str>) {
        for dir in subdirs(root) {
            self.dir(dir, source, plugin);
        }
    }

    fn dir(&mut self, dir: PathBuf, source: &str, plugin: Option<&str>) {
        if let Some(text) = read_small(&dir.join("SKILL.md")) {
            let fallback = dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            self.add(&text, &fallback, source, plugin, Some(dir));
        }
    }

    fn add(
        &mut self,
        text: &str,
        fallback: &str,
        source: &str,
        plugin: Option<&str>,
        dir: Option<PathBuf>,
    ) {
        let Some((meta, body)) = frontmatter(text) else {
            return;
        };
        let field = |key: &str| meta.get(key).and_then(|v| v.as_str()).map(str::trim);
        let usable =
            |n: &&str| !n.is_empty() && !n.contains(|c: char| c.is_whitespace() || c == ':');
        // Built-ins are keyed by the name in builtin::SKILLS so `load` can find the text.
        let base = dir
            .as_ref()
            .and_then(|_| field("name").filter(usable))
            .unwrap_or(fallback);
        let name = match plugin {
            Some(plugin) => format!("{plugin}:{base}"),
            None => base.to_string(),
        };
        if !self.names.insert(name.clone()) {
            return;
        }
        let description = field("description").filter(|d| !d.is_empty()).map_or_else(
            || {
                let first = body
                    .lines()
                    .map(|l| l.trim_start_matches('#').trim())
                    .find(|l| !l.is_empty());
                first.unwrap_or_default().to_string()
            },
            str::to_string,
        );
        let disabled = meta
            .get("disable-model-invocation")
            .is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true"));
        if disabled {
            self.set.hidden.insert(name.clone());
        }
        self.set.skills.push(Skill {
            name,
            description,
            source: source.to_string(),
            dir,
        });
    }

    fn plugins(&mut self, config_dir: &Path, workspace: &Workspace, trusted: bool) {
        let mut enabled = serde_json::Map::new();
        let mut settings = vec![config_dir.join("settings.json")];
        if trusted {
            settings.push(workspace.root().join(".claude/settings.json"));
            settings.push(workspace.root().join(".claude/settings.local.json"));
        }
        for file in settings {
            if let Value::Object(mut json) = json_file(&file)
                && let Some(Value::Object(map)) = json.remove("enabledPlugins")
            {
                enabled.extend(map);
            }
        }

        // Only the recorded installPath: the cache also keeps every old version.
        let installed = json_file(&config_dir.join("plugins/installed_plugins.json"));
        for (key, entries) in installed["plugins"].as_object().into_iter().flatten() {
            if enabled.get(key) != Some(&Value::Bool(true)) {
                continue;
            }
            let applies = |e: &&Value| match e["projectPath"].as_str() {
                Some(project) => workspace.root().starts_with(project),
                None => true,
            };
            let path = entries.as_array().into_iter().flatten().find(applies);
            if let Some(path) = path.and_then(|e| e["installPath"].as_str()) {
                self.plugin(Path::new(path), key.split('@').next().unwrap_or(key));
            }
        }

        for bucket in subdirs(&config_dir.join("plugins/synced")) {
            let manifest = json_file(&bucket.join("manifest.json"));
            for root in subdirs(&bucket) {
                let folder = root
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let meta = json_file(&root.join(".claude-plugin/plugin.json"));
                let Some(name) = meta["name"].as_str() else {
                    continue;
                };
                let market = manifest["plugins"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["name"].as_str() == Some(&folder))
                    .and_then(|p| p["marketplaceName"].as_str())
                    .unwrap_or("synced");
                if enabled.get(&format!("{name}@{market}")) != Some(&Value::Bool(false)) {
                    self.plugin(&root, name);
                }
            }
        }
    }

    fn plugin(&mut self, root: &Path, key: &str) {
        let manifest = json_file(&root.join(".claude-plugin/plugin.json"));
        let name = manifest["name"].as_str().unwrap_or(key);
        let source = format!("plugin:{name}");
        let declared: Vec<&str> = match &manifest["skills"] {
            Value::String(one) => vec![one],
            Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
            _ => vec!["skills"],
        };
        for entry in declared {
            let relative = Path::new(entry);
            if !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
            {
                continue;
            }
            let path = root.join(relative);
            if path.join("SKILL.md").is_file() {
                self.dir(path, &source, Some(name));
            } else {
                self.scan(&path, &source, Some(name));
            }
        }
    }
}

/// The read-only `skill` tool: loads a skill, or a reference file from its directory.
pub fn tool(set: Arc<SkillSet>) -> Arc<dyn Tool> {
    Arc::new(SkillTool(set))
}

struct SkillTool(Arc<SkillSet>);

impl SkillTool {
    fn reference(&self, name: &str, file: &str) -> Result<String> {
        let skill = self.0.get(name);
        let dir = skill.and_then(|s| s.dir.as_ref()).ok_or_else(|| {
            Error::tool(format!(
                "Skill '{name}' has no files. Call skill with only `name`."
            ))
        })?;
        let missing = || {
            Error::tool(format!(
                "No file '{file}' in skill '{name}'. Check the path."
            ))
        };
        // Canonicalize both sides: skill directories are often symlinks.
        let root = real_path(dir).map_err(|_| missing())?;
        let path = root.join(file);
        let is_here = elsewhere(&path, &root).is_none();
        let path = match is_here {
            true => real_path(path).map_err(|_| missing())?,
            false => path,
        };
        if !(is_here && path.starts_with(&root)) {
            return Err(Error::tool(format!(
                "{file} is outside the skill directory. Use a path inside it."
            )));
        }
        read_small(&path).ok_or_else(missing)
    }
}

/// Instructions are paged, never cut in the middle.
fn page(text: &str, offset: u64) -> String {
    let start = floor(text, usize::try_from(offset).unwrap_or(usize::MAX));
    let end = floor(text, start.saturating_add(MAX_OUTPUT_BYTES - 200));
    let mut out = text[start..end].to_string();
    if end < text.len() {
        out.push_str(&format!(
            "\n[{} of {} bytes shown. Call skill again with offset={end} for the rest.]",
            end - start,
            text.len()
        ));
    }
    out
}

#[async_trait]
impl Tool for SkillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skill".into(),
            description: "Load a skill's instructions by name. Pass `file` to read a reference file from that skill's directory, and `offset` to continue a long one.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Skill name from the skill list"},
                    "file": {"type": "string", "description": "Path relative to the skill directory"},
                    "offset": {"type": "integer", "description": "Byte offset to continue from"}
                },
                "required": ["name"]
            }),
        }
    }

    fn subjects(&self, args: &Value, _workspace: &Workspace) -> Result<Vec<Subject>> {
        if args["name"].as_str().is_none_or(str::is_empty) {
            return Err(Error::tool("skill needs a `name` string."));
        }
        Ok(vec![Subject::Internal])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, _ctx: &ToolCtx) -> Result<ToolOutput> {
        let name = args["name"]
            .as_str()
            .ok_or_else(|| Error::tool("skill needs a `name` string."))?;
        let text = match args["file"].as_str().filter(|f| !f.is_empty()) {
            Some(file) => self.reference(name, file)?,
            None => self.0.load(name)?,
        };
        Ok(ToolOutput::text(page(
            &text,
            args["offset"].as_u64().unwrap_or(0),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn md(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\n# Body of {description}\n")
    }

    #[test]
    fn discovers_with_precedence_trust_and_plugins() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let (h, p) = (home.path(), project.path());
        put(
            p,
            ".claude/skills/deploy/SKILL.md",
            &md("deploy", "project deploy"),
        );
        put(
            h,
            ".claude/skills/deploy/SKILL.md",
            &md("deploy", "user deploy"),
        );
        put(
            h,
            "war/skills/synced/bucket/pdf/SKILL.md",
            &md("pdf", "synced pdf"),
        );
        put(
            h,
            "war/skills/synced/.bucket-x/no/SKILL.md",
            &md("no", "hidden dir"),
        );
        put(
            h,
            ".codex/skills/.system/imagegen/SKILL.md",
            &md("imagegen", "codex"),
        );
        put(
            h,
            ".agents/skills/secret/SKILL.md",
            "---\ndescription: by hand\ndisable-model-invocation: true\n---\nmanual",
        );
        put(
            h,
            ".claude/skills/broken/SKILL.md",
            "---\ndescription: [unclosed\n---\n",
        );

        let cache = h.join("war/plugins/cache/m/tool");
        put(
            &cache,
            "1.0/skills/old/SKILL.md",
            &md("old", "stale version"),
        );
        put(
            &cache,
            "2.0/.claude-plugin/plugin.json",
            r#"{"name":"tool","skills":["./picked/a","../escape"]}"#,
        );
        put(&cache, "2.0/picked/a/SKILL.md", &md("a", "plugin a"));
        put(
            &cache,
            "2.0/skills/unlisted/SKILL.md",
            &md("unlisted", "not declared"),
        );
        put(&cache, "off/skills/off/SKILL.md", &md("off", "disabled"));
        put(
            h,
            "war/plugins/installed_plugins.json",
            &json!({"plugins": {
                "tool@m": [{"scope": "user", "installPath": cache.join("2.0")}],
                "off@m": [{"scope": "user", "installPath": cache.join("off")}],
            }})
            .to_string(),
        );
        put(
            h,
            "war/settings.json",
            r#"{"enabledPlugins":{"tool@m":true,"off@m":false}}"#,
        );
        put(
            h,
            "war/plugins/synced/b/uuid/.claude-plugin/plugin.json",
            r#"{"name":"powers"}"#,
        );
        put(
            h,
            "war/plugins/synced/b/uuid/skills/tdd/SKILL.md",
            &md("tdd", "synced plugin"),
        );

        let dirs = Dirs {
            home: Some(h.into()),
            claude_config: Some(h.join("war")),
            codex_home: None,
        };
        let ws = Workspace::at(p).unwrap();
        let set = SkillSet::discover_in(&dirs, &ws, &Config::default(), true);
        let names: Vec<&str> = set.skills.iter().map(|s| s.name.as_str()).collect();
        for expected in [
            "deploy",
            "pdf",
            "imagegen",
            "secret",
            "tool:a",
            "powers:tdd",
            "frontend",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} missing from {names:?}"
            );
        }
        for absent in ["no", "broken", "tool:old", "tool:unlisted", "off:off"] {
            assert!(!names.contains(&absent), "{absent} must not be found");
        }
        assert_eq!(set.get("deploy").unwrap().source, "project");
        assert_eq!(set.get("a").unwrap().name, "tool:a");
        let loaded = set.load("a").unwrap();
        assert!(loaded.starts_with("# Body of plugin a"), "{loaded}");
        assert!(loaded.contains("Base directory: ") && loaded.ends_with("picked/a"));
        assert!(!set.load("frontend").unwrap().starts_with("---"));
        assert!(set.load("nope").is_err());

        let index = set.index(100_000);
        assert!(index.starts_with("- frontend: "));
        assert!(index.contains("- deploy: project deploy"));
        assert!(!index.contains("- secret"));
        assert_eq!(set.load("secret").unwrap().lines().next(), Some("manual"));
        let tiny = set.index(1);
        assert!(
            tiny.contains("- shani")
                && tiny.contains("more skills not listed")
                && !tiny.contains("deploy")
        );

        let untrusted = SkillSet::discover_in(&dirs, &ws, &Config::default(), false);
        assert_eq!(untrusted.get("deploy").unwrap().source, "user");
    }

    #[test]
    fn long_skills_page_and_loose_frontmatter_loads() {
        let text = "é".repeat(MAX_OUTPUT_BYTES);
        let (mut offset, mut joined) = (0, String::new());
        loop {
            let part = page(&text, offset);
            assert!(part.len() <= MAX_OUTPUT_BYTES);
            let Some((body, note)) = part.split_once("\n[") else {
                joined.push_str(&part);
                break;
            };
            joined.push_str(body);
            offset = note
                .split("offset=")
                .nth(1)
                .unwrap()
                .split(' ')
                .next()
                .unwrap()
                .parse()
                .unwrap();
        }
        assert_eq!(joined, text);
        let (meta, body) =
            frontmatter("---\nname: a\ndescription: Triggers on: x\n---\nb").unwrap();
        assert_eq!(
            (meta.get("description").and_then(|v| v.as_str()), body),
            (Some("Triggers on: x"), "b")
        );
        assert!(frontmatter("---\nname: [a\n---\n").is_none());
        assert!(frontmatter("---\nname: a\n").is_none());
    }

    #[test]
    fn references_cannot_escape_the_skill_directory() {
        if !crate::workspace::can_link() {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        put(home.path(), "real/s/SKILL.md", &md("s", "d"));
        put(home.path(), "real/s/reference/x.md", "ref text");
        put(home.path(), "real/outside.txt", "outside");
        std::fs::create_dir_all(home.path().join(".claude/skills")).unwrap();
        crate::workspace::symlink(
            home.path().join("real/s"),
            home.path().join(".claude/skills/s"),
        )
        .unwrap();
        crate::workspace::symlink("../outside.txt", home.path().join("real/s/link")).unwrap();
        let dirs = Dirs {
            home: Some(home.path().into()),
            ..Dirs::default()
        };
        let ws = Workspace::at(home.path()).unwrap();
        let tool = SkillTool(Arc::new(SkillSet::discover_in(
            &dirs,
            &ws,
            &Config::default(),
            false,
        )));
        assert_eq!(tool.reference("s", "reference/x.md").unwrap(), "ref text");
        for bad in ["../outside.txt", "link", "/etc/passwd", "missing"] {
            assert!(tool.reference("s", bad).is_err(), "{bad}");
        }
        assert!(tool.reference("frontend", "x").is_err());
        #[cfg(unix)]
        {
            // To Windows the first of these two folders is another computer, and only a look finds the file.
            let there = format!("/{}/real/s/reference/x.md", ws.root().display());
            assert_eq!(tool.reference("s", &there).unwrap(), "ref text");
            crate::workspace::AS_ON_WINDOWS.set(true);
            assert!(tool.reference("s", &there).is_err());
        }
        assert!(tool.subjects(&json!({}), &ws).is_err());
        assert_eq!(
            tool.subjects(&json!({"name": "s"}), &ws).unwrap(),
            [Subject::Internal]
        );
    }

    /// Reads the real machine's skills: `cargo test --lib extend::skills -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn measure_this_machine() {
        let ws = Workspace::detect(".").unwrap();
        let started = std::time::Instant::now();
        let set = SkillSet::discover_in(&Dirs::from_env(), &ws, &Config::default(), true);
        let took = started.elapsed();
        let mut by_source = std::collections::BTreeMap::new();
        for skill in &set.skills {
            *by_source.entry(skill.source.clone()).or_insert(0) += 1;
        }
        let big = set
            .skills
            .iter()
            .filter(|s| set.load(&s.name).map_or(0, |t| t.len()) > MAX_OUTPUT_BYTES)
            .count();
        println!(
            "{} skills ({} hidden) in {took:?}; over output cap: {big}; {by_source:#?}",
            set.skills.len(),
            set.hidden.len()
        );
        println!("index(4000 tokens) = {} bytes", set.index(4000).len());
        // Which SKILL.md files were rejected for bad frontmatter.
        for skill_root in Dirs::from_env().claude_dirs() {
            for dir in subdirs(&skill_root.join("skills")) {
                if let Some(text) = read_small(&dir.join("SKILL.md"))
                    && frontmatter(&text).is_none()
                {
                    println!("bad frontmatter: {}", dir.display());
                }
            }
        }
    }
}
