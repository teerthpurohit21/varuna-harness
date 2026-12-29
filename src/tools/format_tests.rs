//! Formatting after an edit. Scripts in the project stand in for the formatters.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::json;

use super::edit::{Edit, Write};
use super::read::Read;
use super::{Format, Tool, ToolCtx, ToolOutput, test_ctx};
use crate::config::FormatConfig;
use crate::{Error, Result};

/// Takes a text, and makes one space of many. It notes where and how it was called.
const TIDY: &str = r#"echo "$PWD $*" >> "$0.log"
text=$(cat; echo .)
case "$text" in *BROKEN*) echo "line 1: that is BROKEN" >&2; exit 2;; esac
printf %s "${text%.}" | tr -s ' '
"#;
const NAMES_PRETTIER: &str = r#"{"devDependencies": {"prettier": "3"}}"#;

struct Project {
    dir: tempfile::TempDir,
    ctx: ToolCtx,
}

impl Project {
    fn new(settings: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(dir.path());
        ctx.format = Format::new(&config(settings), true).unwrap();
        Self { dir, ctx }
    }

    /// One that names prettier and has it.
    fn with_prettier(settings: &str) -> Self {
        let project = Self::new(settings);
        project.put("package.json", NAMES_PRETTIER);
        project.program("prettier", TIDY);
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.ctx.workspace.root().join(name)
    }

