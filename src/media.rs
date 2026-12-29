//! What a model looks at besides text: a picture or a PDF, checked and ready to be sent.

use crate::{pdf, picture};

/// A file from outside may be this large.
pub const MAX_FILE: u64 = 20_000_000;
const ENDINGS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "pdf"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Media {
    /// What the user and the model know it by, such as a path.
    pub name: String,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    /// Of a picture.
    pub width: u32,
    pub height: u32,
    /// Width and height before it was made to fit.
    pub original: (u32, u32),
    /// Of a PDF. 0 when they could not be counted.
    pub pages: u32,
}

impl Media {
    /// The line that stands for it in a text.
    pub fn line(&self) -> String {
        let kind = if self.mime == pdf::MIME {
            "PDF"
        } else {
            "Picture"
        };
        format!("[{kind} {}{}]", self.name, self.size())
    }

    /// What follows its name: nothing for a PDF.
    pub fn size(&self) -> String {
        let (width, height) = self.original;
        if self.mime == pdf::MIME {
            return String::new();
        }
        if (width, height) == (self.width, self.height) {
            return format!(", {width}x{height}");
        }
        let (now, high) = (self.width, self.height);
        format!(", {width}x{height}, shown as {now}x{high}")
    }
}

/// By its ending, because a message must not open every file it names.
pub fn is_ours(path: &str) -> bool {
    let ending = path.rsplit_once('.').map(|(_, ending)| ending);
    ending.is_some_and(|ending| {
        ENDINGS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(ending))
    })
}

pub fn check_size(bytes: u64) -> Result<(), String> {
    if bytes <= MAX_FILE {
        return Ok(());
    }
    let (size, most) = (bytes.div_ceil(1_000_000), MAX_FILE / 1_000_000);
    Err(format!("it has {size} MB, and {most} MB is the most"))
}

/// Told by the content, because a name can say anything.
pub fn is_media(bytes: &[u8]) -> bool {
    picture::is_picture(bytes) || pdf::is_pdf(bytes)
}

/// The error says why a model cannot get this one, without its name. Whoever drops this stops the work.
pub async fn prepare(name: &str, bytes: Vec<u8>) -> Result<Media, String> {
    // Whoever made the file chose its name, and it goes into the text around the content.
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    if pdf::is_pdf(&bytes) {
        let checked = tokio::task::spawn_blocking(move || pdf::checked(name, bytes));
        return checked
            .await
            .unwrap_or_else(|_| Err("the file is damaged".into()));
    }
    picture::prepare(name, bytes).await
}
