use super::*;
use crate::cli::ui::Paint;

fn nothing() -> Here {
    Here {
        agents: ["claude", "codex", "agy"]
            .map(|id| (id, Standing::Missing))
            .into(),
        ollama: Standing::Missing,
        saved: Vec::new(),
        chatgpt: false,
        providers: all_providers(),
    }
}

fn all_providers() -> Vec<Known> {
    futures::executor::block_on(by_popularity(&Config::default()))
}

fn shown(here: &Here) -> Vec<String> {
    let items = rows(here).into_iter().map(|row| row.item).collect();
    let rows = Menu::new(items, 0).rows(Paint::none(), 20);
    rows.iter().map(|row| row.trim_end().to_owned()).collect()
}

fn called(here: &Here, way: &str) -> Vec<Way> {
    named(&rows(here), way)
}

#[test]
fn with_nothing_installed_a_way_that_works_is_selected_and_the_missing_ones_come_last() {
    let shown = shown(&nothing());
    assert_eq!(shown[0], OPEN);
    assert!(shown[1].starts_with("› ChatGPT plan"), "{shown:#?}");
    let later = shown.iter().position(|row| row == LATER).unwrap();
    let missing: Vec<&str> = shown[later + 1..].iter().map(|row| row.trim()).collect();
    let names = ["Claude Code", "Codex", "Antigravity CLI", "Ollama"];
    assert_eq!(missing.len(), names.len(), "{shown:#?}");
    for (row, name) in missing.iter().zip(names) {
        assert!(row.starts_with(name), "{row}");
    }
}

#[test]
fn whoever_is_signed_in_stands_first() {
    let mut here = nothing();
    here.agents[0].1 = Standing::Open;
    here.agents[1].1 = Standing::Ready;
    here.saved = vec!["deepseek".into()];
    let shown = shown(&here);
    let starts = [NOW, "› Codex", "  API key", OPEN, "  Claude Code"];
    for (row, start) in shown.iter().zip(starts) {
        assert!(row.starts_with(start), "{shown:#?}");
    }
}

#[test]
fn one_word_leads_to_one_way_or_to_a_list_of_all_that_it_names() {
    let here = nothing();
    for (word, way) in [
        ("claude", Way::Agent("claude")),
        ("codex", Way::Agent("codex")),
        ("agy", Way::Agent("agy")),
        ("Antigravity", Way::Agent("agy")),
        ("chatgpt", Way::ChatGpt),
        ("ollama", Way::Ollama),
        ("api", Way::Keys),
        ("api key", Way::Keys),
        ("deepseek", Way::Key("deepseek")),
    ] {
        assert_eq!(called(&here, word), [way], "{word}");
    }
    let several = called(&here, "openai");
    assert_eq!(
        several,
        [Way::ChatGpt, Way::Key("openai"), Way::Agent("codex")]
    );
    assert!(called(&here, "clau").is_empty() && called(&here, "nobody").is_empty());
}

#[test]
fn every_provider_is_found_by_typing_its_name() {
    let here = nothing();
    for id in backends::model::providers() {
        let items = rows(&here).into_iter().map(|row| row.item).collect();
        let menu = Menu::new(items, 0).searching(id);
        let found = menu.rows(Paint::none(), 20);
        assert!(
            found.iter().any(|row| row.contains("API key")),
            "{id}: {found:?}"
        );
    }
}

#[test]
fn a_provider_is_found_by_the_names_of_its_models() {
    let all = all_providers();
    for (typed, id) in [
        ("claude", "anthropic"),
        ("chatgpt", "openai"),
        ("gpt", "openai"),
        ("gemini", "gemini"),
        ("google", "gemini"),
        ("kimi", "moonshotai"),
        ("GLM", "zai"),
        ("qwen", "alibaba"),
        ("grok", "xai"),
    ] {
        let menu = key_menu(&all, &[]).searching(typed);
        let found = menu.current().map(|at| all[at].id);
        assert_eq!(found, Some(id), "{typed}");
        let items = rows(&nothing()).into_iter().map(|row| row.item).collect();
        let first = Menu::new(items, 0).searching(typed);
        let name = providers::find(id).unwrap().name;
        let first = first.rows(Paint::none(), 20);
        assert!(
            first.iter().any(|row| row.contains(name)),
            "{typed}: {first:?}"
        );
    }
}

#[test]
fn the_name_of_a_model_leads_to_its_maker_unless_something_has_that_name_itself() {
    let here = nothing();
    assert_eq!(called(&here, "kimi"), [Way::Key("moonshotai")]);
    assert_eq!(called(&here, "claude"), [Way::Agent("claude")]);
}

#[test]
fn a_way_that_costs_nothing_is_in_view_in_a_small_window() {
    let menu = Menu::new(
        rows(&nothing()).into_iter().map(|row| row.item).collect(),
        0,
    );
    let rows = menu.rows(Paint::none(), 5);
    assert!(rows.iter().any(|row| row.contains("free")), "{rows:?}");
}

#[test]
fn popular_providers_come_first_and_the_others_by_name() {
    let all = all_providers();
    assert_eq!(all.len(), backends::model::providers().count());
    let first: Vec<&str> = all.iter().take(FIRST.len()).map(|known| known.id).collect();
    assert_eq!(first, FIRST);
    let others: Vec<String> = all[FIRST.len()..]
        .iter()
        .map(|known| known.name.to_lowercase())
        .collect();
    assert!(others.is_sorted(), "{others:?}");
}

#[test]
fn saved_keys_are_named_in_the_list() {
    let mut here = nothing();
    here.saved = vec!["deepseek".into()];
    let shown = shown(&here);
    let row = shown.iter().find(|row| row.contains("API key")).unwrap();
    assert!(row.ends_with("saved: DeepSeek"), "{row}");
}

#[test]
fn a_free_way_names_a_model_of_its_provider_and_says_who_reads_along() {
    for free in [&ROUTER, &GEMINI] {
        let (provider, _) = free.model.split_once('/').unwrap();
        assert_eq!(provider, free.provider);
        assert!(providers::find(provider).is_some());
        assert!(free.about.iter().any(|text| text.contains("private code")));
        assert!(free.rules.starts_with("https://"));
    }
}

#[test]
fn only_a_refusal_says_that_a_key_does_not_work() {
    let id = "venice/default";
    let failed = |kind| {
        let error = Error::backend("venice", kind, "its first answer will tell");
        tested(id, Err(error))
    };
    let told = |told: Result<Tested>| told.unwrap_or_else(|error| panic!("{error}"));
    assert!(matches!(told(tested(id, Ok(()))), Tested::Works(line) if line.contains("it works")));
    for kind in [
        BackendErrorKind::InvalidRequest,
        BackendErrorKind::Transport,
        BackendErrorKind::RateLimit,
    ] {
        let line = match told(failed(kind)) {
            Tested::Unknown(line) => line,
            Tested::Works(line) => panic!("{line}"),
        };
        assert!(
            line.contains("saved venice/default, not tested yet"),
            "{line}"
        );
        assert!(line.contains("its first answer will tell"), "{line}");
        assert!(!line.contains("does not work"), "{line}");
    }
    let stopped = told(tested(id, Err(Error::Cancelled)));
    assert!(matches!(stopped, Tested::Unknown(line) if line.ends_with("not tested yet")));
    for refused in [
        failed(BackendErrorKind::Auth),
        tested(id, Err(Error::Credential("rejected".into()))),
    ] {
        let error = refused.map(|_| ()).unwrap_err().to_string();
        assert!(
            error.contains("saved venice/default, but it does not work"),
            "{error}"
        );
    }
}
