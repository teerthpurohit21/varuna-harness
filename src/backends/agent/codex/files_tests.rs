use super::*;
use crate::backends::agent::{deny, tests::task};
use crate::protocol::DelegateAccess;

fn put(root: &Path, files: &[&str]) {
    for file in files {
        let file = root.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "made up").unwrap();
    }
}

fn made_up_home() -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let path = real(home.path());
    (home, path)
}

/// The `filesystem` that codex gets for a task in `project`, and what the user hears about the rest.
async fn files(home: &Path, project: &Path, deny: &[&str]) -> (Value, Option<String>) {
    let (files, found) = look(home, project, deny).await;
    (files, found.left_open)
}

async fn look(home: &Path, project: &Path, deny: &[&str]) -> (Value, Files) {
    std::fs::create_dir_all(project).unwrap();
    let user = Home {
        user: Some(home.to_owned()),
        codex: None,
    };
    let task = Delegation {
        deny: deny.iter().map(|rule| (*rule).into()).collect(),
        ..task(project, DelegateAccess::ReadOnly)
    };
    let found = Files::of(user, home.join("codex"), &task).await;
    let mut files = deny::codex_files(&task.deny, project, false);
    found.add_to(&mut files);
    (files, found)
}

fn names(files: &Value, home: &Path, may: &str) -> Vec<String> {
    let files = files.as_object().unwrap().iter();
    let names = files.filter(|(_, is)| **is == may);
    let home = home.display().to_string();
    let names = names.map(|(name, _)| name.replace(&home, "~"));
    let mut names: Vec<_> = names.filter(|name| name != ":slash_tmp").collect();
    names.sort();
    names
}

/// Whether a command could read it.
fn is_open(files: &Value, home: &Path, file: &str) -> bool {
    let file = format!("~/{file}");
    let open = names(files, home, "read");
    open.iter().any(|name| Path::new(&file).starts_with(name))
}

fn git(dir: &Path, args: &[&str]) {
    let run = std::process::Command::new("git")
        .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
}

/// Nobody may read it while this lives. `None` for root, who may read everything.
#[cfg(target_os = "linux")]
fn lock(folder: &Path) -> Option<impl Drop + use<>> {
    use std::os::unix::fs::PermissionsExt;

    struct Locked(PathBuf);
    impl Drop for Locked {
        fn drop(&mut self) {
            let mode = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(&self.0, mode).unwrap();
        }
    }
    std::fs::create_dir_all(folder).unwrap();
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000)).unwrap();
    let locked = Locked(folder.to_owned());
    std::fs::read_dir(folder).is_err().then_some(locked)
}

#[tokio::test]
async fn what_is_private_is_neither_open_nor_named() {
    let (_kept, home) = made_up_home();
    let private = [
        "notes.txt",
        ".ssh/id_ed25519",
        ".aws/credentials",
        "work/zebra/src/main.rs",
        "work/zebra/.env",
    ];
    put(&home, &private);
    let (files, left_open) = files(&home, &home.join("work/project"), &[]).await;
    for file in private {
        assert!(!is_open(&files, &home, file), "{file}");
    }
    let all = files.to_string();
    assert!(!all.contains("zebra") && !all.contains("notes"), "{all}");
    assert!(is_open(&files, &home, ".cargo/registry/src/x/lib.rs"));
    assert_eq!(files[PROJECT]["**/.env"], "deny");
    assert_eq!(left_open, None);
}

