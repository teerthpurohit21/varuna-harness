//! Paths in what was pasted. A terminal types the path of a file that is dropped on it, quoted or escaped in
//! its own way. Translated from opencode's `packages/cli-rs/crates/ui/src/prompt_input/attach.rs` (MIT).

/// More at once is no drop, but a list that somebody copied.
const MOST: usize = 32;
const ENDINGS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "pdf"];

/// The pictures and PDFs that a paste may name, if it can be read as nothing else: as one path, and as
/// several. Only a look at the disk tells which of the two it is.
pub fn paths(text: &str, windows: bool) -> Vec<Vec<String>> {
    let pasted = text.trim();
    let one = one(pasted, windows).into_iter().collect();
    let readings = [one, several(pasted, windows)];
    let is_drop = |paths: &Vec<String>| !paths.is_empty() && paths.iter().all(|path| is_ours(path));
    readings.into_iter().filter(is_drop).collect()
}

/// By its ending, because a paste must not open every file it names.
pub fn is_ours(path: &str) -> bool {
    let ending = path.rsplit_once('.').map(|(_, ending)| ending);
    ending.is_some_and(|ending| {
        ENDINGS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(ending))
    })
}

/// The whole text as one path, which may have blanks in it.
fn one(text: &str, windows: bool) -> Option<String> {
    let raw = text.trim_matches(['\'', '"']);
    if raw.contains("://") {
        return of_address(raw);
    }
    if raw.contains(['\n', '\r']) {
        return None;
    }
    if windows {
        return Some(raw.to_owned());
    }
    if let Some(path) = in_wsl(raw) {
        return Some(path);
    }
    let mut path = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        let c = if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        };
        path.push(c);
    }
    Some(path)
}

/// Two or more paths with blanks between them, as a shell reads them. None when a quote stays open.
fn several(text: &str, windows: bool) -> Vec<String> {
    let mut paths = Vec::new();
    let mut path = String::new();
    let mut quote = None;
    // A list of addresses may have comments, which begin with `#`.
    let is_list = text.contains("file://");
    let lines = text.lines();
    for line in lines.filter(|line| !is_list || !line.trim_start().starts_with('#')) {
        let mut chars = line.chars().chain(['\n']);
        while let Some(c) = chars.next() {
            // After `C:` it is part of a Windows path, also in a terminal that shows Linux.
            let has_drive = path.as_bytes().get(1) == Some(&b':');
            let escapes = c == '\\' && !windows && !has_drive && quote != Some('\'');
            match quote {
                _ if escapes => path.extend(chars.next()),
                Some(open) if open == c => quote = None,
                Some(_) => path.push(c),
                None if c == '\'' || c == '"' => quote = Some(c),
                None if c.is_whitespace() => {
                    if !path.is_empty() {
                        let raw = std::mem::take(&mut path);
                        let known = of_address(&raw);
                        let known = known.or_else(|| in_wsl(&raw).filter(|_| !windows));
                        paths.push(known.unwrap_or(raw));
                    }
                    if paths.len() > MOST {
                        return Vec::new();
                    }
                }
                None => path.push(c),
            }
        }
    }
    match quote {
        None if paths.len() > 1 => paths,
        _ => Vec::new(),
    }
}

/// Windows programs give their own paths also to a terminal that shows Linux.
fn in_wsl(raw: &str) -> Option<String> {
    let mut chars = raw.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic)?;
    let rest = chars.as_str().strip_prefix(':')?;
    let rest = rest.strip_prefix(['\\', '/'])?.replace('\\', "/");
    Some(format!("/mnt/{}/{rest}", drive.to_ascii_lowercase()))
}

fn of_address(text: &str) -> Option<String> {
    let address = text
        .starts_with("file://")
        .then(|| reqwest::Url::parse(text))?;
    let address = address.ok()?;
    let path = address.path().to_ascii_lowercase();
    if path.contains("%2f") || path.contains("%5c") {
        return None;
    }
    Some(address.to_file_path().ok()?.to_str()?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_file_is_found_however_the_terminal_writes_its_path() {
        for (text, path) in [
            ("/tmp/shot.png", "/tmp/shot.png"),
            ("  /tmp/shot.PNG \n", "/tmp/shot.PNG"),
            ("'/tmp/one shot.png'", "/tmp/one shot.png"),
            ("\"/tmp/one shot.png\"", "/tmp/one shot.png"),
            (r"/tmp/one\ shot\ \(2\).png", "/tmp/one shot (2).png"),
            ("/tmp/one shot.png", "/tmp/one shot.png"),
            (r"C:\Users\me\a.png", "/mnt/c/Users/me/a.png"),
            ("\"D:/shots/one image.png\"", "/mnt/d/shots/one image.png"),
            ("report.pdf", "report.pdf"),
        ] {
            assert_eq!(paths(text, false)[0], [path], "{text}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_address_of_a_file_is_its_path() {
        for (text, path) in [
            ("file:///tmp/one%20shot.png", "/tmp/one shot.png"),
            ("file://localhost/tmp/a.png", "/tmp/a.png"),
        ] {
            assert_eq!(paths(text, false)[0], [path], "{text}");
        }
        let list = "# copied\r\nfile:///tmp/a.png\r\nfile:///tmp/b%20c.pdf\r\n";
        assert_eq!(paths(list, false), [["/tmp/a.png", "/tmp/b c.pdf"]]);
    }

    #[test]
    fn several_files_are_found_when_all_are_pictures_or_pdfs() {
        let text = r#"/a.png '/b c.pdf' /d\ e.jpg "/f.webp""#;
        let all = ["/a.png", "/b c.pdf", "/d e.jpg", "/f.webp"];
        assert_eq!(paths(text, false)[1], all);
        assert_eq!(paths("/a.png\n/b.gif", false), [["/a.png", "/b.gif"]]);
        let windows = paths(r"C:\a.png D:\b.png", false);
        assert_eq!(windows[1], ["/mnt/c/a.png", "/mnt/d/b.png"]);
        // This can also be one file with a blank in its name.
        let both = paths("/one.png two.png", false);
        assert_eq!(both, [&["/one.png two.png"][..], &["/one.png", "two.png"]]);
    }

    #[test]
    fn windows_paths_keep_their_backslashes_on_windows() {
        let one = r"C:\Users\me\a.png";
        assert_eq!(paths(one, true), [[one]]);
        let text = r"'C:\a\b c.png' C:\d\e.png";
        assert_eq!(paths(text, true)[1], [r"C:\a\b c.png", r"C:\d\e.png"]);
    }

    #[test]
    fn other_text_stays_text() {
        let many = |count| {
            (0..count)
                .map(|n| format!("/{n}.png\n"))
                .collect::<String>()
        };
        assert_eq!(paths(&many(32), false)[0].len(), 32);
        for text in [
            "",
            "look at /tmp/shot.png please",
            "https://example.com/shot.png",
            "/tmp/notes.txt",
            "/a.png /b.txt",
            "/a.png\n'/b.png",
            "png",
            "file:///tmp/a%2Fb.png",
            "file://elsewhere/tmp/a.png",
            "one\ntwo.png",
            &many(33),
        ] {
            assert!(paths(text, false).is_empty(), "{text}");
        }
    }
}
