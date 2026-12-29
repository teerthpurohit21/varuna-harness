use std::path::Path;
use std::sync::Arc;

use crossterm::event::KeyCode::{Backspace, Char, Enter, Esc, Left, Tab, Up};
use crossterm::event::{Event, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc::UnboundedSender;

use super::{Copied, Found, facts};
use crate::cli::chat::tests::{ask, catch_up, chat, hold, press, seen, sure, wait, write};
use crate::cli::chat::{Chat, Did, Seat};
use crate::cli::menu::{Item, Menu};
use crate::cli::question::Asked;
use crate::config::Config;
use crate::engine::{Engine, Options};
use crate::pending::When;
use crate::permissions::{Approval, DenyAll};
use crate::picture;
use crate::protocol::{Attachment, LiveEvent, LiveSink};
use crate::session::SessionStore;
use crate::workspace::{Workspace, real_path, slashed};

const REPORT: &[u8] = include_bytes!("../../tests/pdf/plain.pdf");

/// A project with a picture and a PDF in it.
fn project() -> tempfile::TempDir {
    let project = tempfile::tempdir().unwrap();
    let put = |name: &str, content: &[u8]| {
        std::fs::write(project.path().join(name), content).unwrap();
    };
    put("shot.png", &picture::tests::png(40, 30));
    put("a report.pdf", REPORT);
    put("broken.png", b"\x89PNG\r\n\x1a\nnothing more");
    put("notes.txt", b"hello");
    project
}

async fn chat_in(project: &Path, deny: &str) -> (Chat, UnboundedSender<Event>) {
    let workspace = Workspace::at(project).unwrap();
    let mut config = Config {
        model: Some("ollama/any".into()),
        ..Config::default()
    };
    config.permissions.deny.push(deny.into());
    let engine = Engine::new(Options {
        store: SessionStore::new(workspace.state_dir(), Vec::new()),
        workspace,
        config,
        trusted: true,
        resume: None,
        approver: Arc::new(DenyAll),
        saved: None,
        live: LiveSink::null(),
    });
    let (mut chat, keys) = chat();
    chat.gate = Some(engine.await.unwrap().gate());
    (chat, keys)
}

fn drop_on(keys: &UnboundedSender<Event>, text: &str) {
    keys.send(Event::Paste(text.into())).unwrap();
}

/// Handles everything until a message is sent, or until nothing is being read.
async fn settle(chat: &mut Chat) -> Option<Did> {
    for _ in 0..600 {
        let did = catch_up(chat).await;
        if did.is_some() || chat.reading.texts.is_empty() {
            return did;
        }
    }
    panic!("still reading: {}", seen(chat));
}

#[tokio::test]
async fn a_dropped_picture_becomes_a_label_and_is_listed_below_the_box() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    write(&keys, "look at ");
    drop_on(
        &keys,
        &format!("'{}'", project.path().join("shot.png").display()),
    );
    settle(&mut chat).await;
    write(&keys, "please");
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "look at [Image 1] please");
    let window = seen(&mut chat);
    let (above, below) = window.rsplit_once('╰').unwrap();
    assert!(!above.contains("40×30"));
    assert!(below.contains("Image 1  shot.png  40×30  "), "{window}");
}

#[tokio::test]
async fn a_file_on_another_computer_is_not_looked_at() {
    crate::workspace::AS_ON_WINDOWS.set(true);
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    // Also with one of this computer before it, and named by the user.
    for text in [
        "//elsewhere/share/a.png",
        "shot.png //elsewhere/share/a.png",
    ] {
        drop_on(&keys, text);
        settle(&mut chat).await;
        assert_eq!(chat.input.text().trim(), text);
        let window = seen(&mut chat);
        assert!(
            window.contains("it stays text: a.png: it is on another computer"),
            "{window}"
        );
        press(&keys, Esc);
        chat.input.set("");
    }
}

