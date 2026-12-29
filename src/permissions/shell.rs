//! Just enough shell parsing to judge a command. When in doubt it says `opaque`, which means Ask.

use std::borrow::Cow;
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;

use super::{FOLD_CASE, fold};

/// What stands between a command and the one before it, the most careful reading last.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Link {
    /// `;` or a new line.
    #[default]
    Next,
    /// `&&`
    And,
    /// `|`
    Pipe,
    /// `||`, `&` or the edge of a subshell.
    Other,
}

#[derive(Debug, Default)]
pub(super) struct Segment {
    /// What the program gets: no redirection is in here.
    pub words: Vec<String>,
    /// Targets of `<` redirections.
    pub reads: Vec<String>,
    /// Targets of `>` redirections.
    pub writes: Vec<String>,
    /// Words with an unquoted `*`, `?` or `[`, so the real arguments are not these: where each stands in
    /// `words`, or nowhere for the target of a `<`, and the word with a backslash before all that was quoted.
    pub globs: Vec<(Option<usize>, String)>,
    /// Its input is redirected, so it does not read a pipe before it.
    pub own_input: bool,
    pub link: Link,
}

#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub segments: Vec<Segment>,
    /// Substitutions, expansions, subshells, file redirections or anything unfinished.
    pub opaque: bool,
    /// Some words are not what would run: an expansion, a `{ }` group or something unfinished.
    pub unclear: bool,
    /// Text of substitutions inside double quotes, to be judged as commands too.
    pub nested: Vec<String>,
}

/// The next word is the target of one of these.
enum Redirect {
    Read,
    Write,
}

#[derive(Default)]
struct Builder {
    parsed: Parsed,
    segment: Segment,
    word: Option<String>,
    /// Some of the word was quoted, so it is a word even where bash would see something else.
    quoted: bool,
    /// The word as `Segment::globs` has it, and whether it belongs there.
    pattern: String,
    globs: bool,
    redirect: Option<Redirect>,
}

impl Builder {
    fn unclear(&mut self) {
        self.parsed.opaque = true;
        self.parsed.unclear = true;
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
        self.pattern.push(c);
    }

    fn push_quoted(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
        if c != '/' {
            self.pattern.push('\\');
        }
        self.pattern.push(c);
    }

    fn quote(&mut self) {
        self.quoted = true;
        self.word.get_or_insert_default();
    }

    fn end_word(&mut self) {
        self.quoted = false;
        let pattern = std::mem::take(&mut self.pattern);
        let globs = std::mem::take(&mut self.globs);
        let Some(word) = self.word.take() else { return };
        if globs && !matches!(self.redirect, Some(Redirect::Write)) {
            let at = self.redirect.is_none().then_some(self.segment.words.len());
            self.segment.globs.push((at, pattern));
        }
        match self.redirect.take() {
            Some(Redirect::Write) => {
                self.parsed.opaque |= word != "/dev/null";
                self.segment.writes.push(word);
            }
            Some(Redirect::Read) => self.segment.reads.push(word),
            None => self.segment.words.push(word),
        }
    }

    /// Before `<` or `>`, where a number says which stream is meant and is no word.
    fn end_stream(&mut self) {
        let word = self.word.as_deref().unwrap_or_default();
        if !self.quoted && !word.is_empty() && word.chars().all(|c| c.is_ascii_digit()) {
            // Shells do not agree on longer ones.
            if word.len() > 1 {
                self.unclear();
            } else {
                self.word = None;
            }
        }
        self.end_word();
    }

    fn end_segment(&mut self, next: Link) {
        self.end_word();
        match self.redirect.take() {
            Some(Redirect::Write) => self.unclear(),
            // `<(command)`
            Some(Redirect::Read) => self.parsed.opaque = true,
            None => {}
        }
        let segment = std::mem::take(&mut self.segment);
        if segment.words.is_empty() && segment.reads.is_empty() && segment.writes.is_empty() {
            self.segment.link = segment.link.max(next);
        } else {
            self.parsed.segments.push(segment);
            self.segment.link = next;
        }
    }
}

fn expands(next: Option<&char>) -> bool {
    next.is_some_and(|c| c.is_ascii_alphanumeric() || "_{(['\"@*#?!$-".contains(*c))
}

/// Bash joins lines before it reads on: `$`, a backslash at the end of the line and then `(` is `$(`.
fn join_lines(chars: &mut Peekable<Chars>) {
    while chars.clone().take(2).eq(['\\', '\n']) {
        chars.nth(1);
    }
}

/// After `>&` or `<&`: whether a stream is meant, as in `>&2`, and not the file `2.txt`.
fn copies_stream(chars: &mut Peekable<Chars>) -> bool {
    let mut rest = chars.clone();
    let mut found = false;
    while rest.next_if(|c| c.is_ascii_digit() || *c == '-').is_some() {
        found = true;
    }
    found &= rest.peek().is_none_or(|c| " \t\n;|&()<>".contains(*c));
    if found {
        *chars = rest;
    }
    found
}

