//! What a rule with a star covers.

use super::*;
use crate::backends::agent::builds;

/// Each rule, what it covers, and what is a question all the same.
type Case = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

const CASES: [Case; 9] = [
    (
        "cargo test*",
        &[
            "cargo test",
            "cargo test parser::",
            "cargo test --lib -- --nocapture --skip a/b",
            "cargo test -p varuna -j4 --features a,b --test=start --no-fail-fast",
            "cargo test -qr 2>&1 | tail -5",
        ],
        &[
            r#"cargo test --config 'target."cfg(all())".runner=["sh","-c","x"]'"#,
            "cargo test --config=evil.toml",
            "cargo test --lib --manifest-path ../other/Cargo.toml",
            "cargo test -C ../other -Zunstable-options",
            "cargo test -Zunstable-options",
            "cargo test --target-dir /tmp/x",
            "cargo test --target-dir .git/hooks",
            "cargo test -p path+file:///srv/other#x",
            // A file here can be called `--config=evil.toml`.
            "cargo test *",
            "cargo testx",
            "cargo install --path .",
        ],
    ),
    (
        "cargo clippy*",
        &["cargo clippy --all-targets -- -D warnings"],
        &["cargo clippy -- --extern x=/tmp/x.so"],
    ),
    (
        "go test*",
        &[
            "go test ./... -run 'TestA/b' -count=1 -v",
            "go test -race -coverprofile=c.out ./pkg",
            "go test ./pkg -args -update",
        ],
        &[
            "go test -exec ./x ./...",
            "go test --exec=./x ./...",
            "go test -toolexec=./x ./...",
            "go test -vettool=./x ./...",
            "go test -C ../other ./...",
            "go test -modfile=x.mod ./...",
            "go test /srv/other/x_test.go",
        ],
    ),
    (
        "go build*",
        &["go build -o bin/app ./cmd/app"],
        &[
            "go build -o .git/hooks/pre-commit .",
            "go build -o .claude/hooks/check .",
            "go build -ldflags=-extld=./x .",
        ],
    ),
    (
        "npm test*",
        &[
            "npm test --silent",
            "npm test -- --watch=false src/a.test.ts",
        ],
        &[
            "npm test --script-shell=./x",
            "npm test --prefix ../other",
            "npm test --node-options=--require=./x",
            "npm test -- --config /tmp/x.js",
        ],
    ),
    (
        "npm run build *",
        &["npm run build -- --mode production"],
        &[
            "npm run build --script-shell ./x -- -w",
            "npm run build:publish -- -w",
        ],
    ),
    (
        "uv run pytest*",
        &["uv run pytest -x -q -ra -k 'a and b' tests/a.py::test_b --tb=short"],
        &[
            "uv run pytest -p evil",
            "uv run pytest -c x.ini",
            "uv run pytest --rootdir=..",
            "uv run pytest ../other/tests",
        ],
    ),
    (
        "git commit*",
        &[
            "git commit -am 'x' --no-edit",
            "git commit -m '/undo keeps edits' -m 'like ../this'",
            "git commit --amend --no-edit",
        ],
        &["git commit --no-verify -m x", "git commit -nm x"],
    ),
    (
        "gh pr view*",
        &["gh pr view 12 --json title,body --jq '.title'"],
        &[
            "gh pr view 1 -R other/repo",
            "gh pr view https://github.com/other/repo/pull/1",
        ],
    ),
];

#[test]
fn a_star_after_a_known_command_covers_its_usual_options_and_no_others() {
    let f = fixture();
    for (rule, covered, asked) in CASES {
        let p = policy(Mode::Ask, &[&format!("bash({rule})")], &[], &[]);
        for command in covered {
            assert_eq!(exec(&p, &f.ws, command), Decision::Allow, "{command}");
        }
        for command in asked {
            assert!(asks(&exec(&p, &f.ws, command)), "{rule} covers {command}");
        }
    }
}

#[test]
fn always_for_an_unusual_option_is_for_exactly_that_command() {
    let f = fixture();
    let command = "cargo test --config net.offline=true";
    let p = policy(Mode::Ask, &["bash(cargo test*)"], &[], &[]);
    let subjects = [Subject::Exec(command.into())];
    let rule = p.useful_rule("bash", &subjects, &f.ws).unwrap();
    assert_eq!(rule, format!("bash({command})"));
    p.allow_for_session(rule);
    assert_eq!(exec(&p, &f.ws, command), Decision::Allow);
    assert!(asks(&exec(
        &p,
        &f.ws,
        "cargo test --config net.offline=false"
    )));
}

/// Somebody who writes them means them.
#[test]
fn a_wider_rule_of_the_user_covers_every_option() {
    let f = fixture();
    let command = "cargo test --config net.offline=true";
    for rule in [
        "bash",
        "bash(*)",
        "bash(cargo *)",
        "bash(cargo test --config*)",
    ] {
        let p = policy(Mode::Ask, &[rule], &[], &[]);
        assert_eq!(exec(&p, &f.ws, command), Decision::Allow, "{rule}");
    }
    let p = policy(Mode::Ask, &["bash(npm run test*)"], &[], &[]);
    assert_eq!(exec(&p, &f.ws, "npm run test:unit"), Decision::Allow);
    assert!(asks(&exec(&p, &f.ws, "npm run test:unit --script-shell=x")));
}

#[test]
fn an_agent_that_edits_freely_builds_and_tests_but_does_not_publish() {
    let f = fixture();
    let mut p = policy(Mode::AcceptEdits, &[], &[], &[]);
    p.rules.allow.extend(builds());
    for rule in &p.rules.allow {
        let inside = rule.trim_start_matches("bash(").trim_end_matches(')');
        assert!(
            !inside.contains('*') || covers_usual(inside),
            "{rule} covers anything"
        );
    }
    for command in [
        "cargo test --lib",
        "npm run build",
        "npm run lint -- --fix",
        "pnpm run typecheck",
        "make test",
        "make build -j4",
        "make check -j 4 lint",
        "pytest -q tests",
        "python -m pytest -x",
    ] {
        assert_eq!(exec(&p, &f.ws, command), Decision::Allow, "{command}");
    }
    for command in [
        "make",
        "make deploy",
        "make build deploy",
        "make build SHELL=./x",
        "make build --eval='x:;id'",
        "make --eval='x:;id' build",
        "make build -f other.mk",
        "make build -C ../other",
        "npm run",
        "npm run publish",
        "npm run build:publish",
        "pnpm run release",
        "cargo run",
        "cargo publish",
    ] {
        assert!(asks(&exec(&p, &f.ws, command)), "{command}");
    }
}