#[tokio::test]
async fn enter_waits_until_every_file_was_read() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    drop_on(&keys, "shot.png 'a report.pdf'");
    write(&keys, "compare");
    press(&keys, Enter);
    let sent = settle(&mut chat).await;
    let text = "[Image 1] [PDF 1] compare";
    assert_eq!(sent, Some(Did::Sent(text.into())));
    let files = chat.input.files.named_in(text);
    let names: Vec<&str> = files.iter().map(|held| held.file.name.as_str()).collect();
    assert_eq!(names, ["shot.png", "a report.pdf"]);
}

#[tokio::test]
async fn text_that_names_no_picture_goes_out_as_it_is() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    for text in [
        "gone.png",
        "notes.txt",
        "shot.png notes.txt",
        "see @gone.png and @notes.txt",
    ] {
        drop_on(&keys, text);
        press(&keys, Enter);
        assert_eq!(settle(&mut chat).await, Some(Did::Sent(text.into())));
    }
}

#[tokio::test]
async fn a_command_for_the_shell_gets_the_path_and_no_picture() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    write(&keys, "!identify ");
    drop_on(&keys, "shot.png");
    write(&keys, " @shot.png ");
    assert_eq!(settle(&mut chat).await, None);
    assert!(chat.input.is_for_shell());
    assert_eq!(chat.input.text(), "identify shot.png @shot.png ");
    assert!(!seen(&mut chat).contains("40×30"));
    press(&keys, Enter);
    let sent = settle(&mut chat).await;
    let command = "!identify shot.png @shot.png";
    assert!(
        matches!(&sent, Some(Did::Sent(text)) if text.trim_end() == command),
        "{sent:?}"
    );
}

#[tokio::test]
async fn a_named_picture_is_taken_when_the_word_is_finished() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    write(&keys, "why is @shot.png");
    settle(&mut chat).await;
    assert_eq!(chat.input.text(), "why is @shot.png", "it may go on");
    write(&keys, " cut? As in @shot.png.");
    settle(&mut chat).await;
    press(&keys, Enter);
    let text = "why is [Image 1] cut? As in [Image 1].";
    assert_eq!(settle(&mut chat).await, Some(Did::Sent(text.into())));
}

#[tokio::test]
async fn a_picture_with_blanks_in_its_name_can_be_picked_from_the_list() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    chat.names = vec![Item::new("@a report.pdf", "file")];
    write(&keys, "sum up @a");
    press(&keys, Tab);
    settle(&mut chat).await;
    assert_eq!(chat.input.text(), "sum up [PDF 1] ");
}

#[tokio::test]
async fn backspace_takes_a_label_away_whole_and_the_picture_with_it() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    write(&keys, "look ");
    drop_on(&keys, "shot.png");
    settle(&mut chat).await;
    press(&keys, Backspace);
    press(&keys, Backspace);
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "look ");
    assert!(!seen(&mut chat).contains("40×30"));
}

#[tokio::test]
async fn a_file_that_cannot_go_along_stays_text_and_nothing_is_sent() {
    let project = project();
    let folder = real_path(project.path()).unwrap();
    let rule = format!("read({}/shot.png)", slashed(&folder));
    let (mut chat, keys) = chat_in(project.path(), &rule).await;
    for (file, why) in [("broken.png", "it is damaged"), ("shot.png", "rule")] {
        write(&keys, &format!("look at @{file}"));
        press(&keys, Enter);
        assert_eq!(settle(&mut chat).await, None);
        assert_eq!(chat.input.text(), format!("look at @{file}"));
        let window = seen(&mut chat);
        let told = format!("not attached, so it stays text: {file}: ");
        let told = window.split_once(&told).map(|(_, why)| why);
        assert!(told.is_some_and(|told| told.contains(why)), "{window}");
        press(&keys, Enter);
        let sent = settle(&mut chat).await;
        assert_eq!(
            sent,
            Some(Did::Sent(format!("look at @{file}"))),
            "sent all the same"
        );
    }
}