/// After `<` or `>`: whether a file follows, and not another stream.
fn to_target(chars: &mut Peekable<Chars>) -> bool {
    if chars.next_if_eq(&'&').is_none() {
        return true;
    }
    join_lines(chars);
    !copies_stream(chars)
}

pub(super) fn parse(command: &str) -> Parsed {
    let mut b = Builder::default();
    // Some builds of bash on Windows drop it, the others keep it as a letter.
    if command.contains('\r') {
        b.unclear();
    }
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if "$&|<>".contains(c) {
            join_lines(&mut chars);
        }
        match c {
            ' ' | '\t' | '\r' => b.end_word(),
            '|' if chars.next_if_eq(&'|').is_some() => b.end_segment(Link::Other),
            '|' => b.end_segment(Link::Pipe),
            '\n' | ';' => b.end_segment(Link::Next),
            '&' if chars.peek() == Some(&'>') => b.end_word(),
            '&' if chars.next_if_eq(&'&').is_some() => b.end_segment(Link::And),
            '&' => b.end_segment(Link::Other),
            '#' if b.word.is_none() => while chars.next_if(|c| *c != '\n').is_some() {},
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(next) => {
                    b.quote();
                    b.push_quoted(next);
                }
                None => b.unclear(),
            },
            '\'' => {
                b.quote();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => b.push_quoted(c),
                        None => {
                            b.unclear();
                            break;
                        }
                    }
                }
            }
            '"' => {
                b.quote();
                let start = b.word.as_ref().map_or(0, String::len);
                let mut substitutes = false;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(n @ ('"' | '\\' | '$' | '`')) => b.push_quoted(n),
                            Some('\n') => {}
                            Some(n) => {
                                b.push_quoted('\\');
                                b.push_quoted(n);
                            }
                            None => b.unclear(),
                        },
                        Some(c) => {
                            if c == '$' {
                                join_lines(&mut chars);
                            }
                            if c == '`' || (c == '$' && chars.peek() == Some(&'(')) {
                                substitutes = true;
                                b.unclear();
                            } else if c == '$'
                                && expands(chars.peek())
                                && chars.peek() != Some(&'"')
                            {
                                b.unclear();
                            }
                            b.push_quoted(c);
                        }
                        None => {
                            b.unclear();
                            break;
                        }
                    }
                }
                if substitutes {
                    let inner = &b.word.as_deref().unwrap_or_default()[start..];
                    b.parsed
                        .nested
                        .push(inner.replace("$(", ";").replace(['`', ')'], ";"));
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                b.unclear();
                b.end_segment(Link::Other);
            }
            '$' if chars.peek() == Some(&'{') => {
                b.unclear();
                b.push('$');
                for c in chars.by_ref() {
                    b.push(c);
                    if c == '}' {
                        break;
                    }
                }
            }
            '$' => {
                if expands(chars.peek()) {
                    b.unclear();
                }
                b.push('$');
            }
            '(' | ')' => {
                b.parsed.opaque = true;
                b.end_segment(Link::Other);
            }
            '`' => {
                b.unclear();
                b.end_segment(Link::Other);
            }
            '{' | '}' => {
                b.unclear();
                b.push(c);
            }
            '<' => {
                b.end_stream();
                b.segment.own_input = true;
                // `<<` and `<(` hide commands or data; a plain `<` just names a file to read.
                b.parsed.opaque |= matches!(chars.peek(), Some('<' | '('));
                while chars.next_if_eq(&'<').is_some() {}
                b.redirect = to_target(&mut chars).then_some(Redirect::Read);
            }
            '>' => {
                b.segment.own_input |= !b.quoted && b.word.as_deref() == Some("0");
                b.end_stream();
                while chars.next_if(|c| *c == '>' || *c == '|').is_some() {}
                b.redirect = to_target(&mut chars).then_some(Redirect::Write);
            }
            '*' | '?' | '[' => {
                // `[` alone is the test command, not a pattern.
                b.globs |= !(c == '[' && b.word.is_none() && chars.peek() == Some(&' '));
                b.push(c);
            }
            c => b.push(c),
        }
    }
    b.end_segment(Link::Next);
    b.parsed
}

pub(super) fn basename(word: &str) -> &str {
    let slashes: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    word.rsplit(slashes).next().unwrap_or(word)
}

/// The program that a word starts: `rm` for `/bin/rm`, and where the system reads them so, for `RM`
/// and `rm.exe`.
pub(super) fn program(word: &str) -> String {
    let name = fold(basename(word), FOLD_CASE);
    match name.strip_suffix(".exe") {
        Some(short) if cfg!(windows) => short.into(),
        _ => name,
    }
}

