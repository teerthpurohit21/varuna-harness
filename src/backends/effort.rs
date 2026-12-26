//! How hard a model should think, written after its name: `claude:opus:high`, `openai/gpt-6-sol:low`.

/// Every level any vendor uses, weakest first.
pub const LEVELS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

/// The name without its effort, and the effort.
pub fn split(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once(':') {
        Some((rest, level)) if LEVELS.contains(&level) && !size_tag(rest) => (rest, Some(level)),
        _ => (name, None),
    }
}

/// The same model with another effort, or with the vendor's own default.
pub fn set(name: &str, level: Option<&str>) -> String {
    let (name, _) = split(name);
    match level {
        Some(level) if size_tag(name) => format!("{name}:latest:{level}"),
        Some(level) => format!("{name}:{level}"),
        None => name.into(),
    }
}

/// Ollama has models such as `phi3:medium`, so there an effort only counts after a tag.
fn size_tag(name: &str) -> bool {
    name.starts_with("ollama/") && !name.contains(':')
}

/// What a wrapped agent was asked for: `opus:high`, `opus`, or only `high`.
pub(super) fn of_agent(model: Option<&str>) -> (Option<&str>, Option<&str>) {
    match model {
        Some(level) if LEVELS.contains(&level) => (None, Some(level)),
        Some(model) => {
            let (model, level) = split(model);
            (Some(model), level)
        }
        None => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_effort_is_read_off_the_end_of_any_name() {
        for (name, want) in [
            ("claude", ("claude", None)),
            ("claude:opus", ("claude:opus", None)),
            ("claude:opus:high", ("claude:opus", Some("high"))),
            ("codex:low", ("codex", Some("low"))),
            ("openai/gpt-6-sol:max", ("openai/gpt-6-sol", Some("max"))),
            ("openrouter/a/b:free", ("openrouter/a/b:free", None)),
            ("ollama/phi3:medium", ("ollama/phi3:medium", None)),
            (
                "ollama/phi3:medium:low",
                ("ollama/phi3:medium", Some("low")),
            ),
        ] {
            assert_eq!(split(name), want, "{name}");
        }
    }

    #[test]
    fn setting_an_effort_replaces_the_old_one() {
        assert_eq!(set("claude:opus:high", Some("low")), "claude:opus:low");
        assert_eq!(set("codex:high", None), "codex");
        let local = set("ollama/qwen3", Some("low"));
        assert_eq!(split(&local), ("ollama/qwen3:latest", Some("low")));
    }
}
