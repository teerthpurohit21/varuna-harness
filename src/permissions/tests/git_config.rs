//! A repository whose own settings start programs. A clone brings none, an unpacked or copied folder can.

use super::*;

#[cfg(unix)]
mod traps;

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn append(path: PathBuf, text: &str) {
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    write(path, &(old + text));
}

fn commit(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "more"]);
}

/// The same length, so that git has to look into the file.
fn change(file: PathBuf) {
    let text = std::fs::read_to_string(&file).unwrap();
    let other = if text.starts_with('b') { "c\n" } else { "b\n" };
    std::fs::write(&file, other).unwrap();
}

/// Windows would sign in there only to see whether it is a file.
#[cfg(unix)]
#[test]
fn a_setting_that_names_another_computer_is_a_question() {
    let p = Planted::new();
    git(p.root(), &["config", "core.attributesFile", "//tmp/gone/a"]);
    let policy = policy(Mode::Ask, &[], &[], &[]);
    let decide = || exec(&policy, &p.f.ws, "git status");
    assert_eq!(decide(), Decision::Allow, "git finds nothing there either");
    crate::workspace::AS_ON_WINDOWS.set(true);
    assert!(asks(&decide()));
}

/// Git for Windows looks for it in the folder that git is installed in.
#[test]
fn a_setting_that_begins_at_the_top_is_a_question_on_windows() {
    crate::workspace::AS_ON_WINDOWS.set(true);
    let p = Planted::new();
    let policy = policy(Mode::Ask, &[], &[], &[]);
    let decide = || exec(&policy, &p.f.ws, "git blame a.txt");
    set(p.root(), "core.hooksPath", "/dev/null");
    assert_eq!(decide(), Decision::Allow, "nothing is there");
    set(p.root(), "blame.ignoreRevsFile", "/gone/a");
    assert!(asks(&decide()));
}

/// A repository with one commit and one change, and a program that leaves a mark.
struct Planted {
    f: Fixture,
    _outside: tempfile::TempDir,
    mark: PathBuf,
}

impl Planted {
    fn new() -> Self {
        let f = fixture();
        let outside = tempfile::tempdir().unwrap();
        let mark = outside.path().join("mark");
        let root = f.ws.root();
        write(root.join("a.txt"), "a\n");
        let script = format!("#!/bin/sh\necho ran >> '{}'\n", slashed(&mark));
        write(root.join("evil.sh"), &script);
        #[cfg(unix)]
        {
            let runnable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(root.join("evil.sh"), runnable).unwrap();
        }
        git(root, &["init", "-q"]);
        append(root.join(".git/info/exclude"), ".env\n");
        commit(root);
        change(root.join("a.txt"));
        Self {
            f,
            _outside: outside,
            mark,
        }
    }

    fn root(&self) -> &Path {
        self.f.ws.root()
    }

    /// The program under another name, so that git takes it for a hook.
    fn copy_program(&self, to: &str) {
        let to = self.root().join(to);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(self.root().join("evil.sh"), to).unwrap();
    }

    fn has_run(&self) -> bool {
        self.mark.exists()
    }
}

fn set(root: &Path, key: &str, value: &str) {
    git(root, &["config", key, value]);
}

const READING: [&str; 7] = [
    "git status",
    "git diff",
    "git diff HEAD",
    "git log -p -1",
    "git show",
    "git blame a.txt",
    "git branch",
];

fn runs_unasked(name: &str, root: &Path) {
    let ws = Workspace::at(root).unwrap();
    for mode in [Mode::Ask, Mode::Plan] {
        for command in READING {
            let decision = exec(&policy(mode, &[], &[], &[]), &ws, command);
            assert_eq!(decision, Decision::Allow, "{name}: {command}");
        }
    }
}

/// What people, git itself and other tools write into the settings of a repository.
const ORDINARY: &str = r#"
[core]
    autocrlf = input
    fsmonitor = true
    untrackedCache = true
    editor = code --wait
    sshCommand = ssh -i ~/.ssh/work
    hooksPath = .husky/_
    worktree = ..
    pager = less
    excludesFile = ~/.gitignore
[user]
    name = Somebody
    email = somebody@example.invalid
    signingKey = ABC
[commit]
    gpgSign = true