/// The file a word of a command names, for a command that runs in `base`.
pub(super) fn place(base: &Path, word: &str) -> PathBuf {
    base.join(native(word).as_ref())
}

/// A path from a command or a rule, as this system writes it.
pub(super) fn native(word: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        from_git_bash(word)
    } else {
        word.into()
    }
}

/// Git's shell calls `C:/a` also `/c/a`, and the folder for temporary files `/tmp`.
pub(super) fn from_git_bash(word: &str) -> Cow<'_, str> {
    let drives = ["/proc/cygdrive/", "/cygdrive/", "/"];
    let Some(rest) = drives.iter().find_map(|start| word.strip_prefix(start)) else {
        return word.into();
    };
    let (first, after) = rest.split_once('/').unwrap_or((rest, ""));
    if first.len() == 1 && first.starts_with(|c: char| c.is_ascii_alphabetic()) {
        format!("{}:/{after}", first.to_uppercase()).into()
    } else if first == "tmp" && word.starts_with("/tmp") {
        std::env::temp_dir()
            .join(after)
            .to_string_lossy()
            .into_owned()
            .into()
    } else {
        word.into()
    }
}

pub(super) fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The words with `sudo`, `env X=1`, `timeout 5`, `then` and the like removed.
pub(super) fn unwrap(words: &[String]) -> &[String] {
    /// With the short flags that take a value.
    const WRAPPERS: &[(&str, &str)] = &[
        ("sudo", "aCcDghpRrTtUu"),
        ("doas", "aCu"),
        ("env", "CPu"),
        ("nohup", ""),
        ("time", "fo"),
        ("nice", "n"),
        ("ionice", "cnPpu"),
        ("stdbuf", "eio"),
        ("setsid", ""),
        ("timeout", "ks"),
        ("command", ""),
        ("builtin", ""),
        ("exec", "a"),
        ("xargs", "adEILnPs"),
        ("then", ""),
        ("do", ""),
        ("else", ""),
        ("elif", ""),
        ("if", ""),
        ("while", ""),
        ("until", ""),
        ("!", ""),
        ("{", ""),
    ];
    const LONG: &[&str] = &[
        "--user",
        "--group",
        "--host",
        "--prompt",
        "--chdir",
        "--chroot",
        "--role",
        "--type",
        "--unset",
        "--signal",
        "--kill-after",
        "--adjustment",
        "--class",
        "--classdata",
        "--format",
        "--output",
        "--input",
        "--error",
        "--arg-file",
        "--delimiter",
        "--max-args",
        "--max-chars",
        "--max-lines",
        "--max-procs",
    ];
    let mut rest = words;
    let mut within = None;
    while let Some(first) = rest.first() {
        let mut skip = 1;
        if let Some((_, takes)) = WRAPPERS.iter().find(|(name, _)| *name == program(first)) {
            within = Some(takes);
        } else if let Some(takes) = within
            && let Some(flag) = first.strip_prefix('-')
        {
            // `-u root`, but not `-uroot`.
            let last = flag.find(|c| takes.contains(c)).map(|at| at + 1) == Some(flag.len());
            let long = flag.starts_with('-');
            skip += usize::from(LONG.contains(&first.as_str()) || (last && !long));
        } else if !is_assignment(first)
            && !(within.is_some() && first.starts_with(|c: char| c.is_ascii_digit()))
        {
            break;
        }
        rest = rest.get(skip..).unwrap_or_default();
    }
    rest
}

/// The script, when all that a command does is to hand one to a shell of the system: `/usr/bin/bash -lc
/// 'make test'`. With anything else around it, only the whole command says what runs.
pub(crate) fn script_of(command: &str) -> Option<String> {
    const SHELLS: [&str; 4] = ["bash", "dash", "sh", "zsh"];
    // One from the project could be any program under that name.
    const FOLDERS: [&str; 4] = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"];
    let parsed = parse(command);
    let [segment] = parsed.segments.as_slice() else {
        return None;
    };
    let [shell, flag, script] = segment.words.as_slice() else {
        return None;
    };
    let whole = !parsed.opaque && segment.reads.is_empty() && segment.globs.is_empty();
    let of_system = match shell.rsplit_once('/') {
        Some((folder, name)) => FOLDERS.contains(&folder) && SHELLS.contains(&name),
        None => SHELLS.contains(&shell.as_str()),
    };
    (whole && of_system && ["-c", "-lc"].contains(&flag.as_str())).then(|| script.clone())
}

