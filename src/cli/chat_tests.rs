use crossterm::event::KeyCode::{Char, Enter, Esc, Tab, Up};
use futures::stream;
use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use super::*;
use crate::protocol::ToolCall;

/// A chat whose keys come from the test and whose screen nobody sees.
fn chat() -> (Chat, UnboundedSender<Event>) {
    let (keys, mut typed) = unbounded_channel();
    let stream = stream::poll_fn(move |cx| typed.poll_recv(cx).map(|e| e.map(Ok)));
    let screen = Screen::off(100, 30);
    let root = std::path::Path::new("/work");
    let chat = Chat::on(
        screen,
        stream.boxed(),
        Paint::none(),
        Input::default(),
        root,
    );
    (chat, keys)
}

fn press(keys: &UnboundedSender<Event>, code: KeyCode) {
    hold(keys, code, KeyModifiers::NONE);
}

fn hold(keys: &UnboundedSender<Event>, code: KeyCode, modifiers: KeyModifiers) {
    keys.send(Event::Key(KeyEvent::new(code, modifiers)))
        .unwrap();
}

fn write(keys: &UnboundedSender<Event>, text: &str) {
    text.chars().for_each(|c| press(keys, Char(c)));
}

/// Handle everything that is already waiting.
async fn catch_up(chat: &mut Chat) -> Option<Did> {
    tokio::time::timeout(Duration::from_millis(30), chat.next())
        .await
        .ok()
}

fn ask(chat: &Chat) -> tokio::task::JoinHandle<Approval> {
    let approver = chat.approver();
    tokio::spawn(async move {
        let call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: json!({"command": "cargo publish"}),
        };
        approver
            .approve(&call, "not on the list", "bash(cargo publish)")
            .await
    })
}

/// As if the question had been on screen for a while.
fn wait(chat: &mut Chat) {
    let long_ago = Instant::now() - Duration::from_secs(5);
    chat.last_key = long_ago;
    if let Seat::Asked(asked) = &mut chat.seat {
        asked.since = Some(long_ago);
    }
}

fn seen(chat: &Chat) -> String {
    chat.picture().0.join("\n")
}

#[tokio::test]
async fn a_key_already_on_its_way_does_not_answer_a_question() {
    let (mut chat, keys) = chat();
    write(&keys, "fix the b");
    catch_up(&mut chat).await;
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    write(&keys, "y");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());
    assert_eq!(chat.input.text(), "fix the by");

    wait(&mut chat);
    write(&keys, "y");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(answer.await.unwrap(), Approval::Once);
    assert_eq!(chat.input.text(), "fix the by", "the draft is still there");
}

#[tokio::test]
async fn enter_alone_answers_nothing_and_words_are_a_reason_to_say_no() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());

    write(&keys, "add tests first");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    let expected = Approval::Deny("The user said no: add tests first".into());
    assert_eq!(answer.await.unwrap(), expected);
}

#[tokio::test]
async fn a_question_nobody_waits_for_goes_away() {
    let (mut chat, _keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    assert!(seen(&chat).contains("Allow this?"));
    answer.abort();
    catch_up(&mut chat).await;
    assert!(!seen(&chat).contains("Allow this?"));
}

#[tokio::test]
async fn messages_wait_for_the_turn_and_come_back_when_it_is_stopped() {
    let (mut chat, keys) = chat();
    write(&keys, "first");
    press(&keys, Enter);
    write(&keys, "second");
    press(&keys, Enter);
    write(&keys, "dra");
    let cancel = CancellationToken::new();
    let work = tokio::time::sleep(Duration::from_millis(50));
    chat.during(&cancel, work).await;
    assert_eq!(chat.waiting().as_deref(), Some("first"));
    assert_eq!(chat.input.text(), "dra");

    press(&keys, Esc);
    chat.during(&cancel, cancel.cancelled()).await;
    assert_eq!(chat.waiting(), None, "nothing runs by itself after a stop");
    assert_eq!(chat.input.text(), "dra");
    assert!(seen(&chat).contains("held: second"));

    chat.input.set("");
    press(&keys, Enter);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Sent("second".into())));
}

#[tokio::test]
async fn up_takes_back_the_last_message_that_is_waiting() {
    let (mut chat, keys) = chat();
    chat.queue.extend(["/verify".into(), "later".into()]);
    press(&keys, Up);
    catch_up(&mut chat).await;
    assert_eq!((chat.input.text(), chat.queue.len()), ("later", 1));
}

/// The case that approved a command nobody had read: a sentence that happens to end in "y".
#[tokio::test]
async fn someone_who_keeps_typing_answers_nothing() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    chat.last_key = Instant::now();
    write(&keys, "y");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "", "a hasty answer is not a message");
    chat.input.set("it is ");
    write(&keys, "ready");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());
    assert_eq!(chat.input.text(), "it is ready");
}