#[tokio::test]
async fn escape_stops_the_reading_and_not_the_work() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    chat.busy = true;
    write(&keys, "look at @shot.png");
    catch_up(&mut chat).await;
    let (read, reading) = tokio::sync::oneshot::channel();
    let reading = async { reading.await.unwrap() };
    chat.reading.files.push(Box::pin(reading));
    chat.reading
        .texts
        .push(("@shot.png".into(), "shot.png".into()));
    assert!(seen(&mut chat).contains("reading shot.png"));
    press(&keys, Enter);
    press(&keys, Esc);
    assert_eq!(catch_up(&mut chat).await, None);
    assert!(!seen(&mut chat).contains("reading shot.png"));
    let late = read.send(("@shot.png".into(), Found::Nothing));
    assert!(late.is_err(), "it is still being read");
    press(&keys, Enter);
    let sent = catch_up(&mut chat).await;
    assert_eq!(sent, Some(Did::Sent("look at @shot.png".into())));
}

#[tokio::test]
async fn a_message_kept_for_later_waits_for_its_picture_too() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    chat.busy = true;
    write(&keys, "then @shot.png");
    hold(&keys, Char('x'), KeyModifiers::CONTROL);
    press(&keys, Enter);
    let kept = settle(&mut chat).await;
    assert_eq!(kept, Some(Did::Kept("then [Image 1]".into())));
}

#[tokio::test]
async fn the_chat_shows_what_came_with_a_message_and_a_click_opens_our_copy() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    drop_on(&keys, "shot.png");
    press(&keys, Enter);
    let Some(Did::Sent(message)) = settle(&mut chat).await else {
        panic!("not sent");
    };
    let held = chat.input.files.named_in(&message).remove(0);
    chat.echo(&message);
    let click = |chat: &mut Chat, below: usize| {
        let window = seen(chat);
        let mut lines = window.lines();
        let row = lines.position(|line| line.contains("40×30")).unwrap() + below;
        for kind in [MouseEventKind::Down, MouseEventKind::Up] {
            let event = MouseEvent {
                kind: kind(MouseButton::Left),
                column: 5,
                row: u16::try_from(row).unwrap(),
                modifiers: KeyModifiers::NONE,
            };
            keys.send(Event::Mouse(event)).unwrap();
        }
    };
    click(&mut chat, 0);
    catch_up(&mut chat).await;
    assert!(
        seen(&mut chat).contains("not here any more"),
        "it is not in the store yet"
    );

    let workspace = Workspace::at(project.path()).unwrap();
    let store = SessionStore::new(workspace.state_dir(), Vec::new());
    let session = store.create().unwrap();
    session.put_media(&held.content.unwrap()).unwrap();
    chat.hint = None;
    click(&mut chat, 2);
    catch_up(&mut chat).await;
    assert!(!seen(&mut chat).contains("opening"), "an empty row");
    click(&mut chat, 0);
    catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("opening shot.png"));
}

/// Whoever opened a list does not know what to do with a message.
#[tokio::test]
async fn a_message_that_waits_for_a_file_is_not_sent_into_a_list() {
    let project = project();
    let (mut chat, _keys) = chat_in(project.path(), "").await;
    chat.input.set("why @shot.png");
    assert_eq!(chat.send(false), None);
    chat.show_menu("a list", Menu::new(vec![Item::new("one", "")], 0));
    for _ in 0..5 {
        assert_eq!(catch_up(&mut chat).await, None);
    }
    chat.close_menu();
    let sent = settle(&mut chat).await;
    assert_eq!(sent, Some(Did::Sent("why [Image 1]".into())));
}

#[tokio::test]
async fn a_file_that_was_not_sent_yet_is_known() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    drop_on(&keys, "shot.png");
    settle(&mut chat).await;
    assert_eq!(chat.waiting_file().as_deref(), Some("[Image 1]"));
    chat.input.set("");
    assert_eq!(chat.waiting_file(), None);
    chat.pending.add("like [Image 1]", When::Afterwards);
    assert_eq!(chat.waiting_file().as_deref(), Some("[Image 1]"));
}

