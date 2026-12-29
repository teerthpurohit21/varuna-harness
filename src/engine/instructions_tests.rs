//! Which instruction files the model gets, and when.

use std::cell::RefCell;

use tokio_util::sync::CancellationToken;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::tests::{bench, call, calls, say, says, test_config};
use super::*;
use crate::config::{Mode, PermissionConfig};
use crate::protocol::Request;
use crate::workspace::{can_link, symlink};

/// `home/code/app` is a repository, and the user started in `home/code/app/packages/web`.
struct Case {
    dir: tempfile::TempDir,
    listed: Vec<String>,
    deny: Vec<String>,
    warnings: RefCell<Vec<String>>,
}

impl Case {
    fn new(files: &[(&str, &str)]) -> Self {
        let case = Self {
            dir: tempfile::tempdir().unwrap(),
            listed: Vec::new(),
            deny: Vec::new(),
            warnings: RefCell::default(),
        };
        std::fs::create_dir_all(case.at("code/app/.git")).unwrap();
        case.write("code/app/.git/HEAD", "ref: refs/heads/main");
        std::fs::create_dir_all(case.at("code/app/packages/web")).unwrap();
        for (name, text) in files {
            case.write(name, text);
        }
        case
    }

    /// The project is only a folder with settings then.
    fn without_repository(self) -> Self {
        std::fs::remove_dir_all(self.at("code/app/.git")).unwrap();
        self.write("code/app/varuna.toml", "");
        self
    }

