//! What a menu can offer: the models of one vendor, and how hard each can think.

use serde_json::Value;

use super::{agent, effort, model};
use crate::config::Config;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What `/model` takes.
    pub name: String,
    pub title: String,
    pub efforts: Vec<String>,
}

/// The models behind an agent (`claude`) or a provider (`openai`). An agent's first choice names no
/// model, so its own setting decides.
pub async fn models(source: &str, config: &Config) -> Vec<Choice> {
    let mut found = match source {
        "claude" => claude(&agent::greet_claude().await.unwrap_or_default()),
        "codex" => {
            let list = agent::ask("codex", &["debug", "models"]).await;
            codex(&list.unwrap_or_default())
        }
        "agy" => {
            let list = agent::ask("agy", &["models"]).await;
            agy(&list.unwrap_or_default())
        }
        provider => {
            let models = model::offered(provider, config).await;
            return models
                .into_iter()
                .map(|id| Choice {
                    efforts: usual(&format!("{provider}/{id}")),
                    name: format!("{provider}/{id}"),
                    title: id,
                })
                .collect();
        }
    };
    found.insert(
        0,
        Choice {
            name: source.into(),
            title: "its own setting".into(),
            efforts: usual(source),
        },
    );
    found
}

/// The effort levels from each vendor's documentation, weakest first, for a model that says nothing itself.
pub fn usual(name: &str) -> Vec<String> {
    let source = name.split(['/', ':']).next().unwrap_or(name);
    let levels: &[&str] = match source {
        "claude" | "anthropic" | "codex" | "openai" | "openrouter" => {
            &["low", "medium", "high", "xhigh", "max"]
        }
        "agy" | "gemini" => &["low", "medium", "high", "xhigh"],
        "deepseek" => &["none", "low", "high", "max"],
        "ollama" => &["none", "low", "medium", "high"],
        // Each model of a gateway has its own, where the catalog knows it.
        _ => {
            let known = name
                .split_once('/')
                .and_then(|(id, name)| model::efforts(id, name));
            return known.unwrap_or_else(|| ["low", "medium", "high"].map(Into::into).into());
        }
    };
    levels.iter().map(|level| (*level).into()).collect()
}

/// The answer to `greet_claude`. Older versions are left out, as in Claude's own menu. They can be typed.
fn claude(answer: &str) -> Vec<Choice> {
    let mut lines = answer
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok());
    let answer = lines.find(|line| line["type"] == "control_response");
    let answer = answer.unwrap_or_default();
    let models = answer["response"]["response"]["models"].as_array();
    models
        .into_iter()
        .flatten()
        .filter(|model| model["value"] != "default" && model["overflow"] != true)
        .filter_map(|model| {
            let levels = model["supportedEffortLevels"].as_array();
            Some(Choice {
                name: format!("claude:{}", model["value"].as_str()?),
                title: model["displayName"].as_str()?.into(),
                efforts: known_levels(levels.into_iter().flatten()),
            })
        })
        .collect()
}

/// Levels Varuna does not know, such as one that never stops, are left out.
fn known_levels<'a>(levels: impl Iterator<Item = &'a Value>) -> Vec<String> {
    levels
        .filter_map(Value::as_str)
        .filter(|level| effort::LEVELS.contains(level))
        .map(Into::into)
        .collect()
}

/// The JSON of `codex debug models`.
fn codex(list: &str) -> Vec<Choice> {
    let list: Value = serde_json::from_str(list).unwrap_or_default();
    let models = list["models"].as_array().into_iter().flatten();
    models
        .filter(|model| model["visibility"] == "list")
        .filter_map(|model| {
            let levels = model["supported_reasoning_levels"].as_array();
            Some(Choice {
                name: format!("codex:{}", model["slug"].as_str()?),
                title: model["display_name"].as_str()?.into(),
                efforts: known_levels(levels.into_iter().flatten().map(|level| &level["effort"])),
            })
        })
        .collect()
}

