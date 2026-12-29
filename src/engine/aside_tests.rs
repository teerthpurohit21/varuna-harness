//! A side question against a scripted model, also while a turn runs.

use serde_json::json;

use super::super::tests::{Bench, Script, bench, call, count, fails, say, says, test_config};
use super::*;
use crate::BackendErrorKind;

async fn after_one_turn(more: Vec<Script>) -> Bench {
    let read = call("read", json!({"path": "a.txt"}));
    let mut b = bench(test_config(), vec![read, say("It says one.")], vec![]).await;
    let never = CancellationToken::new();
    b.engine.turn("what is in a.txt?", &never).await.unwrap();
    says(&mut b, more);
    b
}

#[tokio::test]
async fn it_is_answered_from_the_chat_and_leaves_nothing_in_it() {
    let mut b = after_one_turn(vec![say("One.\n")]).await;
    let (events, messages) = (b.engine.session.events().len(), b.engine.messages.len());
    let never = CancellationToken::new();
    let answer = b
        .engine
        .aside()
        .answer("which word?", &never)
        .await
        .unwrap();
    assert_eq!(answer, "One.");

    let seen = b.seen.lock().unwrap().clone();
    let [.., before, asked] = &seen[..] else {
        panic!("{seen:?}")
    };
    let Some(Message::User { text, .. }) = asked.messages.last() else {
        panic!("{:?}", asked.messages)
    };
    assert!(
        text.starts_with(ASK) && text.ends_with("which word?"),
        "{text}"
    );
    assert!(format!("{:?}", asked.messages).contains("It says one."));
    // What the provider has kept of the chat counts for this too.
    assert_eq!(
        (&asked.system, &asked.tools),
        (&before.system, &before.tools)
    );

    assert_eq!(b.engine.session.events().len(), events);
    assert_eq!(b.engine.messages.len(), messages);
    let costs = count(&b.engine, "cost_recorded");
    b.engine.settle().unwrap();
    assert_eq!(count(&b.engine, "cost_recorded"), costs + 1);
}

#[tokio::test]
async fn it_can_be_about_a_picture() {
    let b = after_one_turn(vec![say("A cat.")]).await;
    let picture = crate::media::Media {
        name: "cat.png".into(),
        bytes: crate::picture::tests::png(40, 30),
        mime: "image/png",
        width: 40,
        height: 30,
        ..Default::default()
    };
    let label = b.engine.files.add(picture, "cat.png");
    let never = CancellationToken::new();
    let question = format!("who is on [{label}]?");
    let answer = b.engine.aside().answer(&question, &never).await;
    assert_eq!(answer.unwrap(), "A cat.");
    let seen = b.seen.lock().unwrap();
    assert_eq!(seen.last().unwrap().media.len(), 1);
}

#[tokio::test]
async fn it_is_answered_while_a_tool_runs() {
    let mut b = after_one_turn(vec![say("Yes.")]).await;
    let call = ToolCall {
        id: "runs".into(),
        name: "bash".into(),
        arguments: json!({"command": "sleep 9"}),
    };
    let half = json!({"text": "", "calls": [call], "native": null});
    b.engine.session.append("assistant_message", half).unwrap();
    b.engine.session.emit_call(&call).unwrap();
    let never = CancellationToken::new();
    let answer = b.engine.aside().answer("still there?", &never).await;
    assert_eq!(answer.unwrap(), "Yes.");
}

#[tokio::test]
async fn without_a_chat_or_an_answer_the_user_hears_why() {
    let never = CancellationToken::new();
    let b = bench(test_config(), vec![], vec![]).await;
    let nothing = b.engine.aside().answer("why?", &never).await.unwrap_err();
    assert!(
        nothing.to_string().contains("nothing was said yet"),
        "{nothing}"
    );

    let wants = call("read", json!({"path": "a.txt"}));
    let b = after_one_turn(vec![wants, fails(BackendErrorKind::RateLimit)]).await;
    let silent = b.engine.aside().answer("why?", &never).await.unwrap_err();
    assert!(
        silent.to_string().contains("ask it in the chat"),
        "{silent}"
    );
    assert!(b.engine.aside().answer("why?", &never).await.is_err());
}

#[tokio::test]
async fn a_chat_that_is_too_long_is_retold() {
    let b = after_one_turn(vec![say("Yes.")]).await;
    let long = json!({"text": "words ".repeat(100_000), "source": "user"});
    let mut engine = b.engine;
    engine.session.append("user_message", long).unwrap();
    let never = CancellationToken::new();
    engine.aside().answer("well?", &never).await.unwrap();
    let seen = b.seen.lock().unwrap();
    let asked = seen.last().unwrap();
    assert!(context::estimate(&asked.messages) < 75_000);
    let Some(Message::User { text, .. }) = asked.messages.last() else {
        panic!("{:?}", asked.messages.len())
    };
    assert!(text.ends_with("well?"));
}
