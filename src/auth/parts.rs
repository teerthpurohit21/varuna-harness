//! Long secrets for the Windows Credential Manager, which takes 2,560 bytes of UTF-16 in one entry. A
//! ChatGPT login has more.

use super::store::SecretBackend;
use crate::Result;

/// Characters in one entry. Each takes two or four bytes, and the first entry also has a heading.
const PART: usize = 600;
/// The other parts go to the set that is not in use, so the old value stays whole until the first
/// entry, written last, points to the new ones.
const SETS: [&str; 2] = ["a", "b"];
const TRIES: usize = 3;

/// Keeps a value that is too long for one entry in several. The first is under the id itself.
pub(super) struct Parts<B>(pub(super) B);

impl<B: SecretBackend> SecretBackend for Parts<B> {
    fn get(&self, id: &str) -> Result<Option<String>> {
        // A part can be gone because another Varuna has replaced the value since the first was read.
        'again: for _ in 0..TRIES {
            let Some(value) = self.0.get(id)? else {
                return Ok(None);
            };
            let Some((set, count, start)) = heading(&value) else {
                return Ok(Some(value));
            };
            let mut whole = start.to_owned();
            for number in 2..=count {
                let Some(part) = self.0.get(&part_id(id, set, number))? else {
                    continue 'again;
                };
                whole.push_str(&part);
            }
            return Ok(Some(whole));
        }
        // Incomplete is as good as none: signing in again replaces it.
        Ok(None)
    }

    fn set(&self, id: &str, value: &str) -> Result<()> {
        let old = self.0.get(id)?;
        let used = old.as_deref().and_then(heading).map(|(set, ..)| set);
        let [first, second] = SETS;
        let free = if used == Some(first) { second } else { first };
        // What an interrupted write left there.
        self.forget(id, free)?;
        if let Err(error) = self.write(id, free, value) {
            // Best effort: the write error is the one the user has to fix.
            let _ = self.forget(id, free);
            return Err(error);
        }
        if let Some(used) = used {
            // The new value is saved. Parts that stay behind go with the next change.
            let _ = self.forget(id, used);
        }
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<()> {
        for set in SETS {
            self.forget(id, set)?;
        }
        self.0.delete(id)
    }
}

impl<B: SecretBackend> Parts<B> {
    fn write(&self, id: &str, set: &str, value: &str) -> Result<()> {
        let chars: Vec<char> = value.chars().collect();
        let mut parts = chars.chunks(PART).map(String::from_iter);
        let count = parts.len();
        if count < 2 {
            return self.0.set(id, value);
        }
        let start = parts.next().unwrap_or_default();
        for (number, part) in (2..).zip(parts) {
            self.0.set(&part_id(id, set, number), &part)?;
        }
        self.0.set(id, &format!("{set} {count}\n{start}"))
    }

    /// The last part goes first, so that whatever stops this, the next time finds the rest.
    fn forget(&self, id: &str, set: &str) -> Result<()> {
        let mut count = 1;
        while self.0.get(&part_id(id, set, count + 1))?.is_some() {
            count += 1;
        }
        (2..=count)
            .rev()
            .try_for_each(|number| self.0.delete(&part_id(id, set, number)))
    }
}

/// The set, the number of parts and the text of a first entry. `None` for a value in one piece, which
/// is a key or a line of JSON and so has no line break.
fn heading(entry: &str) -> Option<(&str, usize, &str)> {
    let (heading, start) = entry.split_once('\n')?;
    let (set, count) = heading.split_once(' ')?;
    Some((set, count.parse().ok()?, start))
}

/// No provider has a `#` in its name, so this is never the id of another credential.
fn part_id(id: &str, set: &str, number: usize) -> String {
    format!("{set}{number}#{id}")
}
