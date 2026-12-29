//! `git add` of a folder takes everything in it that git does not ignore, so also a private file.

use super::*;

/// A repository with a private file at the top and one in a folder, which git neither knows nor ignores.
fn planted() -> Fixture {
    let f = fixture();
    let root = f.ws.root();
    git(root, &["init", "-q"]);
    std::fs::create_dir_all(root.join("conf")).unwrap();
    std::fs::write(root.join("conf/server.pem"), "x").unwrap();
    std::fs::write(root.join("conf/a.toml"), "x").unwrap();
    std::fs::write(root.join("src/a.rs"), "x").unwrap();
    f
}

fn always() -> Policy {
    policy(Mode::Ask, &["bash(git add*)"], &[], &[])
}

#[test]
fn a_private_file_that_git_would_record_is_asked_about() {
    let f = planted();
    for (command, file) in [
        ("git add .", ".env"),
        ("git add -A", ".env"),
        ("git add -v --all .", ".env"),
        ("git add -A && git commit -m x", ".env"),
        ("git add conf", "conf/server.pem"),
        ("git add conf/*", "conf/server.pem"),
        ("git add src conf", "conf/server.pem"),
        ("cd conf && git add .", "conf/server.pem"),
        // Without a folder it is all of them, wherever it runs.
        ("cd src && git add -A", ".env"),
        ("git -C src add -A", ".env"),
    ] {
        let Decision::Ask(why) = exec(&always(), &f.ws, command) else {
            panic!("{command} is not asked about");
        };
        let file = Path::new(file).display().to_string();
        assert!(why.contains(&format!("record {file}")), "{command}: {why}");
    }
}

#[test]
fn git_add_is_not_asked_about_when_no_private_file_would_be_new() {
    let f = planted();
    let p = always();
    for command in [
        "git add src",
        "git add src/a.rs conf/a.toml",
        "git add -u",
        "git add --update .",
        "git add conf/*.toml",
    ] {
        assert_eq!(exec(&p, &f.ws, command), Decision::Allow, "{command}");
    }
    let root = f.ws.root();
    std::fs::write(root.join(".gitignore"), ".env\n*.pem\n").unwrap();
    for command in ["git add .", "git add -A", "git add conf"] {
        assert_eq!(exec(&p, &f.ws, command), Decision::Allow, "{command}");
    }
    // It takes the ignored ones too.
    let wide = policy(Mode::Ask, &["bash(git *)"], &[], &[]);
    for command in ["git add -f .", "git add --force .", "git add --forc ."] {
        assert!(asks(&exec(&wide, &f.ws, command)), "{command}");
    }

    std::fs::remove_file(root.join(".gitignore")).unwrap();
    git(root, &["add", "-A"]);
    assert_eq!(
        exec(&p, &f.ws, "git add ."),
        Decision::Allow,
        "git has them already"
    );
}

#[test]
fn whoever_allows_exactly_this_git_add_is_not_asked_again() {
    let f = planted();
    let p = policy(Mode::Ask, &["bash(git add .)"], &[], &[]);
    assert_eq!(exec(&p, &f.ws, "git add ."), Decision::Allow);
    assert!(asks(&exec(&p, &f.ws, "git add conf")));
}