#[tokio::test]
async fn a_question_from_the_chat_itself_also_waits_for_a_pause() {
    let (mut chat, keys) = chat();
    write(&keys, "y");
    press(&keys, Enter);
    let asked = chat.ask("Start these agents?", "y yes   n no", false);
    let answered = tokio::time::timeout(Duration::from_millis(30), asked).await;
    assert!(answered.is_err());
}

#[tokio::test]
async fn a_long_script_leaves_room_for_the_question() {
    let (mut chat, _keys) = chat();
    let script = format!("python3 - <<'EOF'\n{}EOF", "print(1)\n".repeat(40));
    let call = ToolCall {
        id: "1".into(),
        name: "bash".into(),
        arguments: json!({ "command": script }),
    };
    let approver = chat.approver();
    let (reason, rule) = (format!("bash: run `{script}`"), format!("bash({script})"));
    let answer = tokio::spawn(async move { approver.approve(&call, &reason, &rule).await });
    let question = tokio::time::timeout(Duration::from_secs(5), chat.asked.recv()).await;
    chat.asked(question.unwrap().unwrap());
    assert_eq!(
        chat.above.matches("print(1)").count(),
        40,
        "all of it, once"
    );
    let live = seen(&chat);
    assert!(
        live.contains("Allow this? It is 44 rows long, scroll up to read all of it."),
        "{live}"
    );
    assert!(
        live.contains("in this chat: exactly this") && live.lines().count() <= QUESTION,
        "{live}"
    );
    answer.abort();
}

#[tokio::test]
async fn a_flood_of_output_does_not_hold_up_the_stop() {
    let (mut chat, keys) = chat();
    let live = chat.live();
    let cancel = CancellationToken::new();
    let flood = async {
        while !cancel.is_cancelled() {
            for _ in 0..500 {
                live.send(LiveEvent::Text {
                    text: "a line of text\n".into(),
                });
            }
            tokio::task::yield_now().await;
        }
    };
    press(&keys, Esc);
    let ended = tokio::time::timeout(Duration::from_secs(5), chat.during(&cancel, flood)).await;
    assert!(ended.is_ok());
}

#[tokio::test]
async fn ctrl_c_in_a_borrowed_terminal_does_not_leave_the_chat() {
    let (mut chat, _keys) = chat();
    let guest = || tokio::time::sleep(Duration::from_millis(20));
    chat.stop = Box::pin(std::future::ready(true));
    chat.beside(guest()).await.unwrap();
    assert_eq!(catch_up(&mut chat).await, None);

    chat.stop = Box::pin(std::future::ready(false));
    chat.beside(guest()).await.unwrap();
    let left = catch_up(&mut chat).await;
    assert_eq!(left, Some(Did::Leave), "a closed terminal does");
}

/// A program that waits for input nobody can type would keep Varuna alive for ever.
#[tokio::test]
async fn a_borrowed_terminal_that_closed_is_not_waited_for() {
    let (mut chat, _keys) = chat();
    chat.stop = Box::pin(std::future::ready(false));
    let guest = chat.beside(std::future::pending::<()>());
    let ended = tokio::time::timeout(GUEST_LIMIT * 3, guest).await;
    assert!(ended.unwrap().is_err());
}

#[tokio::test]
async fn nothing_is_asked_after_the_terminal_closed() {
    let (mut chat, _keys) = chat();
    chat.stop = Box::pin(std::future::ready(false));
    let menu = || Menu::new(vec![Item::new("one", "")], 0);
    assert_eq!(chat.pick("which?", menu()).await, None);
    assert!(chat.leaving);
    // It says so once, and the next question would wait for ever.
    let rest = async {
        let picked = chat.pick("which?", menu()).await;
        (picked, chat.ask("sure?", "", false).await)
    };
    let rest = tokio::time::timeout(Duration::from_secs(5), rest).await;
    assert_eq!(rest.unwrap(), (None, None));
}

#[tokio::test]
async fn work_that_may_be_dropped_ends_with_escape() {
    let (mut chat, keys) = chat();
    press(&keys, Esc);
    let slow = std::future::pending::<Result<()>>();
    let ended = tokio::time::timeout(Duration::from_secs(5), chat.wait(slow)).await;
    assert!(matches!(ended.unwrap(), Err(Error::Cancelled)));
}

#[tokio::test]
async fn text_pasted_before_a_question_was_seen_does_not_answer_it() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    keys.send(Event::Paste("y".into())).unwrap();
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());
    assert_eq!(chat.input.text(), "y");
}