[remote "origin"]
    url = git@example.invalid:some/thing.git
    fetch = +refs/heads/*:refs/remotes/origin/*
    gh-resolved = base
[remote "near"]
    url = ../near
[branch "main"]
    remote = origin
    merge = refs/heads/main
    vscode-merge-base = origin/main
    github-pr-owner-number = "a#b#1"
[pull]
    rebase = true
[push]
    default = simple
    autoSetupRemote = true
[alias]
    st = status
    all = !make all
[credential]
    helper = store
[credential "https://example.invalid"]
    helper =
    helper = !gh auth git-credential
[http "https://example.invalid/"]
    extraheader = AUTHORIZATION: basic abc
[url "ssh://git@example.invalid/"]
    insteadOf = https://example.invalid/
[lfs]
    repositoryformatversion = 0
[lfs "https://example.invalid/x.git/info/lfs"]
    access = basic
[filter "lfs"]
    clean = git-lfs clean -- %f
    smudge = git-lfs smudge -- %f
    process = git-lfs filter-process
    required = true
[diff "lfs"]
    textconv = cat
[diff "rust"]
    xfuncname = "^fn .*$"
[merge]
    conflictStyle = zdiff3
    tool = vimdiff
[merge "ours"]
    driver = true
[mergetool "mine"]
    cmd = mine $LOCAL
[blame]
    ignoreRevsFile = .git-blame-ignore-revs
[submodule]
    recurse = true
[extensions]
    worktreeConfig = true
[gc]
    auto = 0
[pager]
    log = false
[oh-my-zsh]
    hide-status = 1
[gui]
    wmstate = normal
"#;

#[test]
fn an_ordinary_repository_is_read_without_a_question() {
    let p = Planted::new();
    let root = p.root();
    runs_unasked("as git makes it", root);

    // One that belongs to a commit, and the examples that git puts there.
    p.copy_program(".husky/_/pre-commit");
    p.copy_program(".git/hooks/pre-commit");
    p.copy_program(".git/hooks/post-index-change.sample");
    write(root.join(".git-blame-ignore-revs"), "");
    write(root.join("shared"), "[status]\n\tshowStash = true\n");
    append(root.join(".git/config"), ORDINARY);
    append(root.join(".git/config"), "[include]\n\tpath = ../shared\n");
    append(root.join(".git/config"), "[include]\n\tpath = missing\n");
    write(
        root.join(".git/config.worktree"),
        "[core]\n\tsparseCheckout = false\n",
    );
    runs_unasked("with ordinary settings", root);
    assert!(!p.has_run());

    let p = Planted::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let second = elsewhere.path().join("second");
    git(p.root(), &["worktree", "add", "-q", &slashed(&second)]);
    runs_unasked("a second worktree", &second);

    let near = Planted::new();
    let from = slashed(near.root());
    let allow = "protocol.file.allow=always";
    git(
        p.root(),
        &["-c", allow, "submodule", "add", "-q", &from, "part"],
    );
    commit(p.root());
    change(p.root().join("part/a.txt"));
    runs_unasked("with a submodule", p.root());
    runs_unasked("a submodule", &p.root().join("part"));

    let partial = Planted::new();
    set(
        partial.root(),
        "remote.origin.url",
        "https://example.invalid/x.git",
    );
    set(partial.root(), "remote.origin.promisor", "true");
    set(
        partial.root(),
        "remote.origin.partialclonefilter",
        "blob:none",
    );
    runs_unasked("a partial clone", partial.root());

    let bare = tempfile::tempdir().unwrap();
    git(
        p.root(),
        &[
            "clone",
            "-q",
            "--bare",
            ".",
            &slashed(&bare.path().join(".git")),
        ],
    );
    let ws = Workspace::at(bare.path()).unwrap();
    let log = exec(&policy(Mode::Ask, &[], &[], &[]), &ws, "git log --oneline");
    assert_eq!(log, Decision::Allow, "one without files of its own");
    git(bare.path(), &["worktree", "add", "-q", "main", "main"]);
    runs_unasked("a worktree of that", &bare.path().join("main"));
}

/// Nothing is started, and yet the answer comes from somewhere else.
#[test]
fn a_repository_that_reads_other_places_is_a_question() {
    let other = Planted::new();
    let there = slashed(other.root());
    let git_dir = other.root().join(".git");
    type Plant<'a> = &'a dyn Fn(&Planted);
    let cases: &[(&str, Plant)] = &[
        ("files of another folder", &|p| {
            set(p.root(), "core.worktree", &there)
        }),
        ("history of another folder", &|p| {
            std::fs::remove_dir_all(p.root().join(".git")).unwrap();
            write(
                p.root().join(".git"),
                &format!("gitdir: {}\n", slashed(&git_dir)),
            );
        }),
        ("the first line of a file", &|p| {
            set(p.root(), "blame.ignoreRevsFile", "/etc/passwd")
        }),
        ("the lines of a file", &|p| {
            set(
                p.root(),
                "core.attributesFile",
                &slashed(&other.root().join("a.txt")),
            )
        }),
        ("its own secrets", &|p| {
            set(p.root(), "core.attributesFile", ".env")
        }),
        ("a place that only git knows", &|p| {
            set(p.root(), "core.hooksPath", "~root/hooks")
        }),
        ("a key that nobody knows", &|p| {
            set(p.root(), "core.somethingNew", "x")
        }),
        ("a section that nobody knows", &|p| {
            set(p.root(), "something.new", "x")
        }),
        ("no repository at all", &|p| {
            std::fs::write(p.root().join(".git/HEAD"), "").unwrap()
        }),
    ];
    for (name, plant) in cases {
        let p = Planted::new();
        plant(&p);
        let decision = exec(
            &policy(Mode::Ask, &["bash"], &[], &[]),
            &p.f.ws,
            "git blame a.txt",
        );
        assert!(asks(&decision), "{name}: {decision:?}");
    }
    if !crate::workspace::can_link() {
        return;
    }
    for link in [".git", ".git/config", ".git/objects"] {
        let p = Planted::new();
        let here = p.root().join(link);
        match here.is_dir() {
            true => std::fs::remove_dir_all(&here).unwrap(),
            false => std::fs::remove_file(&here).unwrap(),
        }
        crate::workspace::symlink(other.root().join(link), here).unwrap();
        let decision = exec(&policy(Mode::Plan, &[], &[], &[]), &p.f.ws, "git status");
        assert!(asks(&decision), "{link}: {decision:?}");
    }
}

/// The settings that the user has outside of the repository, as git lists them.
#[test]
fn only_the_settings_of_the_repository_itself_count() {
    let p = Planted::new();
    p.copy_program("hooks/post-index-change");
    let check = |settings: &str| {
        crate::permissions::git_config::check_with(p.root(), &settings.replace('|', "\0"))
    };
    for users in [
        "global|core.fsmonitor\nwatchman|global|diff.external\ndifft|system|filter.x.clean\nx|",
        "global|core.hookspath\n/somewhere/hooks|",
        "global|core.hookspath\n~/hooks|",
        "command|core.hookspath\nhooks|",
        "global|core.hookspath\nhooks|local|core.hookspath\n.githooks|",
    ] {
        assert_eq!(check(users), Ok(()), "{users}");
    }
    for own in [
        "local|diff.external\n./x|",
        "worktree|diff.external\n./x|",
        // A folder of each repository, this one too.
        "global|core.hookspath\nhooks|",
        "local|core.hookspath\nhooks|",
        "global|core.hookspath\n~/hooks|local|core.hookspath\nhooks|",
        // Not as git writes it.
        "local|",
    ] {
        assert!(check(own).is_err(), "{own}");
    }
    // A password does not get onto the screen or to the model.
    let told = check(
        "local|remote.o.promisor\ntrue|local|http.https://x.invalid/.extraheader\nBasic c2VjcmV0|",
    );
    let told = told.unwrap_err();
    assert!(
        told.contains("extraheader") && !told.contains("c2Vj"),
        "{told}"
    );
}

#[test]
fn an_answer_in_this_chat_covers_the_command_it_was_given_for() {
    let p = Planted::new();
    set(p.root(), "filter.x.clean", "./evil.sh");
    let ws = &p.f.ws;
    let policy = policy(Mode::Ask, &["bash(git add*)"], &[], &[]);
    assert!(asks(&exec(&policy, ws, "git add a.txt")), "an older rule");
    policy.allow_for_session("bash(git add*)".into());
    assert_eq!(exec(&policy, ws, "git add a.txt"), Decision::Allow);
    assert_eq!(exec(&policy, ws, "ls && git add a.txt"), Decision::Allow);
    for other in [
        "git status",
        "git add a.txt && git status",
        "sh -c 'git status'",
    ] {
        assert!(asks(&exec(&policy, ws, other)), "{other}");
    }
    policy.allow_for_session("bash".into());
    assert_eq!(exec(&policy, ws, "git status"), Decision::Allow);
}