#[tokio::test]
async fn a_message_read_in_the_middle_of_work_shows_its_files_too() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    drop_on(&keys, "shot.png");
    settle(&mut chat).await;
    let files = chat.input.files.named_in("[Image 1]");
    chat.take(&LiveEvent::Message {
        text: "[Image 1] instead".into(),
        events: 3,
        files: files.into_iter().map(|held| held.file).collect(),
    });
    chat.input.set("");
    assert!(seen(&mut chat).contains("Image 1  shot.png  40×30"));
}

#[test]
fn the_facts_about_a_file_are_short() {
    let mut file = Attachment {
        name: "a\u{1b}[2J.pdf".into(),
        bytes: 1_250_000,
        pages: 12,
        ..Attachment::default()
    };
    assert_eq!(facts(&file), "a.pdf  12 pages  1.2 MB");
    (file.pages, file.bytes) = (0, 980);
    assert_eq!(facts(&file), "a.pdf  980 B");
}

/// Words before it make the box hear what is typed, and a question that has just come takes no answer.
#[tokio::test]
async fn a_picture_dropped_on_a_question_of_the_chat_is_no_answer_and_is_there_after_it() {
    for (hasty, words) in [
        (true, ""),
        (false, ""),
        (true, "look at "),
        (false, "look at "),
    ] {
        let project = project();
        let path = project.path().join("shot.png");
        let (mut chat, keys) = chat_in(project.path(), "").await;
        chat.seat = Seat::Asked(Box::new(Asked::by_chat(sure())));
        catch_up(&mut chat).await;
        if !hasty {
            wait(&mut chat);
        }
        write(&keys, words);
        drop_on(&keys, &path.to_string_lossy());
        for _ in 0..5 {
            assert_eq!(catch_up(&mut chat).await, None, "{hasty} {words}");
        }
        assert!(matches!(chat.seat, Seat::Asked(_)), "{hasty} {words}");
        assert!(chat.input.text().ends_with("shot.png"));
        assert!(seen(&mut chat).contains("waits in the box"));
        wait(&mut chat);
        press(&keys, Esc);
        let told = catch_up(&mut chat).await;
        assert!(matches!(told, Some(Did::Told(_))), "{told:?}");
        assert_eq!(settle(&mut chat).await, None);
        assert_eq!(chat.input.text(), format!("{words}[Image 1] "));
    }
}

#[tokio::test]
async fn a_picture_dropped_on_the_question_of_an_agent_is_no_answer_to_it() {
    for hasty in [true, false] {
        let project = project();
        let path = project.path().join("shot.png");
        let (mut chat, keys) = chat_in(project.path(), "").await;
        let answer = ask(&chat);
        catch_up(&mut chat).await;
        if !hasty {
            wait(&mut chat);
        }
        drop_on(&keys, &path.to_string_lossy());
        for _ in 0..5 {
            assert_eq!(catch_up(&mut chat).await, None);
        }
        assert!(!answer.is_finished());
        // Later it is in the line that says what to do instead, where words go too.
        let told = if hasty {
            "waits in the box"
        } else {
            "shot.png"
        };
        assert!(seen(&mut chat).contains(told), "{told}");
        assert_eq!(chat.input.text().is_empty(), !hasty);
        // The first leaves that line, the next one opens it again, and enter alone says no.
        let no = [Esc, Esc, Enter];
        for key in no.into_iter().skip(usize::from(hasty)) {
            wait(&mut chat);
            press(&keys, key);
            catch_up(&mut chat).await;
        }
        settle(&mut chat).await;
        assert!(matches!(answer.await.unwrap(), Approval::Deny(_)));
        assert_eq!(
            chat.input.files.named_in(chat.input.text()).len(),
            usize::from(hasty)
        );
    }
}

#[tokio::test]
async fn a_copied_picture_comes_to_the_cursor_and_goes_out_with_the_message() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    write(&keys, "why  so?");
    (0..4).for_each(|_| press(&keys, Left));
    catch_up(&mut chat).await;
    let picture = picture::tests::png(40, 30);
    chat.take_copied(async { Ok(Copied::Picture(picture)) });
    press(&keys, Enter);
    let sent = settle(&mut chat).await;
    assert_eq!(sent, Some(Did::Sent("why [Image 1]  so?".into())));
    let held = chat.input.files.named_in("[Image 1]").remove(0);
    assert_eq!((held.file.width, held.file.height), (40, 30));
    press(&keys, Up);
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "why (a pasted picture)  so?");
}

