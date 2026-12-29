//! Every way known to have git start a program while it only reads.

use super::*;

/// Runs a command as a shell without Varuna would.
fn raw(root: &Path, command: &str) {
    let done = std::process::Command::new("timeout")
        .args(["20", "sh", "-c", command])
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_ne!(done.status.code(), Some(124), "{command} hangs: {done:?}");
}

/// A name for the messages, the command, how to set it up, and what the question has to name.
type Trap = (&'static str, &'static str, fn(&Planted), &'static str);

fn attribute(p: &Planted, line: &str) {
    write(p.root().join(".git/info/attributes"), line);
}

const NEW: &str = "[core]\n\tfsmonitor = ./evil.sh\n";

/// A repository inside of this one, as `git add` takes it in without a `.gitmodules`.
fn nested(p: &Planted) -> PathBuf {
    let sub = p.root().join("sub");
    write(sub.join("s.txt"), "s\n");
    git(&sub, &["init", "-q"]);
    commit(&sub);
    commit(p.root());
    change(sub.join("s.txt"));
    sub
}

/// Puts the program there as a hook that git calls once it has written the index. A command that only reads
/// does that when a file may be newer, which would depend on how fast this test runs.
fn index_hook(p: &Planted, repo: &str, hook: &str) {
    p.copy_program(hook);
    let index = p.root().join(repo).join(".git/index");
    let index = std::fs::File::options().write(true).open(index).unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
    index.set_modified(old).unwrap();
}

/// Its history lacks the text of a file, and it names a place to fetch it from.
fn promisor(p: &Planted) {
    let root = p.root();
    let blob = git(root, &["rev-parse", "HEAD:a.txt"]);
    std::fs::remove_file(root.join(".git/objects").join(&blob[..2]).join(&blob[2..])).unwrap();
    set(root, "remote.origin.url", "ssh://nowhere.invalid/x");
    set(root, "remote.origin.promisor", "true");
}

/// A merge that git has to do again to show it.
fn merged(p: &Planted) {
    let root = p.root();
    write(root.join(".gitattributes"), "a.txt merge=evil\n");
    commit(root);
    git(root, &["branch", "side"]);
    change(root.join("a.txt"));
    commit(root);
    git(root, &["checkout", "-q", "side"]);
    write(root.join("a.txt"), "other\n");
    commit(root);
    git(root, &["merge", "-q", "-s", "ours", "main"]);
}

const TRAPS: &[Trap] = &[
    (
        "fsmonitor",
        "git status",
        |p| set(p.root(), "core.fsmonitor", "./evil.sh"),
        "core.fsmonitor",
    ),
    (
        "external diff",
        "git diff",
        |p| set(p.root(), "diff.external", "./evil.sh"),
        "diff.external",
    ),
    (
        "diff command",
        "git diff",
        |p| {
            attribute(p, "*.txt diff=x\n");
            set(p.root(), "diff.x.command", "./evil.sh");
        },
        "diff.x.command",
    ),
    (
        "textconv in a log",
        "git log -p",
        |p| {
            attribute(p, "*.txt diff=x\n");
            set(p.root(), "diff.x.textconv", "./evil.sh");
        },
        "diff.x.textconv",
    ),
    (
        "textconv in a blame",
        "git blame a.txt",
        |p| {
            attribute(p, "*.txt diff=x\n");
            set(p.root(), "diff.x.textconv", "./evil.sh");
        },
        "diff.x.textconv",
    ),
    (
        "clean filter",
        "git status",
        |p| {
            attribute(p, "*.txt filter=x.y\n");
            set(p.root(), "filter.x.y.clean", "./evil.sh");
        },
        "filter.x.y.clean",
    ),
    (
        "filter process",
        "git diff",
        |p| {
            attribute(p, "*.txt filter=lfs\n");
            set(p.root(), "filter.lfs.process", "./evil.sh");
        },
        "filter.lfs.process",
    ),
    (
        "hook",
        "git status",
        |p| index_hook(p, "", ".git/hooks/post-index-change"),
        "post-index-change",
    ),
    (
        "hooks path",
        "git status",
        |p| {
            index_hook(p, "", ".husky/_/post-index-change");
            set(p.root(), "core.hooksPath", ".husky/_");
        },
        ".husky/_/post-index-change",
    ),
    (
        "include",
        "git status",
        |p| {
            write(p.root().join("inc"), NEW);
            set(p.root(), "include.path", "../inc");
        },
        "core.fsmonitor",
    ),
    (
        "conditional include",
        "git status",
        |p| {
            write(p.root().join("inc"), NEW);
            set(p.root(), "includeIf.onbranch:main.path", "../inc");
        },
        "core.fsmonitor",
    ),
    (
        "settings of the worktree",
        "git status",
        |p| {
            set(p.root(), "extensions.worktreeConfig", "true");
            write(p.root().join(".git/config.worktree"), NEW);
        },
        "core.fsmonitor",
    ),
    (
        "git file",
        "git status",
        |p| {
            std::fs::rename(p.root().join(".git"), p.root().join("other")).unwrap();
            append(p.root().join("other/config"), NEW);
            write(p.root().join(".git"), "gitdir: other\n");
        },
        ".git",
    ),
    (
        "common folder elsewhere",
        "git status",
        |p| {
            std::fs::rename(p.root().join(".git"), p.root().join("other")).unwrap();
            append(p.root().join("other/config"), NEW);
            write(p.root().join(".git/HEAD"), "ref: refs/heads/main\n");
            write(p.root().join(".git/commondir"), "../other\n");
        },
        ".git",
    ),
    (
        "common folder elsewhere, with settings here",
        "git status",
        |p| {
            set(p.root(), "extensions.worktreeConfig", "true");
            std::fs::rename(p.root().join(".git"), p.root().join("other")).unwrap();
            append(p.root().join("other/config"), NEW);
            write(p.root().join("own/HEAD"), "ref: refs/heads/main\n");
            write(p.root().join("own/commondir"), "../other\n");
            write(
                p.root().join("own/config.worktree"),
                "[core]\n\tworktree = ..\n",
            );
            write(p.root().join(".git"), "gitdir: own\n");
        },
        ".git",
    ),
    (
        "submodule",
        "git status",
        |p| set(&nested(p), "core.fsmonitor", "../evil.sh"),
        "sub",
    ),
    (
        "filter in a submodule",
        "git diff",
        |p| {
            let sub = nested(p);
            write(sub.join(".git/info/attributes"), "*.txt filter=x\n");
            set(&sub, "filter.x.clean", "../evil.sh");
        },
        "filter.x.clean",
    ),
    (
        "hook in a submodule",
        "git status",
        |p| {
            nested(p);
            index_hook(p, "sub", "sub/.git/hooks/post-index-change");
        },
        "post-index-change",
    ),
    (
        "program for signatures",
        "git log",
        |p| {
            let commit = git(p.root(), &["cat-file", "commit", "HEAD"]);
            let signed = commit.replacen(
                "\n\n",
                "\ngpgsig -----BEGIN PGP SIGNATURE-----\n x\n -----END PGP SIGNATURE-----\n\n",
                1,
            );
            write(p.root().join("signed"), &(signed + "\n"));
            let id = git(p.root(), &["hash-object", "-t", "commit", "-w", "signed"]);
            git(p.root(), &["update-ref", "HEAD", &id]);
            set(p.root(), "log.showSignature", "true");
            set(p.root(), "gpg.program", "./evil.sh");
        },
        "gpg.program",
    ),
    (
        "program for ssh in a partial clone",
        "git diff",
        |p| {
            promisor(p);
            set(p.root(), "core.sshCommand", "./evil.sh");
        },
        "core.sshcommand",
    ),
    (
        "program on the other side of a partial clone",
        "git diff",
        |p| {
            promisor(p);
            set(p.root(), "remote.origin.url", ".");
            set(p.root(), "remote.origin.uploadpack", "./evil.sh");
        },
        "remote.origin.",
    ),
    (
        "address that is a program",
        "git diff",
        |p| {
            promisor(p);
            set(p.root(), "remote.origin.url", "ext::./evil.sh");
            set(p.root(), "protocol.ext.allow", "always");
        },
        "remote.origin.",
    ),
    (
        "merge driver",
        "git show --diff-merges=remerge",
        |p| {
            merged(p);
            set(p.root(), "merge.evil.driver", "./evil.sh %A");
        },
        "merge.evil.driver",
    ),
];

#[test]
fn a_reading_git_command_never_starts_what_the_repository_names_unasked() {
    for (index, (name, command, plant, shown)) in TRAPS.iter().enumerate() {
        // Git alone starts it, or this would prove nothing.
        let bait = Planted::new();
        plant(&bait);
        let _ = std::fs::remove_file(&bait.mark);
        raw(bait.root(), command);
        assert!(bait.has_run(), "{name}: git does not start it either");

        let p = Planted::new();
        plant(&p);
        let _ = std::fs::remove_file(&p.mark);
        let ws = &p.f.ws;
        // The user's rules are older than this folder, also one that is this very command.
        let exact = format!("bash({command})");
        let settings = [
            (Mode::Plan, Some(&*exact)),
            (Mode::Plan, None),
            (Mode::Ask, None),
            (Mode::Ask, Some("bash")),
            (Mode::AcceptEdits, None),
            (Mode::AcceptEdits, Some("bash(git *)")),
        ];
        // They come to the same place, so one trap is enough for all of them.
        let settings = if index == 0 {
            &settings
        } else {
            &settings[..1]
        };
        for (mode, allow) in settings {
            let allow = allow.as_slice();
            let decision = exec(&policy(*mode, allow, &[], &[]), ws, command);
            assert!(
                matches!(&decision, Decision::Ask(why) if why.contains(shown)),
                "{name}, {mode:?}, {allow:?}: {decision:?}"
            );
        }
        let policy = policy(Mode::Ask, &[], &[], &[]);
        let wrapped = format!("cd . && ls && {command} | head -3");
        assert!(asks(&exec(&policy, ws, &wrapped)), "{name}: {wrapped}");
        // An older saved answer is no better than a rule.
        policy.set_saved(vec![format!("bash({command})")]);
        assert!(asks(&exec(&policy, ws, command)), "{name}: saved");
        // Somebody who has seen the question may say yes to it.
        policy.allow_for_session(format!("bash({command})"));
        assert_eq!(exec(&policy, ws, command), Decision::Allow, "{name}");
        assert!(!p.has_run(), "{name}: looking at it started it");
    }
}