/// Where the tools themselves keep a password or a token.
const LOGINS: [&str; 50] = [
    ".anaconda/token",
    ".asdf/installs/nodejs/22/etc/npmrc",
    ".asdf/installs/python/3.13/pip.conf",
    ".asdf/installs/rust/1.90/credentials.toml",
    ".bundle/config",
    ".cabal/config",
    ".cache/huggingface/token",
    ".cargo/config.toml",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".codex/auth.json",
    ".codex/config.toml",
    ".composer/auth.json",
    ".conan2/credentials.json",
    ".conda/environments.txt",
    ".config/composer/auth.json",
    ".config/gh/hosts.yml",
    ".config/pip/pip.conf",
    ".config/pypoetry/auth.toml",
    ".config/varuna/config.toml",
    ".docker/config.json",
    ".gem/credentials",
    ".gradle/gradle.properties",
    ".gradle/init.d/login.gradle",
    ".hex/hex.config",
    ".ivy2/.credentials",
    ".local/share/keyrings/login.keyring",
    ".local/share/mise/installs/maven/3.9/conf/settings.xml",
    ".local/share/mise/installs/node/22/etc/npmrc",
    ".local/share/pnpm/nodejs/22/etc/npmrc",
    ".local/share/uv/credentials/a",
    ".local/share/varuna/sessions.json",
    ".m2/settings-security.xml",
    ".m2/settings.xml",
    ".netrc",
    ".npmrc",
    ".nuget/NuGet/NuGet.Config",
    ".nvm/versions/node/v22/etc/npmrc",
    ".pub-cache/credentials.json",
    ".pyenv/versions/3.13/pip.conf",
    ".pypirc",
    ".sbt/.credentials",
    ".sbt/1.0/credentials.sbt",
    ".sdkman/candidates/maven/3.9/conf/settings.xml",
    ".stack/config.yaml",
    ".volta/tools/image/node/22/etc/npmrc",
    ".yarnrc.yml",
    "miniconda3/.condarc",
    "miniconda3/conda-meta/state",
    "miniconda3/pkgs/urls.txt",
];

#[tokio::test]
async fn a_login_beside_a_tool_stays_closed() {
    let (_kept, home) = made_up_home();
    let tools = [
        ".asdf/installs/nodejs/22/bin/node",
        ".local/share/mise/installs/maven/3.9/lib/maven.jar",
        ".nvm/versions/node/v22/lib/node_modules/npm/index.js",
        ".pyenv/versions/3.13/bin/python",
        ".sdkman/candidates/java/21/conf/security/java.security",
        ".virtualenvs/one/pyvenv.cfg",
        "miniconda3/envs/one/bin/python",
    ];
    put(&home, &LOGINS);
    put(&home, &tools);
    let (files, _) = files(&home, &home.join("project"), &[]).await;
    for login in LOGINS {
        assert!(!is_open(&files, &home, login), "{login}");
    }
    for tool in tools {
        assert!(is_open(&files, &home, tool), "{tool}");
    }
    // And one beside each, whatever the next tool calls it.
    let open = names(&files, &home, "read");
    let ours: Vec<_> = open
        .iter()
        .filter_map(|name| name.strip_prefix("~/"))
        .collect();
    assert!(ours.len() > 150, "{ours:?}");
    for name in ours {
        let beside = Path::new(name).with_file_name("credentials");
        let beside = beside.to_str().unwrap();
        assert!(!is_open(&files, &home, beside), "{beside}");
    }
    // What is changed there runs later as the user.
    assert!(names(&files, &home, "write").is_empty());
}

/// On a disk from Windows every file may be run.
#[cfg(unix)]
#[tokio::test]
async fn a_program_without_a_folder_of_its_own_is_open() {
    use std::os::unix::fs::PermissionsExt;

    let (_kept, home) = made_up_home();
    let version = ".local/share/mise/installs/just/1.40";
    let made = ["just", "README", "login.toml", ".npmrc"].map(|name| format!("{version}/{name}"));
    put(&home, &made.each_ref().map(String::as_str));
    for name in ["just", "login.toml", ".npmrc"] {
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(home.join(version).join(name), mode).unwrap();
    }
    let (files, _) = files(&home, &home.join("project"), &[]).await;
    let open = names(&files, &home, "read");
    let open: Vec<_> = open.iter().filter(|name| name.contains("just")).collect();
    assert_eq!(open, [&format!("~/{version}/just")]);
}

#[tokio::test]
async fn a_tool_folder_that_the_user_closed_is_not_opened() {
    let (_kept, home) = made_up_home();
    // The other one is not there yet.
    put(&home, &[".cargo/bin/x"]);
    let cargo = format!("read({}/**)", slashed(&home.join(".cargo")));
    let npm = format!("read({})", slashed(&home.join(".npm")));
    let (files, _) = files(&home, &home.join("project"), &[&cargo, &npm]).await;
    assert!(!is_open(&files, &home, ".cargo/bin/x"));
    assert!(!is_open(&files, &home, ".npm/_cacache/x"));
    assert!(is_open(&files, &home, ".rustup/toolchains/x"));
}