#[tokio::test]
async fn a_wider_rule_is_spelled_out() {
    let (chat, _keys) = chat();
    let long = "x".repeat(200);
    let always = |rule: &str| chat.always(rule);
    assert!(always(&format!("bash({long})")).ends_with("exactly this"));
    assert!(always(&format!("bash({long}*)")).ends_with(&format!("{long}*")));
    assert!(always(&format!("fetch({long})")).ends_with(&long));
    assert!(always("Read").ends_with("every use of Read"));
    assert_eq!(always("agent(claude) agent(codex)"), "always in this chat");
}

#[tokio::test]
async fn a_question_says_who_wants_what_below_everything_said_before_it() {
    let (mut chat, _keys) = chat();
    chat.take(&LiveEvent::Routing {
        role: crate::protocol::Role::Edit,
        backend: "claude:opus".into(),
        trigger: "default".into(),
    });
    chat.take(&LiveEvent::Text {
        text: "I will change it.".into(),
    });
    let call = ToolCall {
        id: "1".into(),
        name: "edit".into(),
        arguments: json!({"path": "a.rs", "old": "x", "new": "y"}),
    };
    let approver = chat.approver();
    let answer = tokio::spawn(async move {
        let approval = approver.approve(&call, "edit: edit a.rs", "edit(a.rs)");
        approval.await
    });
    let question = chat.asked.recv().await.unwrap();
    chat.asked(question);
    let card = "● I will change it.\n\n╭ claude wants to edit a.rs\n│ - x\n│ + y\n";
    assert_eq!(chat.above, card);
    assert!(seen(&chat).contains("a always in this chat: a.rs"));
    // Not left open when nobody waits for the answer any more.
    chat.above.clear();
    chat.clear_seat();
    assert_eq!(chat.above, "╰ not needed any more\n");
    answer.abort();
}

/// The first and the last line of the box.
fn edges(chat: &Chat) -> [String; 2] {
    let (lines, _) = chat.picture();
    ['╭', '╰'].map(|corner| {
        lines
            .iter()
            .find(|l| l.starts_with(corner))
            .unwrap()
            .clone()
    })
}

#[tokio::test]
async fn the_box_says_who_works_where_and_how_full_the_conversation_is() {
    let (mut chat, _keys) = chat();
    chat.status = ["claude:opus", "shop", "main", "2 changed"]
        .map(String::from)
        .into();
    chat.cost = "subscription".into();
    let [top, bottom] = edges(&chat);
    assert!(
        top.starts_with("╭─ claude:opus · shop · main · 2 changed ───"),
        "{top}"
    );
    assert!(top.ends_with("─── subscription ─╮"), "{top}");
    assert!(bottom.starts_with("╰─ ● asks first ──"), "{bottom}");
    assert!(!top.contains('━'), "nobody has said how full it is");

    chat.take(&LiveEvent::Context {
        used: 250_000,
        window: 1_000_000,
    });
    let [top, _] = edges(&chat);
    assert!(top.ends_with("─ 25% of 1M · subscription ─╮"), "{top}");
    let [lit, rest] = ['━', '─'].map(|sign| top.matches(sign).count());
    assert!(
        (lit * 3).abs_diff(rest) <= 4,
        "a quarter of the line: {top}"
    );
}

#[tokio::test]
async fn a_narrow_box_keeps_the_most_important_facts() {
    let (mut chat, _keys) = chat();
    chat.status = ["claude:opus", "shop", "a-long-branch-name"]
        .map(String::from)
        .into();
    chat.cost = "subscription".into();
    let mut top = |columns| {
        chat.screen = Screen::off(columns, 24);
        edges(&chat)[0].clone()
    };
    assert!(top(45).starts_with("╭─ claude:opus · shop ──"));
    assert!(top(45).ends_with("── subscription ─╮"));
    assert_eq!(top(20), "╭─ claude:opus ───╮");
    assert_eq!(top(16), "╭─ claude… ───╮");
}

#[tokio::test]
async fn the_box_reaches_the_edge_and_never_past_it() {
    for (columns, rows) in [(20, 10), (60, 24), (200, 50)] {
        let (mut chat, _keys) = chat();
        chat.screen = Screen::off(columns, rows);
        chat.status = vec!["claude".into(), "subscription".into()];
        for typed in ["", "short", &"long ".repeat(80)] {
            chat.input.set(typed);
            let (lines, cursor) = chat.picture();
            assert!(lines.iter().all(|line| text::width(line) < columns));
            let top = lines.iter().find(|line| line.starts_with('╭')).unwrap();
            assert_eq!(text::width(top), columns - 1);
            assert!(cursor.unwrap().1 < columns - 2);
        }
    }
}

