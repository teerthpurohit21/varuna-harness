//! Whose a failure is that this chat finds: its own until it was repaired once, whatever came between
//! two turns, and never called old when nobody can tell.

use async_trait::async_trait;

use super::tests::{Bench, Script, bench, call, fails, say, says, start, test_config, write};
use super::*;
use crate::BackendErrorKind;
use crate::permissions::{Approval, Wish};
use crate::vcs::git::tests::repo;

/// Fails while `b.txt` is bad, in the words of a test runner.
const TEST: &str = "! grep -q bad b.txt || \
    { echo 'not ok 1 - the sum'; echo '  error: b is bad'; exit 1; }";

fn config() -> Config {
    let mut config = test_config();
    config.verify.test = Some(TEST.into());
    config
}

/// A project with this in `b.txt`, and a chat in it.
async fn chat(b_txt: &str) -> Bench {
    let b = bench(config(), vec![], vec![]).await;
    put(&b, "b.txt", b_txt);
    b
}

fn put(b: &Bench, name: &str, text: &str) {
    std::fs::write(b.dir.path().join(name), text).unwrap();
}

/// The same chat, opened again.
async fn reopened(b: Bench) -> Bench {
    let Bench { dir, engine, seen } = b;
    let id = Some(engine.session.id().to_owned());
    drop(engine);
    let engine = start(dir.path(), config(), vec![], vec![], &seen, id, 100_000).await;
    Bench { dir, engine, seen }
}

/// Ends the turn, or the program, when it is asked something.
struct Stops(CancellationToken);

#[async_trait]
impl Approver for Stops {
    async fn approve(&self, _: Wish) -> Approval {
        unreachable!("only a question is asked here")
    }
    async fn question(&self, _: Option<&str>, _: &str, _: &[String]) -> Option<String> {
        self.0.cancel();
        std::future::pending().await
    }
}

/// The model writes this into `b.txt`, and then `then` happens.
fn changes_b(b: &mut Bench, text: &str, then: Script) {
    let read = call("read", json!({"path": "b.txt"}));
    says(b, vec![read, write("b.txt", text), then]);
}

fn ask() -> Script {
    let options = json!({"question": "Go on?", "options": ["yes", "no"]});
    call("ask", options)
}

/// A turn that writes to `b.txt` and is stopped with Esc.
async fn stopped(b: &mut Bench, text: &str) {
    changes_b(b, text, ask());
    let cancel = CancellationToken::new();
    b.engine.consent.approver = Arc::new(Stops(cancel.clone()));
    let done = b.engine.turn("change b", &cancel).await.unwrap();
    assert_eq!(done.stop, Stop::Cancelled);
}

/// A turn that writes to `b.txt` and comes to its end. How its checks ended.
async fn finished(b: &mut Bench, text: &str) -> Status {
    changes_b(b, text, say("done"));
    turn(b, "change b").await
}

/// A turn that has nothing to do with `b.txt`. How its checks ended.
async fn note(b: &mut Bench) -> Status {
    let name = format!("note{}.txt", b.engine.session.events().len());
    says(b, vec![write(&name, "a note\n"), say("noted")]);
    turn(b, "make a note").await
}