#[tokio::test]
async fn codex_sees_its_own_program_wherever_it_is() {
    let (_kept, home) = made_up_home();
    let package = "odd/lib/node_modules/@openai/codex/bin/codex.js";
    put(&home, &[package, "Downloads/codex"]);
    let user = || Home {
        user: Some(home.clone()),
        codex: Some(home.join("elsewhere")),
    };
    let task = task(&home.join("project"), DelegateAccess::ReadOnly);
    std::fs::create_dir(home.join("project")).unwrap();
    for (program, expected) in [
        (package, "~/odd/lib/node_modules/@openai"),
        // Not the folder: who knows what else is in it.
        ("Downloads/codex", "~/Downloads/codex"),
    ] {
        let found = Files::of(user(), home.join(program), &task).await;
        let mut files = json!({PROJECT: {}});
        found.add_to(&mut files);
        let open = names(&files, &home, "read");
        assert!(open.contains(&expected.into()), "{open:?}");
        assert!(open.contains(&"~/elsewhere/skills".into()), "{open:?}");
        assert!(!is_open(&files, &home, "elsewhere/auth.json"));
    }
}

#[tokio::test]
async fn what_belongs_to_the_project_outside_its_folder_is_open() {
    let (_kept, home) = made_up_home();
    let main = home.join("main");
    put(&main, &["pkg/a.txt", "root.txt"]);
    git(&main, &["init", "-q"]);
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-qm", "x"]);
    git(&main, &["worktree", "add", "-q", "../beside"]);

    // Without the rest git would call all of it deleted.
    let (part, _) = files(&home, &main.join("pkg"), &[]).await;
    assert!(is_open(&part, &home, "main/root.txt") && is_open(&part, &home, "main/.git/HEAD"));
    let env = format!("{}/**/.env", main.display());
    assert_eq!(part[env.as_str()], "deny");

    let (beside, _) = files(&home, &home.join("beside"), &[]).await;
    assert!(is_open(&beside, &home, "main/.git/HEAD"));
    assert!(!is_open(&beside, &home, "main/root.txt"));

    // A copy for an agent finds its `node_modules` there.
    let copy = main.join(".varuna/worktrees/1/codex");
    let copied = "../main/.varuna/worktrees/1/codex";
    git(&main, &["worktree", "add", "-q", "-b", "copy", copied]);
    let (copy, _) = files(&home, &copy, &[]).await;
    assert!(is_open(&copy, &home, "main/node_modules/x/index.js"));
    assert_eq!(copy[env.as_str()], "deny");
}

#[tokio::test]
async fn a_submodule_has_its_git_folder_and_not_the_project_around_it() {
    let (_kept, home) = made_up_home();
    for project in ["lib", "main"] {
        put(&home.join(project), &["a.txt", "notes.txt"]);
        git(&home.join(project), &["init", "-q"]);
        git(&home.join(project), &["add", "-A"]);
        git(&home.join(project), &["commit", "-qm", "x"]);
    }
    let local = ["-c", "protocol.file.allow=always"];
    let add = [&local[..], &["submodule", "add", "-q", "../lib", "sub"]].concat();
    git(&home.join("main"), &add);
    let (files, found) = look(&home, &home.join("main/sub"), &[]).await;
    assert!(is_open(&files, &home, "main/.git/modules/sub/HEAD"));
    assert!(!is_open(&files, &home, "main/.git/HEAD"));
    assert!(!is_open(&files, &home, "main/notes.txt"));
    assert_eq!(found.without_git, None);
}

