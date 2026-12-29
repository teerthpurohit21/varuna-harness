//! Whose a failure is that this chat finds: its own until it was repaired once, whatever came between
//! two turns, and never called old when nobody can tell.

use async_trait::async_trait;

use super::tests::{Bench, Script, bench, call, fails, say, says, start, test_config, write};
use super::*;
use crate::BackendErrorKind;
use crate::permissions::{Approval, Wish};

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
async fn a_failure_of_a_turn_that_was_stopped_is_the_chats_in_the_next_one() {
    let mut b = chat("good\n").await;
    stopped(&mut b, "bad\n").await;
    assert_eq!(note(&mut b).await, Status::Failed);
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
async fn a_failure_of_a_turn_that_ended_with_an_error_is_the_chats_in_the_next_one() {
    let mut b = chat("good\n").await;
    changes_b(&mut b, "bad\n", fails(BackendErrorKind::InvalidRequest));
    let never = CancellationToken::new();
    b.engine.turn("change b", &never).await.unwrap_err();
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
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

#[tokio::test]
async fn a_failure_of_the_chat_that_was_repaired_once_can_come_from_the_user() {
    let mut b = chat("good\n").await;
    assert_eq!(finished(&mut b, "bad\n").await, Status::Failed);
    put(&b, "b.txt", "good again\n");
    assert_eq!(note(&mut b).await, Status::Passed);
    put(&b, "b.txt", "bad\n");
    assert_eq!(note(&mut b).await, Status::FailedBefore);
}

#[tokio::test]
async fn an_old_failure_that_the_chat_repaired_and_brought_back_is_its_own() {
    let mut b = chat("bad\n").await;
    assert_eq!(finished(&mut b, "good\n").await, Status::Passed);
    stopped(&mut b, "bad\n").await;
    put(&b, "mine.txt", "my own\n");
    assert_eq!(note(&mut b).await, Status::Failed);
}

#[tokio::test]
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
