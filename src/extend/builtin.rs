//! Skills compiled into the binary, so they work on a clean machine.

/// Also the brief of every `varuna review`.
pub const CODE_REVIEW: &str = include_str!("../../assets/skills/code-review/SKILL.md");

/// `(name, full SKILL.md text)`.
pub const SKILLS: &[(&str, &str)] = &[
    (
        "frontend",
        include_str!("../../assets/skills/frontend/SKILL.md"),
    ),
    (
        "backend",
        include_str!("../../assets/skills/backend/SKILL.md"),
    ),
    ("code-review", CODE_REVIEW),
    (
        "harness-lessons",
        include_str!("../../assets/skills/harness-lessons/SKILL.md"),
    ),
    ("yama", include_str!("../../assets/skills/yama/SKILL.md")),
    ("shani", include_str!("../../assets/skills/shani/SKILL.md")),
];

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::extend::skills::{Dirs, SkillSet};
    use crate::workspace::Workspace;

    #[test]
    fn an_installed_code_review_skill_stays_reachable() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let put = |path: &str, text: &str| {
            let path = home.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let load = |name: &str| {
            let dirs = Dirs {
                home: Some(home.path().into()),
                claude_config: Some(home.path().join("cfg")),
                codex_home: None,
            };
            let workspace = Workspace::at(project.path()).unwrap();
            SkillSet::discover_in(&dirs, &workspace, &Config::default(), false)
                .load(name)
                .unwrap()
        };
        put(
            "cfg/plugins/synced/b/id/.claude-plugin/plugin.json",
            r#"{"name":"tool"}"#,
        );
        put(
            "cfg/plugins/synced/b/id/skills/code-review/SKILL.md",
            "---\nname: code-review\ndescription: d\n---\nfrom a plugin",
        );
        assert!(load("code-review").starts_with("# Code review and debugging"));
        assert!(load("tool:code-review").starts_with("from a plugin"));

        put(
            ".claude/skills/code-review/SKILL.md",
            "---\nname: code-review\ndescription: d\n---\nthe user's own",
        );
        assert!(load("code-review").starts_with("the user's own"));
    }
}