/// A clone brings neither, but a folder does that somebody packed or copied.
#[tokio::test]
async fn a_folder_opens_nothing_else_by_its_own_git_files() {
    let (_kept, home) = made_up_home();
    put(&home, &[".ssh/deploy", ".config/tool/token.db"]);
    let other = home.join("work/other");
    put(&other, &["draft.txt"]);
    git(&other, &["init", "-q"]);
    let private = [
        ".ssh/deploy",
        ".config/tool/token.db",
        "work/other/draft.txt",
        "work/other/.git/HEAD",
    ];
    let here = home.join("work/here");
    let closed = async |how: &str| {
        for folder in [here.clone(), here.join("part")] {
            let (files, found) = look(&home, &folder, &[]).await;
            for file in private {
                assert!(!is_open(&files, &home, file), "{how}: {file}");
            }
            let why = found.without_git.expect(how);
            assert!(why.starts_with("codex cannot use git here: "), "{why}");
            assert!(!why.contains("work/other"), "{why}");
        }
    };
    std::fs::create_dir_all(&here).unwrap();
    git(&here, &["init", "-q"]);
    for place in ["../../../.ssh", "../../../.config", "../../other"] {
        git(&here, &["config", "core.worktree", place]);
        closed(place).await;
    }
    std::fs::remove_dir_all(here.join(".git")).unwrap();
    std::fs::write(here.join(".git"), "gitdir: ../other/.git\n").unwrap();
    closed("a file").await;
}

#[tokio::test]
async fn a_home_folder_that_is_kept_in_git_stays_closed() {
    let (_kept, home) = made_up_home();
    put(&home, &["notes.txt", "project/a.txt"]);
    git(&home, &["init", "-q"]);
    let (files, _) = files(&home, &home.join("project"), &[]).await;
    assert!(!is_open(&files, &home, "notes.txt"));
    assert!(!is_open(&files, &home, ".git/config"));
}

/// Codex makes an empty file of a name that is not there, wherever it may write.
#[tokio::test]
async fn whoever_works_in_their_home_folder_gets_no_new_files_there() {
    let (_kept, home) = made_up_home();
    put(&home, &[".cargo/bin/tool"]);
    let (files, _) = files(&home, &home, &[]).await;
    let open = names(&files, &home, "read");
    let open: Vec<_> = open.iter().filter(|name| name.starts_with("~/")).collect();
    // Only read, although the rest of the project may be written.
    assert_eq!(open, ["~/.cargo/bin"]);
}

/// Codex refuses every command when its own search meets one.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn codex_searches_no_folder_that_cannot_be_read() {
    let (_kept, home) = made_up_home();
    let project = home.join("project");
    let made = [
        ".env",
        "a/.env",
        "a/key.pem",
        "gen/x.sql",
        "b.txt",
        "private/.env",
        "data/x",
        "data/.env",
        "odd/1.x",
        "odd/2.y",
    ];
    put(&project, &made);
    let Some(_locked) = lock(&project.join("data/locked")) else {
        return;
    };
    let rules = [
        "read(gen/**)",
        "read(later.txt)",
        "read(private)",
        "read(data/**)",
        "read(odd/*.x)",
        "read(**/1.*)",
    ];
    let (files, left_open) = files(&home, &project, &rules).await;
    let expected = [
        ".env",
        "a/.env",
        "a/key.pem",
        "data",
        // Those whose own folder can be read stay. What they mean is named as well, which does no harm.
        "gen/**",
        "gen/x.sql",
        "odd/*.x",
        "odd/1.x",
        "private",
    ];
    assert_eq!(names(&files[PROJECT], &home, "deny"), expected);
    assert!(names(&files, &home, "deny").is_empty());
    assert_eq!(left_open, None);
}

/// With a pattern in it codex sees nothing at all of such a project.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_project_with_a_bracket_in_its_name_gets_no_patterns() {
    let (_kept, home) = made_up_home();
    let project = home.join("app [1]");
    put(&project, &[".env", "sub/.env", "a [2]/.env", "notes.txt"]);
    let (files, left_open) = files(&home, &project, &["read(notes.txt)"]).await;
    let closed = names(&files[PROJECT], &home, "deny");
    assert_eq!(closed, [".env", "notes.txt", "sub/.env"]);
    assert!(names(&files, &home, "deny").is_empty());
    let left_open = left_open.unwrap();
    assert!(
        left_open.contains("1 file") && left_open.contains("bracket"),
        "{left_open}"
    );
    // Everybody who looks at the screen reads it.
    assert!(!left_open.contains(".env"), "{left_open}");
}