    fn put(&self, name: &str, text: &str) {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Written by a child, so that no other child that starts now holds the file open.
    fn program(&self, name: &str, script: &str) -> PathBuf {
        let path = self.path("node_modules/.bin").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let write = r#"printf '%s\n' "$1" > "$2" && chmod 755 "$2""#;
        let mut child = Command::new("sh");
        child.args(["-c", write, "sh"]);
        let status = child
            .arg(format!("#!/bin/sh\n{script}"))
            .arg(&path)
            .status();
        assert!(status.unwrap().success());
        path
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    /// How a stand-in was called.
    fn calls(&self, program: &str) -> Vec<String> {
        let log = self.path(&format!("node_modules/.bin/{program}.log"));
        let log = std::fs::read_to_string(log).unwrap_or_default();
        log.lines().map(String::from).collect()
    }

    async fn write(&self, name: &str, text: &str) -> Result<ToolOutput> {
        Write
            .run(json!({"path": name, "content": text}), &self.ctx)
            .await
    }

    async fn edit(&self, name: &str, old: &str, new: &str) -> Result<ToolOutput> {
        Edit.run(json!({"path": name, "old": old, "new": new}), &self.ctx)
            .await
    }

    async fn read(&self, name: &str) {
        Read.run(json!({"path": name}), &self.ctx).await.unwrap();
    }
}

fn config(settings: &str) -> FormatConfig {
    toml::from_str(settings).unwrap()
}

#[tokio::test]
async fn a_new_file_is_written_as_the_formatter_of_the_project_has_it() {
    let project = Project::with_prettier("");
    let made = project
        .write("src/a.ts", "let a  =  1;\nlet b = 2;\n")
        .await;
    let made = made.unwrap();
    assert_eq!(project.text("src/a.ts"), "let a = 1;\nlet b = 2;\n");
    let diff = made.diff.unwrap();
    assert!(diff.contains("+let a = 1;"), "{diff}");
    assert!(!diff.contains("a  =  1"), "{diff}");
    // The model knows only its own words, and its next edit has to match the new ones.
    assert!(made.content.contains("prettier"), "{}", made.content);
    assert!(made.content.contains("+let a = 1;"), "{}", made.content);
    project.edit("src/a.ts", "a = 1", "a = 3").await.unwrap();
    assert_eq!(project.text("src/a.ts"), "let a = 3;\nlet b = 2;\n");
}

#[tokio::test]
async fn nothing_is_said_when_the_text_was_formatted_already() {
    let project = Project::with_prettier("");
    let made = project.write("a.ts", "let a = 1;\n").await.unwrap();
    assert_eq!(made.content, "Created a.ts (11 bytes).");
}

#[tokio::test]
async fn a_file_that_was_not_formatted_before_changes_only_where_the_edit_is() {
    let project = Project::with_prettier("");
    project.put("a.ts", "let a  =  1;\nlet b = 2;\n");
    project.read("a.ts").await;
    let edited = project.edit("a.ts", "b = 2", "b  = 3").await.unwrap();
    assert_eq!(project.text("a.ts"), "let a  =  1;\nlet b  = 3;\n");
    assert_eq!(edited.content, "Edited a.ts (1 replacement(s)).");
}

#[tokio::test]
async fn a_formatted_file_stays_formatted() {
    let project = Project::with_prettier("");
    project.put("a.ts", "let a = 1;\nlet b = 2;\n");
    project.read("a.ts").await;
    let edited = project.edit("a.ts", "b = 2", "b  = 3").await.unwrap();
    assert_eq!(project.text("a.ts"), "let a = 1;\nlet b = 3;\n");
    assert!(edited.content.contains("+let b = 3;"), "{}", edited.content);
    let whole = project.write("a.ts", "let  c = 4;\n").await.unwrap();
    assert_eq!(project.text("a.ts"), "let c = 4;\n");
    assert_eq!(whole.data["changed"], true);
}

#[tokio::test]
async fn an_edit_that_breaks_a_file_for_a_moment_does_not_end_the_formatting() {
    for is_new in [true, false] {
        let project = Project::with_prettier("");
        let broken = match is_new {
            true => project.write("a.ts", "let a  = BROKEN;\n").await,
            false => {
                project.put("a.ts", "let a = 1;\n");
                project.read("a.ts").await;
                project.edit("a.ts", " = 1", "  = BROKEN").await
            }
        };
        let said = broken.unwrap().content;
        assert!(said.contains("Not formatted. prettier"), "{said}");
        assert!(said.contains("line 1: that is BROKEN"), "{said}");
        assert_eq!(project.text("a.ts"), "let a  = BROKEN;\n");
        project.edit("a.ts", "BROKEN", "2").await.unwrap();
        assert_eq!(project.text("a.ts"), "let a = 2;\n", "new: {is_new}");
    }
}

#[tokio::test]
async fn a_change_that_the_formatter_takes_back_is_no_change() {
    let project = Project::with_prettier("");
    project.put("a.ts", "let a = 1;\n");
    project.read("a.ts").await;
    let edited = project.edit("a.ts", "a = 1", "a  = 1").await.unwrap();
    assert_eq!(project.text("a.ts"), "let a = 1;\n");
    assert!(edited.diff.is_none());
    assert!(
        edited.content.contains("as it was before"),
        "{}",
        edited.content
    );
    let whole = project.write("a.ts", "let a =  1;\n").await.unwrap();
    assert!(whole.diff.is_none());
    assert_eq!(whole.data["changed"], false);
}

#[tokio::test]
async fn the_mark_and_the_line_ends_of_a_file_stay() {
    let project = Project::with_prettier("");
    // Such a formatter drops both.
    let script = format!(
        "{} | tr -d '\\r' | sed '1s/^\\xef\\xbb\\xbf//'",
        TIDY.trim_end()
    );
    project.program("prettier", &script);
    project.put("a.ts", "\u{feff}let a = 1;\r\nlet b = 2;\r\n");
    project.read("a.ts").await;
    project.edit("a.ts", "b = 2", "b  = 3").await.unwrap();
    assert_eq!(project.text("a.ts"), "\u{feff}let a = 1;\r\nlet b = 3;\r\n");
    // Nobody can say which kind is meant here.
    project.put("mixed.ts", "let a = 1;\r\nlet b = 2;\n");
    project.read("mixed.ts").await;
    project.edit("mixed.ts", "b = 2", "b  = 3").await.unwrap();
    assert_eq!(project.text("mixed.ts"), "let a = 1;\r\nlet b  = 3;\n");
}

#[tokio::test]
async fn a_new_file_gets_the_line_ends_that_the_formatter_wants() {
    let project = Project::with_prettier("");
    project.program("prettier", r#"sed 's/$/\r/'"#);
    project.write("a.ts", "one\ntwo\n").await.unwrap();
    assert_eq!(project.text("a.ts"), "one\r\ntwo\r\n");
}

#[tokio::test]
async fn no_program_of_the_project_runs_without_trust_or_when_it_is_switched_off() {
    let off = [
        Format::new(&config(""), false).unwrap(),
        Format::new(&config("after_edit = false"), true).unwrap(),
        Format::new(&config("programs.prettier.disabled = true"), true).unwrap(),
        Format::default(),
    ];
    for format in off {
        let mut project = Project::with_prettier("");
        project.ctx.format = format;
        project.write("a.ts", "let a  = 1;\n").await.unwrap();
        assert_eq!(project.text("a.ts"), "let a  = 1;\n");
        assert!(project.calls("prettier").is_empty());
    }
}

#[tokio::test]
async fn an_own_command_does_not_run_without_trust_either() {
    let project = Project::new("");
    let program = project.program("own", r#"echo formatted > "$1""#);
    let command = json!([program, "$FILE"]);
    let settings = config(&format!(
        "programs.own = {{ command = {command}, extensions = ['.md'] }}"
    ));
    for (trusted, expected) in [(false, "mine\n"), (true, "formatted\n")] {
        let mut ctx = project.ctx.clone();
        ctx.format = Format::new(&settings, trusted).unwrap();
        let name = format!("{trusted}.md");
        let args = json!({"path": name, "content": "mine\n"});
        Write.run(args, &ctx).await.unwrap();
        assert_eq!(project.text(&name), expected);
    }
}

#[tokio::test]
async fn a_formatter_that_the_project_does_not_name_leaves_its_files_alone() {
    let project = Project::with_prettier("");
    for manifest in ["{}", "not json", r#"{"scripts": {"prettier": "prettier"}}"#] {
        project.put("package.json", manifest);
        let name = format!("{}.ts", manifest.len());
        project.write(&name, "let a  = 1;\n").await.unwrap();
        assert!(project.calls("prettier").is_empty(), "{manifest}");
    }
    // Naming it in the settings says it too.
    let mut ctx = project.ctx.clone();
    ctx.format = Format::new(&config("[programs.prettier]"), true).unwrap();
    let args = json!({"path": "named.ts", "content": "let a  = 1;\n"});
    Write.run(args, &ctx).await.unwrap();
    assert_eq!(project.text("named.ts"), "let a = 1;\n");
}

#[tokio::test]
async fn a_formatter_that_only_may_be_used_needs_a_formatted_file() {
    let project = Project::new("");
    project.program("shfmt", TIDY);
    project.write("new.sh", "echo  a\n").await.unwrap();
    assert_eq!(project.text("new.sh"), "echo  a\n");
    project.put("old.sh", "echo a\n");
    project.read("old.sh").await;
    project.edit("old.sh", "echo a", "echo  b").await.unwrap();
    assert_eq!(project.text("old.sh"), "echo b\n");
    project.put(".editorconfig", "root = true\n");
    project.write("named.sh", "echo  a\n").await.unwrap();
    assert_eq!(project.text("named.sh"), "echo a\n");
}

#[tokio::test]
async fn a_formatter_that_does_not_know_a_file_never_empties_it() {
    let project = Project::with_prettier("");
    let gives_back = "cat; echo 'not such a file' >&2; exit 1";
    for script in ["cat > /dev/null", "cat > /dev/null; echo", gives_back] {
        project.program("prettier", script);
        let name = format!("{}.toml", script.len());
        let made = project.write(&name, "a  = 1\n").await.unwrap();
        assert_eq!(project.text(&name), "a  = 1\n");
        assert!(!made.content.contains("ormatted"), "{}", made.content);
    }
}

#[tokio::test]
async fn the_next_one_formats_what_the_first_one_cannot() {
    let project = Project::with_prettier("");
    project.program("prettier", "cat > /dev/null; exit 1");
    project.put("biome.json", "{}");
    project.program("biome", TIDY);
    let made = project.write("a.ts", "let a  = 1;\n").await.unwrap();
    assert_eq!(project.text("a.ts"), "let a = 1;\n");
    assert!(!made.content.contains("Not formatted"), "{}", made.content);
    assert!(made.content.contains("biome"), "{}", made.content);
}

#[tokio::test]
async fn a_command_of_the_user_works_on_the_file_itself() {
    let project = Project::with_prettier("");
    let script = r#"echo "$1 $WISH" > seen; tr -s ' ' < "$1" > "$1.new" && mv "$1.new" "$1""#;
    let program = project.program("own", script);
    let settings = format!(
        "[programs.own]\ncommand = {}\nextensions = ['ts']\nenvironment = {{ WISH = 'calm' }}",
        json!([program, "$FILE"])
    );
    let mut ctx = project.ctx.clone();
    ctx.format = Format::new(&config(&settings), true).unwrap();
    let args = json!({"path": "src/a.ts", "content": "let a  = 1;\n"});
    let made = Write.run(args, &ctx).await.unwrap();
    assert_eq!(project.text("src/a.ts"), "let a = 1;\n");
    assert!(
        made.content.contains("own then formatted it"),
        "{}",
        made.content
    );
    assert!(made.diff.unwrap().contains("+let a = 1;"));
    let path = project.path("src/a.ts");
    assert_eq!(project.text("seen"), format!("{} calm\n", path.display()));
    // It comes before the ones that Varuna knows.
    assert!(project.calls("prettier").is_empty());
    let args = json!({"path": "src/a.ts", "old": "a = 1", "new": "a = 2"});
    Edit.run(args, &ctx).await.unwrap();
    assert_eq!(project.text("src/a.ts"), "let a = 2;\n");
}

#[tokio::test]
async fn a_command_that_stops_halfway_leaves_the_text_of_the_model() {
    let project = Project::new("");
    let full = r#": > "$1"; echo no room >&2; exit 3"#;
    for script in [full, r#"rm "$1""#, r#"printf '\377' > "$1""#] {
        let program = project.program("own", script);
        let settings = format!(
            "[programs.own]\ncommand = {}\nextensions = ['.md']",
            json!([program, "$FILE"])
        );
        let mut ctx = project.ctx.clone();
        ctx.format = Format::new(&config(&settings), true).unwrap();
        let name = format!("{}.md", script.len());
        let args = json!({"path": name, "content": "mine\n"});
        let made = Write.run(args, &ctx).await.unwrap();
        assert_eq!(project.text(&name), "mine\n", "{script}");
        assert!(
            made.content.contains("Not formatted. own"),
            "{}",
            made.content
        );
        assert_eq!(made.content.contains("no room"), script == full);
        // The file is as the model knows it.
        let args = json!({"path": name, "old": "mine", "new": "yours"});
        Edit.run(args, &ctx).await.unwrap();
    }
}

#[test]
fn a_setting_without_what_it_needs_is_an_error_that_names_it() {
    let wrong = [
        ("[programs.odd]", "`format.programs.odd` needs a `command`"),
        (
            "[programs.odd]\ncommand = ['odd']",
            "`format.programs.odd` needs the `extensions`",
        ),
        (
            "[programs.odd]\ncommand = []",
            "`format.programs.odd` needs a program",
        ),
        (
            "[programs.prettier]\ncommand = ['']",
            "`format.programs.prettier` needs a program",
        ),
    ];
    for (settings, expected) in wrong {
        let error = Format::new(&config(settings), true).err().unwrap();
        assert!(error.to_string().contains(expected), "{error}");
    }
    for right in [
        "[programs.odd]\ndisabled = true",
        "[programs.shfmt]",
        "[programs.shfmt]\ncommand = ['shfmt', '-w', '$FILE']",
    ] {
        assert!(Format::new(&config(right), true).is_ok(), "{right}");
    }
}

#[tokio::test]
async fn other_endings_can_be_set_for_a_known_formatter() {
    let project = Project::with_prettier("programs.prettier.extensions = ['.page']");
    project.write("a.page", "a  b\n").await.unwrap();
    project.write("a.ts", "a  b\n").await.unwrap();
    assert_eq!(project.text("a.page"), "a b\n");
    assert_eq!(project.text("a.ts"), "a  b\n");
}

#[tokio::test]
async fn what_the_user_saves_while_it_is_formatted_is_not_overwritten() {
    for exists in [true, false] {
        let project = Project::with_prettier("");
        let script = format!("echo theirs > \"$3\"\n{TIDY}");
        project.program("prettier", &script);
        if exists {
            project.put("a.ts", "let a = 1;\n");
            project.read("a.ts").await;
        }
        let error = match exists {
            true => project.edit("a.ts", "1", "2").await,
            false => project.write("a.ts", "let a = 1;\n").await,
        };
        let error = error.unwrap_err().to_string();
        assert!(error.contains("a.ts"), "{error}");
        assert_eq!(project.text("a.ts"), "theirs\n", "was there: {exists}");
    }
}

#[tokio::test]
async fn a_cancelled_call_does_not_wait_and_writes_nothing() {
    let project = Project::with_prettier("");
    project.program("prettier", "echo x >> \"$0.log\"; sleep 60");
    let cancel = project.ctx.cancel.clone();
    let started = project.path("node_modules/.bin/prettier.log");
    let stop = async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.cancel();
    };
    let (made, ()) = tokio::join!(project.write("a.ts", "let a = 1;\n"), stop);
    assert!(matches!(made, Err(Error::Cancelled)));
    assert!(!project.path("a.ts").exists());
}

#[tokio::test]
async fn rustfmt_is_told_the_edition_and_runs_beside_the_file() {
    let own = "[package]\nname = 'a'\nedition = '2021'\n";
    let shared = "[package]\nname = 'a'\nedition.workspace = true\n";
    let none = "[package]\nname = 'a'\n";
    for (manifest, expected) in [(own, Some("2021")), (shared, Some("2024")), (none, None)] {
        let project = Project::new("");
        project.program("rustfmt", TIDY);
        project.put("Cargo.toml", "[workspace.package]\nedition = '2024'\n");
        project.put("one/Cargo.toml", manifest);
        project.put("one/src/old.rs", "");
        project.write("one/src/a.rs", "fn  a() {}\n").await.unwrap();
        assert_eq!(project.text("one/src/a.rs"), "fn a() {}\n");
        let calls = project.calls("rustfmt");
        let dir = project.path("one/src");
        let edition = expected.map_or_else(String::new, |year| format!(" --edition {year}"));
        assert_eq!(calls, [format!("{} --quiet{edition}", dir.display())]);
    }
}

#[tokio::test]
async fn a_formatter_runs_where_the_project_names_it() {
    let project = Project::with_prettier("");
    project.put("packages/one/package.json", "{}");
    let name = "packages/one/src/a.ts";
    project.write(name, "let a = 1;\n").await.unwrap();
    let root = project.ctx.workspace.root().display();
    let calls = project.calls("prettier");
    assert!(calls[0].starts_with(&format!("{root} ")), "{calls:?}");
    assert!(calls[0].ends_with(&format!("{root}/{name}")), "{calls:?}");
}

#[tokio::test]
async fn a_copy_of_a_project_uses_the_programs_of_the_project() {
    let mut project = Project::with_prettier("");
    let copy = tempfile::tempdir().unwrap();
    std::fs::write(copy.path().join("package.json"), NAMES_PRETTIER).unwrap();
    project.ctx.workspace = project.ctx.workspace.copied_to(copy.path()).unwrap();
    project.write("a.ts", "let a  = 1;\n").await.unwrap();
    assert_eq!(project.text("a.ts"), "let a = 1;\n");
    assert!(!project.dir.path().join("a.ts").exists());
}

#[tokio::test]
async fn the_other_air_is_never_started_with_a_file() {
    for (says, expected) in [
        ("Air: An R language server and formatter", "a b\n"),
        ("Usage of air: live reload for Go", "a  b\n"),
    ] {
        let project = Project::new("");
        project.put("air.toml", "");
        let script = format!("[ \"$1\" = --help ] && {{ echo '{says}'; exit; }}\n{TIDY}");
        project.program("air", &script);
        project.write("a.R", "a  b\n").await.unwrap();
        assert_eq!(project.text("a.R"), expected);
        assert_eq!(project.calls("air").is_empty(), says.contains("Go"));
    }
}

#[tokio::test]
async fn many_changes_are_not_repeated_to_the_model() {
    let project = Project::with_prettier("");
    let made = project.write("a.ts", &"let a  = 1;\n".repeat(2000)).await;
    let said = made.unwrap().content;
    assert!(said.len() < 200, "{said}");
    assert!(said.contains("Read it again"), "{said}");
}

#[tokio::test]
async fn an_empty_file_counts_as_a_new_one() {
    let project = Project::new("");
    project.program("shfmt", TIDY);
    project.put("a.sh", "\n");
    project.read("a.sh").await;
    project.write("a.sh", "echo  a\n").await.unwrap();
    assert_eq!(project.text("a.sh"), "echo  a\n");
}

#[test]
fn what_a_formatter_gets_in_its_environment_is_not_shown() {
    let config = config("programs.own = { environment = { WISH = 'calm-words' } }");
    let shown = format!("{config:?} {}", toml::to_string(&config).unwrap());
    assert!(
        shown.contains("WISH") && !shown.contains("calm-words"),
        "{shown}"
    );
}
