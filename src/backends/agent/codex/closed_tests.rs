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
    let path = home.path().canonicalize().unwrap();
    (home, path)
}

/// The `filesystem` that codex gets for a task in `project`, and what the user hears about the rest.
async fn files(home: &Path, project: &Path, deny: &[&str]) -> (Value, Option<String>) {
    let task = Delegation {
        deny: deny.iter().map(|rule| (*rule).into()).collect(),
        ..task(project, DelegateAccess::ReadOnly)
    };
    let closed = Closed::of(Some(home.to_owned()), &task).await;
    let mut files = deny::codex_files(&task.deny, project, false);
    closed.add_to(&mut files);
    (files, closed.open)
}

fn names(files: &Value, home: &Path, may: &str) -> Vec<String> {
    let files = files.as_object().unwrap().iter();
    let names = files.filter(|(_, is)| **is == may);
    let home = home.display().to_string();
    let names = names.map(|(name, _)| name.replace(&home, "~"));
    names.filter(|name| name != ":slash_tmp").collect()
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
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0)).unwrap();
    let locked = Locked(folder.to_owned());
    std::fs::read_dir(folder).is_err().then_some(locked)
}

#[cfg(unix)]
#[tokio::test]
async fn files_with_secrets_are_closed_in_the_whole_home_folder() {
    let (_kept, home) = made_up_home();
    let made = [
        "notes.txt",
        ".ssh/id_ed25519",
        ".ssh/work",
        ".ssh/config",
        ".ssh/id_ed25519.pub",
        ".aws/credentials",
        "work/other/deep/er/.env",
        "work/other/.env.example",
        "work/other/certs/two/a.pem",
        "work/project/.env",
        "far/keys/one",
    ];
    put(&home, &made);
    std::os::unix::fs::symlink(home.join("far/keys"), home.join("far/.ssh")).unwrap();
    std::os::unix::fs::symlink("/nowhere", home.join(".netrc")).unwrap();
    let (files, open) = files(&home, &home.join("work/project"), &[]).await;
    let mut closed = names(&files, &home, "deny");
    closed.sort();
    let expected = [
        "~/.aws/credentials",
        "~/.ssh/id_ed25519",
        "~/.ssh/work",
        // By the name of the link to its folder.
        "~/far/keys/one",
        "~/work/other/certs/two/a.pem",
        "~/work/other/deep/er/.env",
    ];
    assert_eq!(closed, expected);
    assert_eq!(files[PROJECT]["**/.env"], "deny");
    assert_eq!(open, None);
}

#[cfg(unix)]
#[tokio::test]
async fn many_keys_in_one_folder_are_one_pattern() {
    let (_kept, home) = made_up_home();
    for n in 0..=ALONE {
        put(&home, &[&format!("a [1]/{n}.pem"), &format!("b/{n}.key")]);
    }
    let (files, _) = files(&home, &home.join("project"), &[]).await;
    let mut closed = names(&files, &home, "deny");
    closed.sort();
    assert_eq!(closed, [r"~/a \[1\]/*.pem", "~/b/*.key"]);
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
    let (files, open) = files(&home, &project, &rules).await;
    let mut here = names(&files[PROJECT], &home, "deny");
    here.sort();
    // Those whose own folder can be read stay.
    assert_eq!(here, ["data", "gen/**", "odd/*.x", "private"]);
    let mut there = names(&files, &home, "deny");
    there.sort();
    let expected = [
        "~/project/.env",
        "~/project/a/.env",
        "~/project/a/key.pem",
        // Twice, which does no harm.
        "~/project/gen/x.sql",
        "~/project/odd/1.x",
    ];
    assert_eq!(there, expected);
    assert_eq!(open, None);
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

#[cfg(unix)]
#[tokio::test]
async fn more_than_codex_can_be_told_is_said() {
    let (_kept, home) = made_up_home();
    put(&home, &[".netrc"]);
    for n in 0..=MAX_PLACES {
        put(&home, &[&format!("far/away/project{n}/.env")]);
    }
    let (files, open) = files(&home, &home.join("project"), &[]).await;
    let closed = names(&files, &home, "deny");
    assert_eq!(closed.len(), MAX_PLACES);
    // What lies near the top is what everybody has.
    assert!(closed.contains(&"~/.netrc".into()));
    let open = open.unwrap();
    assert!(open.contains("2 files") && open.contains("500"), "{open}");
    // Everybody who looks at the screen reads it.
    assert!(!open.contains(".env"), "{open}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_search_that_ends_early_is_said() {
    let (_kept, home) = made_up_home();
    let deepest = ["d"; FAR - 1].join("/") + "/.env";
    let too_deep = ["e"; FAR].join("/") + "/.env";
    put(&home, &[&deepest]);
    let project = home.join("project");
    let (whole, open) = files(&home, &project, &[]).await;
    let closed = names(&whole, &home, "deny");
    assert_eq!((closed.len(), open), (1, None));

    put(&home, &[&too_deep]);
    let (cut, open) = files(&home, &project, &[]).await;
    assert_eq!(names(&cut, &home, "deny"), closed);
    let open = open.unwrap();
    assert!(
        open.contains("32 folders") && !open.contains("e/e"),
        "{open}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_name_that_codex_cannot_look_up_is_said() {
    let (_kept, home) = made_up_home();
    put(&home, &["a [1]/.env", ".netrc"]);
    // Codex would search the home folder for the one with the bracket.
    let Some(_locked) = lock(&home.join("locked")) else {
        return;
    };
    let (files, open) = files(&home, &home.join("project"), &[]).await;
    assert_eq!(names(&files, &home, "deny"), ["~/.netrc"]);
    let open = open.unwrap();
    assert!(open.contains("1 file") && !open.contains(".env"), "{open}");
}

#[tokio::test]
async fn without_a_home_folder_the_project_is_closed_as_before() {
    let (_kept, home) = made_up_home();
    let task = task(&home, DelegateAccess::ReadOnly);
    let mut files = deny::codex_files(&task.deny, &home, false);
    let before = files.clone();
    Closed::of(None, &task).await.add_to(&mut files);
    assert_eq!(files, before);
}