/// Codex refuses every command when one of its patterns finds something in a folder that is closed whole.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_closed_folder_may_hold_a_file_that_is_closed_too() {
    let (_kept, home) = made_up_home();
    let project = home.join("project");
    put(&project, &["private/.env", "plain/note"]);
    put(&home, &["keys/.env", "keys/note"]);
    let keys = format!("read({})", home.join("keys").display());
    let rules = ["read(private)", "read(plain)", &keys];
    let (files, _) = files(&home, &project, &rules).await;
    // Nothing in there can be read or changed.
    assert_eq!(files[PROJECT]["private"], "read");
    assert_eq!(files[PROJECT]["private/**"], "deny");
    // And where nothing is in the way it stays closed whole.
    assert_eq!(files[PROJECT]["plain"], "deny");
    assert_eq!(names(&files, &home, "deny"), ["~/keys"]);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn more_than_codex_can_be_told_is_said() {
    let (_kept, home) = made_up_home();
    let project = home.join("project");
    put(&project, &[".netrc"]);
    for n in 0..=MAX_PLACES {
        put(&project, &[&format!("far/away/{n}/.env")]);
    }
    let Some(_locked) = lock(&project.join("locked")) else {
        return;
    };
    let (files, left_open) = files(&home, &project, &[]).await;
    let closed = names(&files[PROJECT], &home, "deny");
    assert_eq!(closed.len(), MAX_PLACES);
    // The near ones are what everybody has.
    assert!(closed.contains(&".netrc".into()));
    let left_open = left_open.unwrap();
    assert!(
        left_open.contains("2 files") && left_open.contains("500"),
        "{left_open}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_search_that_ends_early_is_said() {
    let (_kept, home) = made_up_home();
    let project = home.join("project");
    put(&project, &[&(["d"; DEEP - 1].join("/") + "/x")]);
    let (_, left_open) = files(&home, &project, &[]).await;
    assert_eq!(left_open, None);

    put(&project, &[&(["e"; DEEP].join("/") + "/x")]);
    let (_, left_open) = files(&home, &project, &[]).await;
    let left_open = left_open.unwrap();
    assert!(
        left_open.contains("32 folders") && !left_open.contains("e/e"),
        "{left_open}"
    );
}

/// Everybody on this computer can read the command line of the trial.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_trial_names_nothing_that_is_closed() {
    let (_kept, home) = made_up_home();
    let project = home.join("project");
    put(&project, &["quagga/.env", "okapi/x", "deep/zebra.key"]);
    put(&home, &["tapir/.env", ".cargo/bin/x"]);
    let Some(_locked) = lock(&project.join("locked")) else {
        return;
    };
    let tapir = format!("read({}/**)", home.join("tapir").display());
    let rules = ["read(quagga)", "read(okapi/**)", tapir.as_str()];
    let task = Delegation {
        deny: rules.map(String::from).to_vec(),
        ..task(&project, DelegateAccess::ReadOnly)
    };
    let user = Home {
        user: Some(home.clone()),
        codex: None,
    };
    let found = Files::of(user, home.join("codex"), &task).await;
    let args = super::super::limits::trial(&task, &found);
    let args = args.join(" ".as_ref()).into_string().unwrap();
    for name in ["quagga", "okapi", "zebra", "tapir", "locked"] {
        assert!(!args.contains(name), "{name}: {args}");
    }
    // Codex would look for it in the locked folder.
    assert!(!args.contains("**/.env"), "{args}");
    assert!(args.contains(r#""~/.cargo/bin"="read""#), "{args}");
}

#[tokio::test]
async fn without_a_home_folder_only_the_tools_of_the_system_are_open() {
    let (_kept, home) = made_up_home();
    let task = task(&home, DelegateAccess::ReadOnly);
    let found = Files::of(Home::default(), home.join("codex"), &task).await;
    let open = &found.open;
    assert!(open.iter().all(|name| name.starts_with('/')), "{open:?}");
    assert!(found.here.is_empty() && found.elsewhere.is_empty());
}