async fn turn(b: &mut Bench, message: &str) -> Status {
    let never = CancellationToken::new();
    b.engine.turn(message, &never).await.unwrap().checks
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failure_of_a_turn_that_was_stopped_is_the_chats_in_the_next_one() {
    let mut b = chat("good\n").await;
    stopped(&mut b, "bad\n").await;
    assert_eq!(note(&mut b).await, Status::Failed);
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failure_of_a_turn_that_ended_with_an_error_is_the_chats_in_the_next_one() {
    let mut b = chat("good\n").await;
    changes_b(&mut b, "bad\n", fails(BackendErrorKind::InvalidRequest));
    let never = CancellationToken::new();
    b.engine.turn("change b", &never).await.unwrap_err();
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn an_edit_of_the_user_elsewhere_makes_no_failure_of_the_chat_old() {
    let mut b = chat("good\n").await;
    assert_eq!(finished(&mut b, "bad\n").await, Status::Failed);
    put(&b, "mine.txt", "my own\n");
    assert_eq!(note(&mut b).await, Status::Failed);

    let mut b = chat("good\n").await;
    stopped(&mut b, "bad\n").await;
    put(&b, "mine.txt", "my own\n");
    assert_eq!(note(&mut b).await, Status::Failed, "nothing was checked");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failure_of_the_chat_is_still_its_own_when_the_session_is_opened_again() {
    for ends in [true, false] {
        for edits in [true, false] {
            let mut b = chat("good\n").await;
            match ends {
                true => assert_eq!(finished(&mut b, "bad\n").await, Status::Failed),
                false => stopped(&mut b, "bad\n").await,
            }
            if edits {
                put(&b, "mine.txt", "my own\n");
            }
            let mut b = reopened(b).await;
            assert_eq!(note(&mut b).await, Status::Failed, "{ends} {edits}");
        }
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_the_user_broke_or_what_was_wrong_at_first_is_old_in_every_turn() {
    // Wrong before the chat.
    let mut b = chat("bad\n").await;
    stopped(&mut b, "bad too\n").await;
    put(&b, "mine.txt", "my own\n");
    assert_eq!(note(&mut b).await, Status::FailedBefore);
    let mut b = reopened(b).await;
    assert_eq!(note(&mut b).await, Status::FailedBefore);

    // Broken by the user between two turns.
    let mut b = chat("good\n").await;
    assert_eq!(note(&mut b).await, Status::Passed);
    put(&b, "b.txt", "bad\n");
    assert_eq!(note(&mut b).await, Status::FailedBefore);
    put(&b, "mine.txt", "my own\n");
    let mut b = reopened(b).await;
    assert_eq!(note(&mut b).await, Status::FailedBefore);
}

/// As with `git stash` or `git switch`, one more turn, and `git stash pop`.
#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failure_of_the_chat_that_the_user_took_away_and_brought_back_is_the_chats() {
    for ends in [true, false] {
        for reopens in [true, false] {
            let mut b = chat("good\n").await;
            assert_eq!(note(&mut b).await, Status::Passed);
            match ends {
                true => assert_eq!(finished(&mut b, "bad\n").await, Status::Failed),
                false => stopped(&mut b, "bad\n").await,
            }
            put(&b, "b.txt", "good\n");
            assert_eq!(note(&mut b).await, Status::Passed);
            put(&b, "b.txt", "bad\n");
            put(&b, "mine.txt", "my own\n");
            if reopens {
                b = reopened(b).await;
            }
            for _ in 0..2 {
                assert_eq!(note(&mut b).await, Status::Failed, "{ends} {reopens}");
                let said = last_test(&b);
                assert!(said.starts_with("From an earlier change"), "{said}");
            }
        }
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failure_of_the_chat_that_came_back_in_other_files_is_unclear() {
    let mut b = chat("good\n").await;
    assert_eq!(finished(&mut b, "bad\n").await, Status::Failed);
    assert_eq!(finished(&mut b, "good\n").await, Status::Passed);
    put(&b, "b.txt", "bad\nin my own way\n");
    assert_eq!(note(&mut b).await, Status::Inconclusive);
    // Unclear it stays, for everyone who looks later.
    put(&b, "mine.txt", "my own\n");
    assert_eq!(note(&mut b).await, Status::Inconclusive);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failure_that_only_the_user_ever_brought_is_old_however_often_it_comes() {
    let mut b = chat("bad\n").await;
    assert_eq!(note(&mut b).await, Status::FailedBefore);
    for _ in 0..2 {
        put(&b, "b.txt", "good\n");
        assert_eq!(note(&mut b).await, Status::Passed);
        put(&b, "b.txt", "bad\n");
        assert_eq!(note(&mut b).await, Status::FailedBefore);
    }
}

/// `b.txt` and `c.txt` are read apart.
const TWO_TESTS: &str = "bad=0; for one in b c; do \
    if grep -q bad $one.txt; then echo \"not ok 1 - $one\"; echo \"  error: $one is bad\"; bad=1; fi; \
    done; exit $bad";

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn it_is_said_which_change_of_the_chat_brought_a_failure() {
    let mut b = chat("good\n").await;
    put(&b, "c.txt", "good\n");
    b.engine.config.verify.test = Some(TWO_TESTS.into());
    b.engine.ladder = Ladder::new(b.engine.workspace.clone(), b.engine.config.verify.clone());
    let begins = |b: &Bench, with: &str| {
        let said = last_test(b);
        assert!(said.starts_with(with), "{with}\n{said}");
    };
    assert_eq!(note(&mut b).await, Status::Passed);
    assert_eq!(finished(&mut b, "bad\n").await, Status::Failed);
    begins(&b, "not ok 1 - b");
    // One more, by another turn.
    let read = call("read", json!({"path": "c.txt"}));
    says(&mut b, vec![read, write("c.txt", "bad\n"), say("done")]);
    assert_eq!(turn(&mut b, "change c").await, Status::Failed);
    begins(&b, "From this change and an earlier one in this chat:");
    assert_eq!(note(&mut b).await, Status::Failed);
    begins(&b, "From an earlier change in this chat:");

    // Nobody has looked at how the turn before had left the files.
    let mut b = chat("good\n").await;
    stopped(&mut b, "bad\n").await;
    assert_eq!(note(&mut b).await, Status::Failed);
    begins(
        &b,
        "From a change in this chat, this one or an earlier one:",
    );
}

/// In the words of Node: a file of tests that cannot be loaded is named in the place of its tests.
const LOADS: &str = "if ! grep -q added b.txt; then \
    echo '✖ sum.test.js (4ms)'; echo '  SyntaxError: no export named added'; exit 1; fi; \
    echo '✖ vat (1ms)'; echo '  AssertionError: 20 is not 19'; \
    echo '      at TestContext.<anonymous> (sum.test.js:9:3)'; exit 1";

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_test_that_could_not_run_before_is_not_called_broken_by_its_repair() {
    let mut b = chat("missing\n").await;
    b.engine.config.verify.test = Some(LOADS.into());
    b.engine.ladder = Ladder::new(b.engine.workspace.clone(), b.engine.config.verify.clone());
    assert_eq!(finished(&mut b, "added\n").await, Status::Inconclusive);
    let said = last_test(&b);
    assert!(said.contains("could not run"), "{said}");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_check_that_says_nothing_about_the_cause_proves_nothing() {
    let swap = "if grep -q bad b.txt || ! grep -q bad b.txt && ! [ -e fine ]; then \
        echo 'something is wrong'; exit 1; fi";
    for (words, expected) in [
        ("something is wrong", Status::Inconclusive),
        ("error: the lamp is broken", Status::FailedBefore),
    ] {
        let mut b = chat("bad\n").await;
        b.engine.config.verify.test = Some(swap.replace("something is wrong", words));
        b.engine.ladder = Ladder::new(b.engine.workspace.clone(), b.engine.config.verify.clone());
        assert_eq!(finished(&mut b, "good\n").await, expected, "{words}");
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn an_old_failure_that_the_chat_repaired_and_brought_back_is_its_own() {
    let mut b = chat("bad\n").await;
    assert_eq!(finished(&mut b, "good\n").await, Status::Passed);
    stopped(&mut b, "bad\n").await;
    put(&b, "mine.txt", "my own\n");
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn after_undo_a_failure_is_no_longer_the_chats() {
    for ends in [true, false] {
        for goes_on in [true, false] {
            let mut b = chat("good\n").await;
            assert_eq!(note(&mut b).await, Status::Passed);
            match ends {
                true => assert_eq!(finished(&mut b, "bad\n").await, Status::Failed),
                false => stopped(&mut b, "bad\n").await,
            }
            b.engine.undo(None).await.unwrap();
            if goes_on {
                assert_eq!(note(&mut b).await, Status::Passed);
            }

            // The same from the user's hand.
            put(&b, "b.txt", "bad\n");
            assert_eq!(note(&mut b).await, Status::FailedBefore);
        }
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn after_going_back_to_a_checkpoint_a_failure_is_no_longer_the_chats() {
    let mut b = chat("good\n").await;
    assert_eq!(finished(&mut b, "bad\n").await, Status::Failed);
    let mut events = b.engine.session.events().iter();
    let first = events.find(|event| event.kind == "checkpoint").unwrap();
    let first = first.payload["id"].as_str().unwrap().to_owned();
    b.engine.undo(Some(&first)).await.unwrap();
    put(&b, "b.txt", "bad\n");
    assert_eq!(note(&mut b).await, Status::FailedBefore);
}

#[tokio::test]
async fn what_undo_could_put_back_only_in_part_is_unclear() {
    let test = "[ \"$(head -1 b.txt)\" = \"$(head -1 c.txt)\" ] || \
        { echo 'not ok 1 - alike'; echo '  error: they differ'; exit 1; }";
    let mut b = bench(config(), vec![], vec![]).await;
    b.engine.config.verify.test = Some(test.into());
    b.engine.ladder = Ladder::new(b.engine.workspace.clone(), b.engine.config.verify.clone());
    for name in ["b.txt", "c.txt"] {
        put(&b, name, "one\n");
    }
    let changes = ["b.txt", "c.txt"].map(|name| {
        let read = call("read", json!({"path": name}));
        [read, write(name, "two\n")]
    });
    let mut script: Vec<Script> = changes.into_iter().flatten().collect();
    script.push(say("done"));
    says(&mut b, script);
    assert_eq!(turn(&mut b, "change both").await, Status::Passed);

    put(&b, "c.txt", "two\nand mine\n");
    let undone = b.engine.undo(None).await.unwrap();
    assert_eq!(undone.left.len(), 1, "{undone:?}");
    assert_eq!(note(&mut b).await, Status::Inconclusive);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_change_that_undo_left_in_the_files_is_still_the_chats() {
    let mut b = chat("good\n").await;
    stopped(&mut b, "bad\n").await;
    let first = b.engine.earlier()[0].at;
    // Only the conversation.
    b.engine.back_to(first, false).await.unwrap();
    put(&b, "mine.txt", "my own\n");
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_change_that_undo_brought_back_is_the_chats_again() {
    let mut b = chat("good\n").await;
    stopped(&mut b, "bad\n").await;
    b.engine.undo(None).await.unwrap();
    b.engine.redo().await.unwrap();
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
async fn what_the_chat_or_the_user_may_have_broken_is_unclear() {
    let mut b = chat("good\n").await;
    // The program dies, so nothing says how the turn left the files.
    changes_b(&mut b, "bad\n", ask());
    let dead = CancellationToken::new();
    b.engine.consent.approver = Arc::new(Stops(dead.clone()));
    let never = CancellationToken::new();
    tokio::select! {
        biased;
        () = dead.cancelled() => {}
        done = b.engine.turn("change b", &never) => panic!("{done:?}"),
    }
    put(&b, "mine.txt", "my own\n");
    let mut b = reopened(b).await;
    assert_eq!(note(&mut b).await, Status::Inconclusive);
}

/// Fails for a file of the team, for one of the user, and for one of the user that git ignores.
const TEAM_TEST: &str = "bad=0; \
    if [ -e one.txt ]; then echo 'not ok 1 - one'; echo '  error: one is there'; bad=1; fi; \
    if grep -q bad b.txt; then echo 'not ok 2 - b'; echo '  error: b is bad'; bad=1; fi; \
    if grep -q bad c.log; then echo 'not ok 3 - c'; echo '  error: c is bad'; bad=1; fi; \
    exit $bad";

/// Two agents that write the same. One alone would be no team.
const TEAM: &str = "@local/one write it @local/one write it too";

/// A chat in a repository, in which `TEAM` makes `one.txt`.
async fn with_team(test: Option<&str>) -> (Bench, wiremock::MockServer) {
    let (dir, server) = (repo().await, team_tests::workers().await);
    std::fs::write(dir.path().join(".gitignore"), "*.log\n.varuna/\n").unwrap();
    let b = chat_with(dir, &server, test, None).await;
    put(&b, "b.txt", "good\n");
    put(&b, "c.log", "good\n");
    (b, server)
}

async fn chat_with(
    dir: tempfile::TempDir,
    server: &wiremock::MockServer,
    test: Option<&str>,
    id: Option<String>,
) -> Bench {
    let mut config = team_tests::config(server);
    config.verify.test = test.map(Into::into);
    let seen = Arc::default();
    let engine = start(dir.path(), config, vec![], vec![], &seen, id, 100_000).await;
    Bench { dir, engine, seen }
}

/// The team makes `one.txt` while the user writes these. How the checks on it ended.
async fn team_works(
    b: &mut Bench,
    server: &wiremock::MockServer,
    users: &[(&str, &str)],
) -> Status {
    let dir = b.dir.path().to_owned();
    let edit = || {
        for (name, text) in users {
            std::fs::write(dir.join(name), text).unwrap();
        }
    };
    let done = team_tests::meanwhile(&mut b.engine, server, TEAM, edit).await;
    assert_eq!(done.changed, [dir.canonicalize().unwrap().join("one.txt")]);
    done.checks
}

/// What the last run of the tests said.
fn last_test(b: &Bench) -> String {
    let events = b.engine.session.events().iter();
    let mut all = events.filter(|event| event.kind == "verification");
    let all = all
        .by_ref()
        .flat_map(|event| event.payload["evidence"].as_array().unwrap());
    let tests = all.filter(|one| one["rung"] == "test");
    tests.last().unwrap()["output"].as_str().unwrap().to_owned()
}

fn last_checks(b: &Bench) -> String {
    let mut events = b.engine.session.events().iter().rev();
    let last = events.find(|event| event.kind == "verification").unwrap();
    let evidence = last.payload["evidence"].as_array().unwrap().iter();
    evidence.filter_map(|e| e["output"].as_str()).collect()
}

/// The same chat, opened again with this test.
async fn with_team_reopened(b: Bench, server: &wiremock::MockServer, test: &str) -> Bench {
    let Bench { dir, engine, .. } = b;
    let id = Some(engine.session.id().to_owned());
    drop(engine);
    chat_with(dir, server, Some(test), id).await
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_a_team_broke_is_the_chats_in_the_next_turns_as_well() {
    let (mut b, server) = with_team(Some(TEAM_TEST)).await;
    assert_eq!(team_works(&mut b, &server, &[]).await, Status::Failed);
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    b.engine.before = Before::new(b.engine.workspace.clone(), LiveSink::new(sender));
    assert_eq!(note(&mut b).await, Status::Failed);
    // What the checks said is known, so nothing runs on the earlier files again.
    assert!(events.try_recv().is_err());

    put(&b, "mine.txt", "my own\n");
    let mut b = with_team_reopened(b, &server, TEAM_TEST).await;
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_a_team_broke_is_the_chats_also_when_nothing_was_checked_after_it() {
    let (mut b, server) = with_team(None).await;
    team_works(&mut b, &server, &[]).await;
    put(&b, "mine.txt", "my own\n");
    let mut b = with_team_reopened(b, &server, TEAM_TEST).await;
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_file_of_a_team_that_git_ignores_by_now_was_not_there_before() {
    let (mut b, server) = with_team(Some(TEAM_TEST)).await;
    let users = [(".gitignore", "*.log\n.varuna/\none.txt\n")];
    assert_eq!(team_works(&mut b, &server, &users).await, Status::Failed);
    let mut b = with_team_reopened(b, &server, TEAM_TEST).await;
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_the_user_broke_while_a_team_worked_is_the_users() {
    let of_users = TEAM_TEST.replace("one.txt", "never.txt");
    for file in ["b.txt", "c.log"] {
        let (mut b, server) = with_team(Some(&of_users)).await;
        let done = team_works(&mut b, &server, &[(file, "bad\n")]).await;
        assert_eq!(done, Status::FailedBefore, "{file}");
        assert_eq!(note(&mut b).await, Status::FailedBefore, "{file}");
        let mut b = with_team_reopened(b, &server, &of_users).await;
        assert_eq!(note(&mut b).await, Status::FailedBefore, "{file}");
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_a_team_and_the_user_broke_at_the_same_time_is_told_apart() {
    let (mut b, server) = with_team(Some(TEAM_TEST)).await;
    let users = [("b.txt", "bad\n"), ("c.log", "bad\n")];
    assert_eq!(team_works(&mut b, &server, &users).await, Status::Failed);
    for _ in 0..2 {
        let said = last_checks(&b);
        let (own, old) = said.split_once("Not new, 2:").expect(&said);
        assert!(own.contains("one is there"), "{said}");
        assert!(old.contains("- b") && old.contains("- c"), "{said}");
        assert_eq!(note(&mut b).await, Status::Failed);
    }

    // After undo the same from the user's hand is the user's.
    for _ in 0..3 {
        b.engine.undo(None).await.unwrap();
    }
    assert!(!b.dir.path().join("one.txt").exists());
    assert_eq!(note(&mut b).await, Status::FailedBefore);
    put(&b, "one.txt", "mine");
    assert_eq!(note(&mut b).await, Status::FailedBefore);
}
