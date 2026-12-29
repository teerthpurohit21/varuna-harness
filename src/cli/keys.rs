//! What the user types, and what the user pastes.

use std::collections::VecDeque;
use std::io::{IsTerminal, Result, stdin};
use std::task::Poll;
use std::time::Duration;

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::stream::{BoxStream, Stream, StreamExt};
use tokio::time::timeout;

pub type Keys = BoxStream<'static, Result<Event>>;

/// Nobody types two keys this fast.
const TOGETHER: Duration = Duration::from_millis(10);

/// Ends when the terminal is gone.
pub fn keys() -> Keys {
    super::end_with_terminal();
    let can_close = stdin().is_terminal();
    let events = until(move || can_close && is_closed(), EventStream::new());
    if cfg!(windows) {
        with_pastes(events).boxed()
    } else {
        events.boxed()
    }
}

/// Asked for a key without a terminal, the library reads on and on, and never comes back.
fn until<T>(
    is_over: impl Fn() -> bool,
    mut events: impl Stream<Item = T> + Unpin,
) -> impl Stream<Item = T> {
    futures::stream::poll_fn(move |cx| match is_over() {
        true => Poll::Ready(None),
        false => events.poll_next_unpin(cx),
    })
}

/// Whether the terminal that this was started in is gone. On Windows its end is the end of the program.
fn is_closed() -> bool {
    #[cfg(unix)]
    {
        let mut terminal = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: 0,
            revents: 0,
        };
        // SAFETY: one filled struct, and a call that does not wait.
        let answers = unsafe { libc::poll(&mut terminal, 1, 0) };
        answers == 1 && terminal.revents & libc::POLLHUP != 0
    }
    #[cfg(not(unix))]
    false
}

/// Windows passes on pasted text as single keys. A line end in it would send a message, and a "y" would
/// answer a question.
fn with_pastes(
    events: impl Stream<Item = Result<Event>> + Send + 'static,
) -> impl Stream<Item = Result<Event>> + Send {
    let start = (Box::pin(events.fuse()), VecDeque::new());
    futures::stream::unfold(start, |(mut events, mut ready)| async move {
        while ready.is_empty() {
            ready = next_group(&mut events).await?;
        }
        let next = ready.pop_front()?;
        Some((next, (events, ready)))
    })
}

/// The next event, with what came right after it if it was a letter. `None` at the end.
async fn next_group(
    events: &mut (impl Stream<Item = Result<Event>> + Unpin),
) -> Option<VecDeque<Result<Event>>> {
    let mut keys = VecDeque::new();
    let mut text = String::new();
    let other = loop {
        let next = if keys.is_empty() {
            Some(events.next().await?)
        } else {
            timeout(TOGETHER, events.next()).await.ok().flatten()
        };
        match next {
            Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Release => {}
            Some(Ok(event)) if letter(&event).is_some() => {
                text.extend(letter(&event));
                keys.push_back(Ok(event));
            }
            last => break last,
        }
    };
    if keys.len() > 1 {
        keys = [Ok(Event::Paste(text))].into();
    }
    keys.extend(other);
    Some(keys)
}

/// What a key adds to a text, if that is all it does.
fn letter(event: &Event) -> Option<char> {
    let Event::Key(KeyEvent {
        code, modifiers, ..
    }) = event
    else {
        return None;
    };
    match code {
        KeyCode::Char(c) if (*modifiers - KeyModifiers::SHIFT).is_empty() => Some(*c),
        KeyCode::Enter if modifiers.is_empty() => Some('\n'),
        KeyCode::Tab if modifiers.is_empty() => Some('\t'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn typed(code: KeyCode) -> Event {
        key(code, KeyModifiers::NONE)
    }

    fn released(code: KeyCode) -> Event {
        let mut key = KeyEvent::new(code, KeyModifiers::NONE);
        key.kind = KeyEventKind::Release;
        Event::Key(key)
    }

    /// What becomes of events that arrive at once.
    async fn read(events: Vec<Event>) -> Vec<Event> {
        let events = futures::stream::iter(events.into_iter().map(Ok));
        with_pastes(events).map(Result::unwrap).collect().await
    }

    #[tokio::test]
    async fn nobody_asks_for_keys_once_the_terminal_is_gone() {
        let is_gone = std::cell::Cell::new(false);
        let asked = std::cell::Cell::new(0);
        let events = futures::stream::poll_fn(|_| {
            asked.set(asked.get() + 1);
            Poll::Ready(Some(asked.get()))
        });
        let mut events = until(|| is_gone.get(), events);
        assert_eq!(events.next().await, Some(1));
        is_gone.set(true);
        assert_eq!(events.next().await, None);
        assert_eq!(asked.get(), 1);
    }

    #[tokio::test]
    async fn keys_that_arrive_together_are_a_paste() {
        use KeyCode::{Char, Enter, Tab};
        let paste = vec![
            key(Char('Y'), KeyModifiers::SHIFT),
            released(Char('Y')),
            typed(Tab),
            typed(Enter),
            released(Enter),
            typed(Char('é')),
        ];
        let events = read(paste).await;
        assert_eq!(events, [Event::Paste("Y\t\né".into())]);
    }

    #[tokio::test]
    async fn typed_keys_stay_keys() {
        use KeyCode::{Backspace, Char, Enter};
        let control_c = key(Char('c'), KeyModifiers::CONTROL);
        let one = vec![typed(Char('y')), released(Char('y'))];
        assert_eq!(read(one).await, [typed(Char('y'))]);
        for same in [
            vec![typed(Enter)],
            vec![typed(Backspace), typed(Backspace)],
            vec![typed(Char('a')), control_c, Event::Resize(1, 2)],
        ] {
            assert_eq!(read(same.clone()).await, same);
        }
    }

    #[tokio::test]
    async fn a_key_is_not_held_back_until_the_next_one() {
        let first = futures::stream::iter([Ok(typed(KeyCode::Enter))]);
        let mut events = with_pastes(first.chain(futures::stream::pending())).boxed();
        let event = tokio::time::timeout(Duration::from_secs(5), events.next()).await;
        assert_eq!(event.unwrap().unwrap().unwrap(), typed(KeyCode::Enter));
    }
}
