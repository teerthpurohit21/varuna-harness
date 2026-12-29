//! Pictures in a conversation, against a scripted model.

use super::tests::{Script, assert_ledger_closed, bench, call, calls, fails, say, test_config};
use super::*;
use crate::BackendErrorKind::InvalidRequest;

fn look(names: &[&str]) -> Script {
    let paths: Vec<_> = names
        .iter()
        .map(|name| ("read", json!({"path": name})))
        .collect();
    calls(&paths)
}

fn result(request: &Request) -> &ToolResult {
    match request.messages.last() {
        Some(Message::Tool { results }) => &results[0],
        other => panic!("no result, but {other:?}"),
    }
}

#[tokio::test]
async fn a_model_that_takes_fewer_pictures_is_not_asked_again_with_more() {
    let names = ["1.png", "2.png", "3.png", "4.png"];
    let refusal = || fails(InvalidRequest);
    let script = vec![
        look(&names),
        refusal(),
        refusal(),
        say("Seen."),
        say("Again."),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    for (width, name) in (40..).zip(names) {
        std::fs::write(
            b.dir.path().join(name),
            crate::picture::tests::png(width, 30),
        )
        .unwrap();
    }
    for words in ["look", "and now?"] {
        let outcome = b.engine.turn(words, &CancellationToken::new()).await;
        assert_eq!(outcome.unwrap().stop, Stop::Done);
    }
    let seen = b.seen.lock().unwrap();
    let sent: Vec<_> = seen.iter().map(|request| request.pictures.len()).collect();
    assert_eq!(sent, [0, 4, 2, 1, 1]);
}

#[tokio::test]
async fn a_refusal_that_is_not_about_pictures_still_ends_the_turn() {
    let refusal = || fails(InvalidRequest);
    let script = vec![look(&["1.png"]), refusal(), refusal(), say("never")];
    let mut b = bench(test_config(), script, vec![]).await;
    std::fs::write(
        b.dir.path().join("1.png"),
        crate::picture::tests::png(40, 30),
    )
    .unwrap();
    let outcome = b.engine.turn("look", &CancellationToken::new()).await;
    assert!(outcome.is_err());
    assert_eq!(b.seen.lock().unwrap().len(), 3);
    assert_ledger_closed(&b.engine);
}

#[tokio::test]
async fn a_picture_that_cannot_be_stored_is_named_and_stops_nothing() {
    let script = vec![call("read", json!({"path": "1.png"})), say("Done.")];
    let mut b = bench(test_config(), script, vec![]).await;
    std::fs::write(
        b.dir.path().join("1.png"),
        crate::picture::tests::png(40, 30),
    )
    .unwrap();
    std::fs::write(b.dir.path().join(".varuna/blobs"), "no folder").unwrap();
    let outcome = b.engine.turn("look", &CancellationToken::new()).await;
    assert_eq!(outcome.unwrap().stop, Stop::Done);
    let seen = b.seen.lock().unwrap();
    let told = result(&seen[1]);
    assert!(told.content.contains("could not be stored"), "{told:?}");
    assert!(told.attachments.is_empty() && seen[1].pictures.is_empty());
}
