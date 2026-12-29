//! What a command opens on another computer. Its words alone tell.

use std::path::Path;

use super::{program, reads, shell, unwrap, word_paths};
use crate::workspace::elsewhere;

/// The first such place. Windows signs in there for every look, so nothing of the command is looked at before
/// the user has said yes to it.
pub(super) fn opened(command: &str, base: &Path, root: &Path) -> Option<String> {
    let mut segments = Vec::new();
    shell::all_segments(command, 0, &mut segments);
    let places = shell::places(&segments, base);
    let found = places.iter().find_map(|(segment, places)| {
        let args = unwrap(&segment.words).get(1..).unwrap_or_default();
        let before = &segment.words[..segment.words.len() - args.len()];
        let opened: Vec<&str> = match before.last().map(|word| program(word)).as_deref() {
            // These print their arguments.
            Some("echo" | "printf") => Vec::new(),
            Some(name @ ("grep" | "egrep" | "fgrep" | "rg")) => reads::searched(name, args),
            _ => args.iter().map(String::as_str).collect(),
        };
        let others = before.iter().chain(&segment.reads).chain(&segment.writes);
        let words = opened.into_iter().chain(others.map(String::as_str));
        let words: Vec<&str> = words.flat_map(paths).collect();
        places.iter().find_map(|place| {
            let named = words
                .iter()
                .map(|word| match word.to_lowercase().starts_with("file:") {
                    true => word.into(),
                    false => shell::place(place, word),
                });
            let mut all = std::iter::once(place.clone()).chain(named);
            all.find_map(|path| elsewhere(&path, root))
        })
    });
    found.map(|path| path.display().to_string())
}

/// The paths in a word, without what follows the `https:` of an address.
fn paths(word: &str) -> impl Iterator<Item = &str> {
    word_paths(word).filter_map(move |path| {
        let start = path.as_ptr().addr() - word.as_ptr().addr();
        let before = word[..start].strip_suffix(':').unwrap_or_default();
        let other = |c: char| !c.is_ascii_alphanumeric() && !"+-.".contains(c);
        let scheme = before.rsplit(other).next().unwrap_or_default();
        if scheme.eq_ignore_ascii_case("file") {
            return word.get(start - "file:".len()..start + path.len());
        }
        // The one letter of `C://Users` is none, but that is on this computer too.
        let is_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic());
        (!is_scheme).then_some(path)
    })
}