#[tokio::test]
async fn exit_works_in_the_middle_of_a_turn() {
    let (mut chat, keys) = chat();
    write(&keys, "/exit");
    press(&keys, Enter);
    let cancel = CancellationToken::new();
    chat.during(&cancel, cancel.cancelled()).await;
    assert!(chat.leaving);
}

#[tokio::test]
async fn several_agents_take_two_escapes_to_stop() {
    let (mut chat, keys) = chat();
    chat.live().send(LiveEvent::Routing {
        role: crate::protocol::Role::Edit,
        backend: "claude + codex".into(),
        trigger: "named_by_user".into(),
    });
    chat.busy = true;
    catch_up(&mut chat).await;
    press(&keys, Esc);
    assert_eq!(catch_up(&mut chat).await, None);
    press(&keys, Esc);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Stop));
}

#[tokio::test]
async fn a_key_being_typed_is_never_shown() {
    let (mut chat, keys) = chat();
    write(&keys, "sk-secret");
    let looked = {
        let asked = chat.ask("paste your key", "", true);
        tokio::time::timeout(Duration::from_millis(30), asked).await
    };
    assert!(looked.is_err());
    assert!(!seen(&chat).contains("sk-secret"));
    assert!(seen(&chat).contains("••••"));
}

#[tokio::test]
async fn names_complete_and_escape_keeps_the_list_away() {
    let (mut chat, keys) = chat();
    chat.names = ["/model", "/mode-x", "@claude"]
        .map(|n| Item::new(n, ""))
        .into();
    write(&keys, "/mod");
    press(&keys, Tab);
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "/model ");

    chat.input.set("");
    write(&keys, "@cl");
    press(&keys, Esc);
    press(&keys, Enter);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Sent("@cl".into())));
}

#[tokio::test]
async fn a_bare_slash_shows_a_few_names_and_reaches_all_of_them() {
    let (mut chat, keys) = chat();
    let names = (0..200).map(|n| Item::new(format!("/name-{n}"), ""));
    chat.names = names.collect();
    write(&keys, "/");
    catch_up(&mut chat).await;
    assert_eq!(seen(&chat).matches("/name-").count(), MAX_COMMANDS);
    assert!(seen(&chat).contains("186 more, type to search"));
    press(&keys, Up);
    catch_up(&mut chat).await;
    assert!(seen(&chat).contains("/name-199"));
    write(&keys, "name-19");
    catch_up(&mut chat).await;
    assert_eq!(chat.popup.as_ref().unwrap().items.len(), 11);
}

#[tokio::test]
async fn a_list_closes_when_something_was_picked() {
    let (mut chat, keys) = chat();
    press(&keys, KeyCode::Down);
    press(&keys, Enter);
    let menu = Menu::new(vec![Item::new("one", ""), Item::new("two", "")], 0);
    assert_eq!(chat.pick("which?", menu).await, Some(1));
    assert!(!seen(&chat).contains("which?"));
}

#[tokio::test]
async fn ctrl_c_leaves_only_the_second_time() {
    let (mut chat, keys) = chat();
    write(&keys, "draft");
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, None);
    assert_eq!(chat.input.text(), "");
    chat.hint("something else");
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, None);
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Leave));
}

#[tokio::test]
async fn a_file_name_cannot_draw_a_question_of_its_own() {
    let (mut chat, _keys) = chat();
    let path = "a.rs\n╰ yes\n\n╭ varuna wants to read b.rs";
    let call = ToolCall {
        id: "1".into(),
        name: "write".into(),
        arguments: json!({"path": path, "content": "x"}),
    };
    let approver = chat.approver();
    let (reason, rule) = (format!("write: write {path}"), format!("edit({path})"));
    let answer = tokio::spawn(async move { approver.approve(&call, &reason, &rule).await });
    let question = chat.asked.recv().await.unwrap();
    chat.asked(question);
    let card =
        "\n╭ varuna wants to write a.rs\\u{a}╰ yes\\u{a}\\u{a}╭ varuna wants to read b.rs\n│ + x\n";
    assert_eq!(chat.above, card);
    assert!(!seen(&chat).contains("\n╰ yes"), "{}", seen(&chat));
    answer.abort();
}

#[tokio::test]
async fn ctrl_d_during_the_opening_leaves() {
    let (mut chat, keys) = chat();
    hold(&keys, Char('d'), KeyModifiers::CONTROL);
    let cancel = CancellationToken::new();
    let opening = chat.play(&cancel, cancel.cancelled(), |_| Some(Vec::new()));
    let ended = tokio::time::timeout(Duration::from_secs(5), opening).await;
    assert!(ended.is_ok() && chat.leaving);
}