/// Every command that would run, including those inside substitutions, `sh -c` and `eval`.
/// False when some of it stays unknown.
pub(super) fn all_segments(command: &str, depth: usize, out: &mut Vec<Segment>) -> bool {
    let mut parsed = parse(command);
    if depth > 0
        && let Some(first) = parsed.segments.first_mut()
    {
        first.link = Link::Other;
    }
    let mut clear = !parsed.unclear;
    let mut inner = parsed.nested;
    for segment in &parsed.segments {
        let words = unwrap(&segment.words);
        match words.first().map(|w| program(w)).as_deref() {
            Some("sh" | "bash" | "zsh" | "dash") => {
                let flag = words
                    .iter()
                    .position(|w| w.starts_with('-') && !w.starts_with("--") && w.ends_with('c'));
                inner.extend(flag.and_then(|i| words.get(i + 1)).cloned());
            }
            Some("eval") => inner.push(words[1..].join(" ")),
            _ => {}
        }
    }
    out.extend(parsed.segments);
    if depth < 4 {
        for command in inner {
            clear &= all_segments(&command, depth + 1, out);
        }
    } else {
        clear &= inner.is_empty();
    }
    clear
}

/// Paths a command would create, change or delete, as far as its words show.
#[derive(Default)]
pub(super) struct Written {
    pub paths: Vec<PathBuf>,
    /// `rm` and the like: everything below the paths goes too.
    pub whole: bool,
    /// It changes files that its words do not name.
    pub unseen: bool,
}

pub(super) fn written(segment: &Segment) -> Written {
    let words = unwrap(&segment.words);
    let program = words.first().map(|w| program(w)).unwrap_or_default();
    let program = program.as_str();
    let args = words.get(1..).unwrap_or_default();
    let mut out = Written::default();
    let mut into = None;
    let mut operands: Vec<&String> = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            operands.extend(words.by_ref());
        } else if word == "-t" || word == "--target-directory" {
            into = words.next().map(String::as_str);
        } else if let Some(dir) = word.strip_prefix("--target-directory=") {
            into = Some(dir);
        } else if !word.starts_with('-') {
            operands.push(word);
        }
    }
    let flag = |flags: &[&str]| args.iter().any(|a| flags.iter().any(|f| a.starts_with(f)));
    let mut acts = true;
    match program {
        "tee" | "touch" | "truncate" | "rmdir" | "mkdir" | "chmod" | "chown" | "shred"
        | "unlink" => {
            out.paths.extend(operands.iter().map(PathBuf::from));
        }
        "rm" => {
            out.whole = true;
            out.paths.extend(operands.iter().map(PathBuf::from));
        }
        "cp" | "mv" | "ln" | "install" | "rsync" => {
            let target = into.or_else(|| operands.pop().map(String::as_str));
            if program == "mv" {
                out.whole = true;
                out.paths.extend(operands.iter().map(PathBuf::from));
            }
            // The target may be a directory that receives each source under its own name.
            let target = Path::new(target.unwrap_or_default());
            let named = operands.iter().map(|source| target.join(basename(source)));
            out.paths.extend(named);
            out.paths.push(target.to_path_buf());
        }
        "sed" if flag(&["-i", "--in-place"]) => {
            out.paths.extend(operands.iter().map(PathBuf::from));
        }
        "dd" => {
            let files = args.iter().filter_map(|a| a.strip_prefix("of="));
            out.paths.extend(files.map(PathBuf::from));
        }
        "find" if flag(&["-delete", "-exec", "-ok"]) => {
            out.whole = true;
            let places = args.iter().take_while(|a| !a.starts_with('-'));
            out.paths.extend(places.map(PathBuf::from));
        }
        _ => acts = false,
    }
    let piped = segment.words.iter().any(|w| self::program(w) == "xargs");
    out.unseen = (acts && (!segment.globs.is_empty() || piped))
        || segment.writes.iter().any(|w| has_glob(w));
    out.paths.extend(segment.writes.iter().map(PathBuf::from));
    // Not files: `/dev/null`, `/dev/stdout`.
    out.paths.retain(|p| !p.starts_with("/dev"));
    out
}

fn has_glob(word: &str) -> bool {
    word.contains(['*', '?', '['])
}

/// Each command with the directories it may run in: the first one, and wherever an earlier `cd` led.
pub(super) fn places<'a>(segments: &'a [Segment], base: &Path) -> Vec<(&'a Segment, Vec<PathBuf>)> {
    let mut places = vec![base.to_path_buf()];
    let mut out = Vec::new();
    for segment in segments {
        out.push((segment, places.clone()));
        let words = unwrap(&segment.words);
        if let Some("cd" | "pushd") = words.first().map(String::as_str)
            && let Some(dir) = words[1..].iter().find(|w| !w.starts_with('-'))
        {
            // Where a subshell ends is not tracked, so the directory it left stays possible too.
            let moved = places.last().map(|last| place(last, dir));
            places.push(place(base, dir));
            places.extend(moved);
        }
    }
    out
}
