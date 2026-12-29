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
    let sent: Vec<_> = seen.iter().map(|request| request.media.len()).collect();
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
    assert!(told.attachments.is_empty() && seen[1].media.is_empty());
}

#[tokio::test]
async fn a_file_of_the_user_comes_back_with_the_chat_and_leaves_with_its_message() {
    // The second time it is asked once more without the older one.
    let refusal = || fails(InvalidRequest);
    let script = vec![say("Seen."), refusal(), refusal()];
    let mut b = bench(test_config(), script, vec![]).await;
    let never = CancellationToken::new();
    let picture = b.dir.path().join("1.png");
    std::fs::write(&picture, crate::picture::tests::png(40, 30)).unwrap();
    for (words, answered) in [("look", true), ("again", false)] {
        b.engine
            .attach_files(std::slice::from_ref(&picture), &never)
            .await
            .unwrap();
        let outcome = b.engine.turn(words, &never).await;
        assert_eq!(outcome.is_ok(), answered);
    }
    {
        let seen = b.seen.lock().unwrap();
        let Message::User { text, attachments } = &seen[0].messages[0] else {
            panic!("no message of the user")
        };
        assert_eq!(text, "look\n\n[Picture 1.png, 40x30]");
        assert!(seen[0].media.contains_key(&attachments[0].file));
    }
    // What the user typed comes back into the box, without our line.
    let said = b.engine.session.events().iter();
    let said = said.filter(|event| event.kind == "user_message");
    let typed: Vec<_> = said.map(|event| event.payload["typed"].clone()).collect();
    assert_eq!(typed, ["look", "again"]);

    // The second message was refused, so it is gone, and with it its file.
    assert_eq!(media::count(&b.engine.messages), 1);
    let before = format!("{:?}", b.engine.messages);
    assert_eq!(
        format!("{:?}", rebuild(&b.engine.session.now().events)),
        before
    );
}

#[tokio::test]
async fn a_model_that_refuses_the_file_of_the_user_is_not_asked_without_it() {
    let refusal = || fails(InvalidRequest);
    let script = vec![look(&["2.png"]), refusal(), refusal(), say("never")];
    let mut b = bench(test_config(), script, vec![]).await;
    let never = CancellationToken::new();
    for name in ["1.png", "2.png"] {
        std::fs::write(b.dir.path().join(name), crate::picture::tests::png(40, 30)).unwrap();
    }
    let own = [b.dir.path().join("1.png")];
    b.engine.attach_files(&own, &never).await.unwrap();
    let error = b.engine.turn("compare", &never).await.unwrap_err();
    assert!(error.to_string().contains("1.png went along"), "{error}");
    let seen = b.seen.lock().unwrap();
    let sent: Vec<_> = seen.iter().map(|request| request.media.len()).collect();
    // Two of the same content are one.
    assert_eq!(sent, [1, 1, 1]);
    assert_eq!(media::count(&seen[1].messages), 2);
    assert_eq!(media::count(&seen[2].messages), 1);
}

#[tokio::test]
async fn an_agent_is_told_where_our_copy_is() {
    let mut b = bench(test_config(), vec![], vec![]).await;
    let picture = b.dir.path().join("1.png");
    std::fs::write(&picture, crate::picture::tests::png(40, 30)).unwrap();
    let never = CancellationToken::new();
    b.engine.attach_files(&[picture], &never).await.unwrap();
    let line = b.engine.attached_lines(true);
    let path = line.split_once("It is this file: ").unwrap().1;
    assert!(std::path::Path::new(path).is_absolute());
    assert!(crate::picture::is_picture(&std::fs::read(path).unwrap()));
}

#[tokio::test]
async fn the_file_of_the_user_outlives_a_summary() {
    // The first answer fills the window, so the second question is asked after a summary.
    let long = "word ".repeat(80_000);
    let script = vec![say(&long), say("## Goal\nx"), say("Seen.")];
    let mut b = bench(test_config(), script, vec![]).await;
    let never = CancellationToken::new();
    b.engine.turn("write", &never).await.unwrap();
    let picture = b.dir.path().join("1.png");
    std::fs::write(&picture, crate::picture::tests::png(40, 30)).unwrap();
    b.engine.attach_files(&[picture], &never).await.unwrap();
    b.engine.turn("look", &never).await.unwrap();
    let seen = b.seen.lock().unwrap();
    assert!(seen[1].media.is_empty(), "the summary needs none");
    assert_eq!(seen[2].messages.len(), 1);
    assert_eq!(seen[2].media.len(), 1);
    let now = format!("{:?}", b.engine.messages);
    assert_eq!(
        format!("{:?}", rebuild(&b.engine.session.now().events)),
        now
    );
}

#[tokio::test]
async fn a_pdf_that_no_model_of_this_size_can_hold_is_not_sent() {
    let mut b = bench(test_config(), vec![say("never")], vec![]).await;
    let never = CancellationToken::new();
    let long = b.dir.path().join("long.pdf");
    std::fs::write(
        &long,
        "%PDF-1.4\n".to_owned() + &"<</Type /Page>>\n".repeat(90),
    )
    .unwrap();
    b.engine.attach_files(&[long], &never).await.unwrap();
    let error = b.engine.turn("read it", &never).await.unwrap_err();
    assert!(error.to_string().contains("long.pdf"), "{error}");
    assert_eq!(error.exit_code(), 2);
    assert!(b.seen.lock().unwrap().is_empty());
    assert_eq!(media::count(&b.engine.messages), 0);
}