#[tokio::test]
async fn a_command_for_the_shell_takes_only_copied_text() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    write(&keys, "!cat ");
    catch_up(&mut chat).await;
    let picture = picture::tests::png(40, 30);
    chat.take_copied(async { Ok(Copied::Picture(picture)) });
    assert_eq!(settle(&mut chat).await, None);
    assert!(seen(&mut chat).contains("only text"));
    chat.take_copied(async { Ok(Copied::Text("shot.png".into())) });
    assert_eq!(settle(&mut chat).await, None);
    assert_eq!(chat.input.text(), "cat shot.png");
}

/// A file that was copied in a file manager comes as its path.
#[tokio::test]
async fn copied_text_is_pasted_and_a_path_in_it_becomes_a_label() {
    for (copied, pasted) in [("grün\r\nblau", "grün\nblau"), ("shot.png", "[Image 1] ")] {
        let project = project();
        let (mut chat, _keys) = chat_in(project.path(), "").await;
        chat.take_copied(async move { Ok(Copied::Text(copied.into())) });
        assert_eq!(settle(&mut chat).await, None);
        assert_eq!(chat.input.text(), pasted);
    }
}

#[tokio::test]
async fn what_cannot_be_pasted_is_said_and_the_message_stays() {
    let damaged = Copied::Picture(b"\x89PNG\r\n\x1a\nnothing more".to_vec());
    for (copied, told) in [
        (
            Err("to paste pictures, install xclip".into()),
            "install xclip",
        ),
        (Ok(Copied::Nothing), "nothing was copied"),
        (Ok(damaged), "what you copied: it is damaged"),
    ] {
        let project = project();
        let (mut chat, keys) = chat_in(project.path(), "").await;
        write(&keys, "why?");
        catch_up(&mut chat).await;
        chat.take_copied(async { copied });
        press(&keys, Enter);
        assert_eq!(settle(&mut chat).await, None);
        assert!(seen(&mut chat).contains(told), "{told}");
        assert_eq!(chat.input.text(), "why?");
    }
}

/// Also what older versions of the Windows Terminal send. The clipboard of whoever runs the tests is not
/// looked at.
#[tokio::test]
async fn every_way_to_paste_asks_for_what_was_copied() {
    let key = |modifiers| Event::Key(KeyEvent::new(Char('v'), modifiers));
    for way in [
        key(KeyModifiers::CONTROL),
        key(KeyModifiers::ALT),
        Event::Paste(String::new()),
    ] {
        let (mut chat, keys) = chat();
        keys.send(way.clone()).unwrap();
        settle(&mut chat).await;
        assert!(seen(&mut chat).contains("not in a test"), "{way:?}");
    }
}

#[tokio::test]
async fn a_picture_copied_during_a_question_is_no_answer_and_is_there_after_it() {
    let project = project();
    let (mut chat, keys) = chat_in(project.path(), "").await;
    chat.seat = Seat::Asked(Box::new(Asked::by_chat(sure())));
    wait(&mut chat);
    let picture = picture::tests::png(40, 30);
    chat.take_copied(async { Ok(Copied::Picture(picture)) });
    for _ in 0..5 {
        assert_eq!(catch_up(&mut chat).await, None);
    }
    press(&keys, Esc);
    assert!(matches!(catch_up(&mut chat).await, Some(Did::Told(_))));
    settle(&mut chat).await;
    assert_eq!(chat.input.text(), "[Image 1] ");
}

/// A key for a provider must not end up in the box.
#[tokio::test]
async fn in_a_line_of_a_question_the_terminal_pastes() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    write(&keys, "add tests first");
    hold(&keys, Char('v'), KeyModifiers::CONTROL);
    catch_up(&mut chat).await;
    assert!(chat.reading.texts.is_empty());
    assert!(seen(&mut chat).contains("ctrl-shift-v"));
    assert!(!answer.is_finished());
}