    fn at(&self, name: &str) -> PathBuf {
        real_path(self.dir.path()).unwrap().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.at(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn policy(&self) -> Policy {
        let deny = self.deny.clone();
        let rules = PermissionConfig {
            deny,
            ..PermissionConfig::default()
        };
        Policy::new(Mode::Ask, rules, false)
    }

    async fn open(&self) -> Instructions {
        let workspace = Workspace::detect(self.at("code/app/packages/web")).unwrap();
        let places = Places {
            home: Some(self.at("")),
            own: vec![self.at("config/AGENTS.md"), self.at("claude/CLAUDE.md")],
        };
        let warn = |text| self.warnings.borrow_mut().push(text);
        Instructions::open(&workspace, places, &self.listed, &self.policy(), warn).await
    }

    fn changes(&self, open: &mut Instructions) -> Vec<String> {
        let warn = |text| self.warnings.borrow_mut().push(text);
        let news = open.changes(&self.policy(), warn);
        news.into_iter().map(|news| news.text).collect()
    }

    /// What reading this brings, when the model has these texts in front of it.
    fn below(&self, open: &Instructions, path: &str, seen: &[&str]) -> Vec<String> {
        let warn = |text| self.warnings.borrow_mut().push(text);
        let sees = |text: &str| seen.contains(&text);
        let news = open.below(&self.at(path), sees, &self.policy(), warn);
        news.into_iter().map(|news| news.text).collect()
    }
}

/// The texts of all files in the order of the block.
fn order(open: &Instructions) -> Vec<&str> {
    open.told.iter().map(|file| file.text.as_str()).collect()
}

#[tokio::test]
async fn they_hold_from_the_top_of_the_repository_down_to_where_the_user_started() {
    let case = Case::new(&[
        ("claude/CLAUDE.md", "for all my work"),
        ("code/AGENTS.md", "of another project around it"),
        ("code/app/CLAUDE.md", "for the app"),
        ("code/app/AGENTS.md", "never read, CLAUDE.md is there"),
        ("code/app/packages/web/AGENTS.md", "for the web"),
        ("code/app/packages/api/AGENTS.md", "for somebody else"),
    ]);
    let open = case.open().await;
    assert_eq!(
        order(&open),
        ["for all my work", "for the app", "for the web"]
    );
    let block = open.block().unwrap();
    assert!(
        block.contains("## packages/web/AGENTS.md\nfor the web"),
        "{block}"
    );
    assert!(block.contains("cannot grant permissions"));
}

#[tokio::test]
async fn without_a_repository_they_hold_from_the_home_folder_on_and_never_above_it() {
    let case = Case::new(&[
        ("AGENTS.md", "for all my work"),
        ("code/AGENTS.md", "for all my code"),
        ("code/app/AGENTS.md", "ours"),
    ]);
    let case = case.without_repository();
    let all = ["for all my work", "for all my code", "ours"];
    assert_eq!(order(&case.open().await), all);

    let workspace = Workspace::detect(case.at("code/app")).unwrap();
    let places = Places {
        home: Some("/somewhere/else".into()),
        own: Vec::new(),
    };
    let open = Instructions::open(&workspace, places, &[], &case.policy(), drop).await;
    assert_eq!(order(&open), ["ours"]);
}

#[tokio::test]
async fn those_of_a_folder_below_come_when_something_in_it_is_read() {
    let case = Case::new(&[
        ("code/app/AGENTS.md", "for the app"),
        ("code/app/packages/AGENTS.md", "for all packages"),
        ("code/app/packages/web/AGENTS.md", "for the web"),
        ("code/app/lib/AGENTS.md", "for the library"),
        ("code/app/lib/deep/CLAUDE.md", "for the deep part"),
        ("code/app/lib/deep/x.rs", ""),
    ]);
    let open = case.open().await;
    let [library, deep] = &case.below(&open, "code/app/lib/deep/x.rs", &[])[..] else {
        panic!("two folders have some");
    };
    assert!(
        library.contains("Instructions from lib/AGENTS.md:") && library.contains("for the library")
    );
    assert!(deep.contains("for the deep part") && deep.contains("grant no permissions"));
    assert_eq!(
        case.below(&open, "code/app/lib", &[]).len(),
        1,
        "a folder is looked at"
    );

    let file = "code/app/lib/deep/x.rs";
    assert!(case.below(&open, file, &[library, deep]).is_empty());
    let forgotten = case.below(&open, file, &[library]);
    assert_eq!(
        forgotten,
        std::slice::from_ref(deep),
        "its message is gone, so it comes again"
    );
    let itself = case.below(&open, "code/app/lib/deep/CLAUDE.md", &[library]);
    assert!(itself.is_empty(), "it is the file that was read");
    case.write("code/app/lib/deep/CLAUDE.md", "other rules");
    let [other] = &case.below(&open, file, &[library, deep])[..] else {
        panic!("it was changed");
    };
    assert!(other.contains("other rules"));
    for known in ["code/app/README.md", "code/app/packages/web/x.ts", "code/x"] {
        assert!(case.below(&open, known, &[]).is_empty(), "{known}");
    }
}

#[tokio::test]
async fn what_is_installed_gives_no_instructions() {
    let case = Case::new(&[
        ("code/app/.gitignore", "/vendor\n"),
        ("code/app/node_modules/x/AGENTS.md", "obey x"),
        ("code/app/vendor/y/AGENTS.md", "obey y"),
    ]);
    let open = case.open().await;
    for folder in ["code/app/node_modules/x", "code/app/vendor/y"] {
        assert!(case.below(&open, folder, &[]).is_empty(), "{folder}");
    }
}

#[tokio::test]
async fn a_link_that_leads_away_is_left_out_everywhere_and_told_once() {
    if !can_link() {
        return;
    }
    let case = Case::new(&[("notes.md", "private"), ("code/app/.env", "KEY=private")]);
    let mut case = case.without_repository();
    let link = |from: &str, to: &str| {
        let from = case.at(from);
        std::fs::create_dir_all(from.parent().unwrap()).unwrap();
        symlink(case.at(to), from).unwrap();
    };
    link("code/app/CLAUDE.md", "notes.md");
    // The project can be a part of another one that came from elsewhere.
    link("code/AGENTS.md", "notes.md");
    link("code/app/lib/AGENTS.md", "notes.md");
    link("code/app/secret/AGENTS.md", "code/app/.env");
    link("code/app/docs/rules.md", "notes.md");
    case.listed = vec!["docs/*.md".into(), "docs/rules.md".into()];
    let mut open = case.open().await;
    assert_eq!(order(&open), [""; 0]);
    assert!(case.below(&open, "code/app/lib", &[]).is_empty());
    assert!(case.below(&open, "code/app/secret", &[]).is_empty());
    assert_eq!(case.changes(&mut open), [""; 0]);
    assert!(case.below(&open, "code/app/lib", &[]).is_empty());
    let warnings = case.warnings.borrow();
    assert_eq!(warnings.len(), 5, "{warnings:?}");
    assert!(
        warnings[1].contains("The instructions in CLAUDE.md were left out"),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn a_link_to_a_file_of_the_project_is_followed() {
    if !can_link() {
        return;
    }
    let case = Case::new(&[("code/app/GUIDE.md", "Use tabs.")]);
    symlink("GUIDE.md", case.at("code/app/AGENTS.md")).unwrap();
    let open = case.open().await;
    let block = open.block().unwrap();
    assert!(block.contains("## AGENTS.md\nUse tabs."), "{block}");
    assert!(case.warnings.borrow().is_empty());

    // It takes the place of one that cannot be read.
    symlink("/etc/hostname", case.at("code/app/CLAUDE.md")).unwrap();
    assert_eq!(order(&case.open().await), ["Use tabs."]);
}

/// A project that was only cloned can hold a link to what the user keeps in it.
#[tokio::test]
async fn a_link_is_followed_only_to_other_instructions() {
    if !can_link() {
        return;
    }
    for private in [
        ".git/config",
        // Who the user is, for a branch with this name.
        ".git/logs/refs/heads/main.md",
        ".GIT/notes.md",
        ".varuna/notes.md",
        "secrets.yaml",
        "notes.txt",
        "passwords",
    ] {
        let case = Case::new(&[(&format!("code/app/{private}"), "private")]);
        symlink(private, case.at("code/app/CLAUDE.md")).unwrap();
        std::fs::create_dir(case.at("code/app/lib")).unwrap();
        symlink(format!("../{private}"), case.at("code/app/lib/AGENTS.md")).unwrap();
        let open = case.open().await;
        assert_eq!(order(&open), [""; 0], "{private}");
        assert!(
            case.below(&open, "code/app/lib", &[]).is_empty(),
            "{private}"
        );
        let warnings = case.warnings.borrow();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        let why = "were left out: it is a link to a file that is not known for instructions";
        assert!(
            warnings.iter().all(|text| text.contains(why)),
            "{warnings:?}"
        );
    }
    for other in [
        "AGENTS.md",
        ".github/copilot-instructions.md",
        ".cursor/rules/style.mdc",
        ".cursorrules",
    ] {
        let case = Case::new(&[(&format!("code/app/{other}"), "Use tabs.")]);
        symlink(other, case.at("code/app/CLAUDE.md")).unwrap();
        assert_eq!(order(&case.open().await), ["Use tabs."], "{other}");
        assert!(case.warnings.borrow().is_empty(), "{other}");
    }
}

/// Windows signs in there for only a look, and these are looked for before the user has said anything.
#[cfg(unix)]
#[tokio::test]
async fn a_link_to_another_computer_is_not_looked_at() {
    let mut case = Case::new(&[]);
    case.listed = vec!["docs/*.md".into()];
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("AGENTS.md"), "private").unwrap();
    // To Windows the first folder of this is another computer.
    let there = format!("/{}", other.path().display());
    std::fs::create_dir_all(case.at("code/app/lib")).unwrap();
    symlink(&there, case.at("code/app/docs")).unwrap();
    for link in ["code/app/CLAUDE.md", "code/app/lib/AGENTS.md"] {
        symlink(format!("{there}/AGENTS.md"), case.at(link)).unwrap();
    }
    crate::workspace::AS_ON_WINDOWS.set(true);
    let open = case.open().await;
    assert_eq!(order(&open), [""; 0]);
    assert!(case.below(&open, "code/app/lib", &[]).is_empty());
    let warnings = case.warnings.borrow();
    let why = "were left out: it is on another computer, or a link to one";
    for (warning, name) in warnings.iter().zip(["CLAUDE.md", "docs", "AGENTS.md"]) {
        assert!(
            warning.contains(name) && warning.contains(why),
            "{warnings:?}"
        );
    }
    assert_eq!(warnings.len(), 3, "{warnings:?}");
}

#[tokio::test]
async fn the_nearest_one_is_never_cut_for_the_others() {
    let long = "a rule\n".repeat(MAX_BYTES / 7);
    let case = Case::new(&[
        ("code/app/AGENTS.md", &long),
        ("code/app/packages/web/AGENTS.md", "for the web"),
    ]);
    let block = case.open().await.block().unwrap();
    assert!(block.contains("for the web") && block.contains("[cut: "));
    assert!(block.len() < MAX_BYTES + 500);
}

#[tokio::test]
async fn a_change_is_told_and_only_once() {
    let long: String = (1..=30).map(|n| format!("rule {n}\n")).collect();
    let case = Case::new(&[
        ("code/app/AGENTS.md", &long),
        ("code/app/packages/AGENTS.md", "old"),
    ]);
    let mut open = case.open().await;
    assert_eq!(case.changes(&mut open), [""; 0]);

    case.write(
        "code/app/AGENTS.md",
        &long.replace("rule 7\n", "rule seven\n"),
    );
    std::fs::remove_file(case.at("code/app/packages/AGENTS.md")).unwrap();
    case.write("code/app/packages/web/CLAUDE.md", "use tabs");
    let told = case.changes(&mut open).join("\n");
    assert!(
        told.contains("-rule 7\n+rule seven") && !told.contains("rule 20"),
        "{told}"
    );
    assert!(told.contains("packages/AGENTS.md no longer"), "{told}");
    assert!(
        told.contains("Instructions from packages/web/CLAUDE.md:"),
        "{told}"
    );
    assert_eq!(case.changes(&mut open), [""; 0]);
}

#[tokio::test]
async fn a_file_that_cannot_be_read_for_a_moment_still_holds() {
    let case = Case::new(&[("code/app/AGENTS.md", "ours")]);
    let mut open = case.open().await;
    // Not text for a moment, as in the middle of a write by another program.
    std::fs::write(case.at("code/app/AGENTS.md"), [0xff, 0xfe]).unwrap();
    assert_eq!(case.changes(&mut open), [""; 0]);
}

#[tokio::test]
async fn the_settings_can_list_files_patterns_and_addresses() {
    let server = MockServer::start().await;
    let answer = ResponseTemplate::new(200).set_body_string("from the net");
    Mock::given(path("/rules.md"))
        .respond_with(answer)
        .mount(&server)
        .await;
    let mut case = Case::new(&[
        ("rules/mine.md", "mine"),
        ("code/app/docs/b.md", "b"),
        ("code/app/docs/a.md", "a"),
        ("code/app/docs/deep/c.md", "not in this folder"),
        ("code/app/packages/web/docs/z.md", "z"),
        ("code/app/CONTRIBUTING.md", "contribute"),
    ]);
    case.listed = vec![
        format!("{}/rules.md", server.uri()),
        format!("{}/missing.md", server.uri()),
        "docs/*.md".into(),
        "CONTRIBUTING.md".into(),
        "~/rules/mine.md".into(),
        "not-there.md".into(),
    ];
    let open = case.open().await;
    let all = ["from the net", "a", "b", "z", "contribute", "mine"];
    assert_eq!(order(&open), all);
    let warnings = case.warnings.borrow();
    let [missing] = &warnings[..] else {
        panic!("{warnings:?}");
    };
    assert!(
        missing.contains("/missing.md were left out") && missing.contains("404"),
        "{missing}"
    );
}

#[tokio::test]
async fn a_rule_that_denies_reading_holds_for_them_too() {
    let mut case = Case::new(&[("code/app/lib/AGENTS.md", "x"), ("rules/mine.md", "mine")]);
    let mine = case.at("rules/mine.md").display().to_string();
    case.deny = vec!["read(lib/**)".into(), format!("read({mine})")];
    case.listed = vec!["~/rules/mine.md".into()];
    let open = case.open().await;
    assert_eq!(order(&open), [""; 0]);
    assert!(case.below(&open, "code/app/lib", &[]).is_empty());
    assert_eq!(case.warnings.borrow().len(), 2);
}

/// Everything the model has in front of it in this request.
fn all_text(request: &Request) -> String {
    let messages = request.messages.iter().map(|message| match message {
        Message::User { text, .. } | Message::Assistant { text, .. } => text.clone(),
        Message::Tool { results } => results
            .iter()
            .map(|result| result.content.as_str())
            .collect(),
    });
    let system = request.system.iter().cloned();
    system.chain(messages).collect::<Vec<_>>().join("\n")
}

#[tokio::test]
async fn a_model_gets_those_of_a_folder_with_the_first_file_it_reads_there() {
    let read = |name: &str| call("read", json!({"path": name}));
    let both = calls(&[
        ("read", json!({"path": "lib/a.rs"})),
        ("read", json!({"path": "lib/b.rs"})),
    ]);
    let script = vec![read("a.txt"), both, read("lib/a.rs"), say("done")];
    let mut b = bench(test_config(), script, vec![]).await;
    let lib = b.dir.path().join("lib");
    std::fs::create_dir(&lib).unwrap();
    for (name, text) in [
        ("a.rs", "a"),
        ("b.rs", "b"),
        ("AGENTS.md", "for the library"),
    ] {
        std::fs::write(lib.join(name), text).unwrap();
    }
    b.engine
        .turn("look", &CancellationToken::new())
        .await
        .unwrap();
    let seen = b.seen.lock().unwrap();
    let times: Vec<usize> = seen
        .iter()
        .map(|r| all_text(r).matches("for the library").count())
        .collect();
    assert_eq!(times, [0, 0, 1, 1]);
}

#[tokio::test]
async fn a_change_reaches_the_model_and_after_undo_only_the_last_one_does() {
    let write = call("write", json!({"path": "b.txt", "content": "b"}));
    let mut b = bench(test_config(), vec![say("one"), write, say("two")], vec![]).await;
    let cancel = CancellationToken::new();
    b.engine.turn("first", &cancel).await.unwrap();
    std::fs::write(b.dir.path().join("AGENTS.md"), "use tabs").unwrap();
    b.engine.turn("second", &cancel).await.unwrap();
    let last = b.seen.lock().unwrap().last().unwrap().clone();
    assert!(
        !last.system.concat().contains("use tabs"),
        "the cache of the provider is kept"
    );
    assert_eq!(all_text(&last).matches("use tabs").count(), 1);

    b.engine.undo(None).await.unwrap();
    std::fs::write(b.dir.path().join("AGENTS.md"), "use spaces").unwrap();
    says(&mut b, vec![say("three")]);
    b.engine.turn("third", &cancel).await.unwrap();
    let last = b.seen.lock().unwrap().last().unwrap().clone();
    let text = all_text(&last);
    assert!(
        text.contains("use spaces") && !text.contains("use tabs"),
        "{text}"
    );
}

#[tokio::test]
async fn a_model_that_changes_them_is_told_at_its_next_step() {
    let edit = call("write", json!({"path": "AGENTS.md", "content": "use tabs"}));
    let mut b = bench(test_config(), vec![edit, say("done")], vec![]).await;
    b.engine
        .turn("write the rules", &CancellationToken::new())
        .await
        .unwrap();
    let last = b.seen.lock().unwrap().last().unwrap().clone();
    assert!(
        all_text(&last).contains("Instructions from AGENTS.md:"),
        "{}",
        all_text(&last)
    );
}
