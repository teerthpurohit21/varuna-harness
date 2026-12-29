//! Pictures in a conversation, against a scripted model.

use async_trait::async_trait;

use super::tests::{
    Script, assert_ledger_closed, bench, call, calls, fails, order, say, test_config,
};
use super::*;
use crate::BackendErrorKind::InvalidRequest;
use crate::media::Media;

fn look(names: &[&str]) -> Script {
    let paths: Vec<_> = names
        .iter()
        .map(|name| ("read", json!({"path": name})))
        .collect();
    calls(&paths)
}

/// What the box does with a file that the user drops on it. Returns the label.
fn drop_in(engine: &Engine, name: &str) -> String {
    let (width, height) = (40 + u32::from(name.as_bytes()[0] - b'0'), 30);
    let media = Media {
        name: name.into(),
        bytes: crate::picture::tests::png(width, height),
        mime: "image/png",
        original: (width, height),
        width,
        height,
        ..Media::default()
    };
    format!("[{}]", engine.files.add(media, name))
}

/// The text of the last message of the user, and how many pictures went along with all of it.
fn asked(request: &Request) -> (&str, usize) {
    let said = request.messages.iter().rev();
    let mut said = said.filter_map(|message| match message {
        Message::User { text, .. } => Some(&text[..]),
        _ => None,
    });
    (said.next().unwrap(), request.media.len())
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
    let line = media::attached_lines(&b.engine.attached, None, Some(b.engine.session.store()));
    let path = line.split_once("It is this file: ").unwrap().1;
    assert!(std::path::Path::new(path).is_absolute());
    assert!(crate::picture::is_picture(&std::fs::read(path).unwrap()));
}

#[tokio::test]
async fn the_file_of_the_user_outlives_a_summary() {
    // The first answer fills the window, so the second question is asked after a summary.
    let long = "word ".repeat(80_000);
    let script = vec![say(&long), say("## Objective\nx"), say("Seen.")];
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

#[tokio::test]
async fn only_a_file_whose_label_is_in_the_message_goes_along() {
    let mut b = bench(test_config(), vec![say("Seen."), say("Again.")], vec![]).await;
    let never = CancellationToken::new();
    let (first, second) = (drop_in(&b.engine, "1.png"), drop_in(&b.engine, "2.png"));
    assert_eq!((&first[..], &second[..]), ("[Image 1]", "[Image 2]"));
    b.engine
        .turn("why is [Image 2] cut?", &never)
        .await
        .unwrap();
    b.engine.turn("and now?", &never).await.unwrap();
    {
        let seen = b.seen.lock().unwrap();
        let text = "why is [Image 2] cut?\n\n[Image 2 is 2.png, 42x30]";
        assert_eq!(asked(&seen[0]), (text, 1));
        assert_eq!(asked(&seen[1]), ("and now?", 1), "it stays in the history");
    }
    // Opened again: the same conversation, and the numbers go on.
    let labels = b.engine.labelled().into_iter().map(|file| file.label);
    assert_eq!(labels.collect::<Vec<_>>(), ["Image 2"]);
    let again = rebuild(&b.engine.session.now().events);
    assert_eq!(format!("{again:?}"), format!("{:?}", b.engine.messages));
}

/// A plan or a skill has words that the user did not write.
#[tokio::test]
async fn a_label_counts_only_in_what_the_user_typed() {
    let mut b = bench(test_config(), vec![say("Done.")], vec![]).await;
    drop_in(&b.engine, "1.png");
    b.engine.typed = Some("/approve".into());
    let never = CancellationToken::new();
    b.engine
        .turn("The plan: look at [Image 1]", &never)
        .await
        .unwrap();
    let seen = b.seen.lock().unwrap();
    assert_eq!(asked(&seen[0]), ("The plan: look at [Image 1]", 0));
}

#[test]
fn each_agent_gets_the_files_that_its_part_names() {
    let file = |label: &str| {
        let file = Attachment {
            label: label.into(),
            ..Attachment::default()
        };
        (format!("[{label} is x]"), file)
    };
    let all = [file("Image 1"), file("Image 2"), file("")];
    let lines = |task| media::attached_lines(&all, task, None);
    assert_eq!(
        lines(Some("use [Image 2]")),
        "\n\n[Image 2 is x]\n\n[ is x]"
    );
    assert_eq!(lines(None).matches(" is x]").count(), 3);
}

#[tokio::test]
async fn each_agent_gets_the_pictures_that_its_part_names() {
    let b = bench(test_config(), vec![], vec![]).await;
    let labels = ["1.png", "2.png"].map(|name| drop_in(&b.engine, name));
    let (files, store) = (&b.engine.files, b.engine.session.store());
    let attached = media::named_in(&labels.join(" "), files, store).unwrap();
    let pictures = |task| media::enclosed(&attached, task, store);
    let [second] = &pictures("use [Image 2]")[..] else {
        panic!("one is named")
    };
    assert_eq!(second.path, store.media_path(&attached[1].1));
    assert!(pictures("use none").is_empty());
}

/// Has lost its conversation, then breaks the checks, and then does what it should.
#[derive(Default)]
struct Looking {
    seen: Mutex<Vec<Delegation>>,
}

#[async_trait]
impl AgentBackend for Looking {
    fn id(&self) -> &str {
        "claude"
    }
    fn family(&self) -> &str {
        "test"
    }
    fn available(&self) -> bool {
        true
    }
    async fn run(
        &self,
        task: Delegation,
        _: LiveSink,
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        let start = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(task.clone());
            seen.len()
        };
        let text = if start == 3 { "good" } else { "bad" };
        std::fs::write(task.workdir.join("b.txt"), text)?;
        let is_lost = start == 1;
        Ok(DelegationResult {
            agent: "claude".into(),
            status: match is_lost {
                true => DelegateStatus::Failed,
                false => DelegateStatus::Completed,
            },
            summary: "done".into(),
            session_ref: Some("s".into()),
            usage: None,
            exit_code: Some(0),
            trace_path: None,
            lost: is_lost,
        })
    }
}

#[tokio::test]
async fn an_agent_gets_the_pictures_once_in_each_conversation() {
    let mut config = test_config();
    config.verify.test = Some("grep good b.txt".into());
    config.permissions.allow = vec!["agent".into()];
    let mut b = bench(config, vec![], vec![]).await;
    let picture = b.dir.path().join("1.png");
    std::fs::write(&picture, crate::picture::tests::png(40, 30)).unwrap();
    let report = b.dir.path().join("a.pdf");
    std::fs::write(&report, include_bytes!("../../tests/pdf/plain.pdf")).unwrap();
    let never = CancellationToken::new();
    let files = [picture, report];
    b.engine.attach_files(&files, &never).await.unwrap();
    b.engine
        .agent_sessions
        .insert("claude".into(), "old".into());
    let agent = Arc::new(Looking::default());
    let work = b
        .engine
        .work_of(agent.clone(), order("claude", "look"), &never);
    assert_eq!(work.await.unwrap().checks, Status::Passed);
    let seen = agent.seen.lock().unwrap();
    let counts = seen.iter().map(|task| task.pictures().count());
    assert_eq!(counts.collect::<Vec<_>>(), [1, 1, 0], "a PDF is only named");
    assert!(seen.iter().all(|task| task.enclosed.len() == 2));
    let picture = seen[0].pictures().next().unwrap();
    assert_eq!(picture.mime, "image/png");
    assert!(crate::picture::is_picture(
        &std::fs::read(&picture.path).unwrap()
    ));
}