/// `agy models` has a line per model and effort: `gemini-4-neon-high<TAB>Gemini Neon (High)`.
fn agy(list: &str) -> Vec<Choice> {
    let mut found: Vec<Choice> = Vec::new();
    for (id, title) in list.lines().filter_map(|line| line.split_once('\t')) {
        let level = id
            .rsplit_once('-')
            .filter(|(_, l)| effort::LEVELS.contains(l));
        let name = format!("agy:{}", level.map_or(id, |(model, _)| model));
        let title = match level {
            Some(_) => title.rsplit_once(" (").map_or(title, |(title, _)| title),
            None => title,
        };
        let at = found.iter().position(|choice| choice.name == name);
        let at = at.unwrap_or_else(|| {
            found.push(Choice {
                name,
                title: title.trim().into(),
                efforts: Vec::new(),
            });
            found.len() - 1
        });
        found[at]
            .efforts
            .extend(level.map(|(_, level)| level.into()));
    }
    let rank = |level: &String| effort::LEVELS.iter().position(|known| known == level);
    for choice in &mut found {
        choice.efforts.sort_by_key(rank);
    }
    found
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn choice(name: &str, title: &str, efforts: &[&str]) -> Choice {
        Choice {
            name: name.into(),
            title: title.into(),
            efforts: efforts.iter().map(|e| (*e).into()).collect(),
        }
    }

    #[test]
    fn antigravity_lines_become_one_model_with_its_efforts() {
        let list = "gemini-4-neon-high\tGemini Neon (High)\ngemini-4-neon-low\tGemini Neon (Low)\ngemini-pro\tPro (Carbon)\n";
        assert_eq!(
            agy(list),
            [
                choice("agy:gemini-4-neon", "Gemini Neon", &["low", "high"]),
                choice("agy:gemini-pro", "Pro (Carbon)", &[]),
            ]
        );
    }

    #[test]
    fn claude_lists_what_its_own_menu_shows_first() {
        let answer = json!({"type": "control_response", "response": {"response": {"models": [
            {"value": "default", "displayName": "Default", "supportedEffortLevels": ["low"]},
            {"value": "nova", "displayName": "Nova 9", "supportedEffortLevels": ["low", "high", "forever"]},
            {"value": "tiny", "displayName": "Tiny 1"},
            {"value": "nova-8", "displayName": "Nova 8", "overflow": true},
        ]}}});
        let list = format!("{}\n{answer}\n", json!({"type": "system"}));
        assert_eq!(
            claude(&list),
            [
                choice("claude:nova", "Nova 9", &["low", "high"]),
                choice("claude:tiny", "Tiny 1", &[]),
            ]
        );
        assert_eq!(claude("not json"), []);
    }

    #[test]
    fn codex_shows_its_visible_models_and_the_levels_that_end() {
        let list = r#"{"models":[
            {"slug":"a","display_name":"A","visibility":"list","supported_reasoning_levels":[{"effort":"low"},{"effort":"persistent"}]},
            {"slug":"b","display_name":"B","visibility":"hide"}]}"#;
        assert_eq!(codex(list), [choice("codex:a", "A", &["low"])]);
        assert_eq!(codex("not json"), []);
    }

    #[tokio::test]
    async fn an_api_model_is_offered_with_its_vendors_levels() {
        let found = models("deepseek", &Config::default()).await;
        assert_eq!(found[0].name, "deepseek/deepseek-flash");
        assert_eq!(found[0].efforts, ["none", "low", "high", "max"]);
        assert_eq!(usual("lan/my-model"), ["low", "medium", "high"]);
        // From the catalog. A model without levels offers none.
        assert_eq!(usual("groq/openai/gpt-oss-120b"), ["low", "medium", "high"]);
        assert_eq!(
            usual("xai/grok-4.7"),
            model::efforts("xai", "grok-4.7").unwrap()
        );
    }
}
