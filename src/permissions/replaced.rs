//! What a file has in it when somebody wants to write over it. The user says yes to losing that, too.

use std::path::Path;

/// A longer file is not read for a question.
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replaced {
    Text(String),
    /// Something that cannot be shown. This says what it is.
    Unseen(String),
}

impl Replaced {
    /// `None` when there is no such file yet.
    pub async fn at(path: &Path) -> Option<Self> {
        let about = match tokio::fs::metadata(path).await {
            Ok(about) => about,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                return Some(Self::Unseen(format!("a file that cannot be read: {error}")));
            }
        };
        // Reading a pipe would wait for whoever writes into it.
        if !about.is_file() {
            return Some(Self::Unseen("something that is no ordinary file".into()));
        }
        let size = about.len();
        if size > MAX_BYTES {
            return Some(Self::Unseen(format!("{size} bytes, too many to show")));
        }
        Some(match tokio::fs::read(path).await.map(String::from_utf8) {
            Ok(Ok(text)) if !text.contains('\0') => Self::Text(text),
            Ok(_) => Self::Unseen(format!("{size} bytes that are no text")),
            Err(error) => Self::Unseen(format!("a file that cannot be read: {error}")),
        })
    }
}
