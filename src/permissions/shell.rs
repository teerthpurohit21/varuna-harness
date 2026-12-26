//! Just enough shell parsing to judge a command. When in doubt it says `opaque`, which means Ask.

#[derive(Debug, Default)]
pub(super) struct Segment {
    pub words: Vec<String>,
    /// Targets of `>` redirections.
    pub writes: Vec<String>,
    /// Has an unquoted `*`, `?` or `[`, so the real arguments are not these.
    pub glob: bool,
}

#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub segments: Vec<Segment>,
    /// Substitutions, expansions, subshells, file redirections or anything unfinished.
    pub opaque: bool,
    /// Text of substitutions inside double quotes, to be judged as commands too.
    pub nested: Vec<String>,
}

#[derive(Default)]
struct Builder {
    parsed: Parsed,
    segment: Segment,
    word: Option<String>,
    redirect: bool,
}

impl Builder {
    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else { return };
        if std::mem::take(&mut self.redirect) {
            self.parsed.opaque |= word != "/dev/null";
            self.segment.writes.push(word);
        } else {
            self.segment.words.push(word);
        }
    }

    fn end_segment(&mut self) {
        self.end_word();
        self.parsed.opaque |= std::mem::take(&mut self.redirect);
        let segment = std::mem::take(&mut self.segment);
        if !segment.words.is_empty() || !segment.writes.is_empty() {
            self.parsed.segments.push(segment);
        }
    }
}

fn expands(next: Option<&char>) -> bool {
    next.is_some_and(|c| c.is_ascii_alphanumeric() || "_{('\"@*#?!$-".contains(*c))
}

pub(super) fn parse(command: &str) -> Parsed {
    let mut b = Builder::default();
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' => b.end_word(),
            '\n' | ';' | '|' => b.end_segment(),
            '&' if chars.peek() == Some(&'>') => b.end_word(),
            '&' => b.end_segment(),
            '#' if b.word.is_none() => while chars.next_if(|c| *c != '\n').is_some() {},
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(next) => b.push(next),
                None => b.parsed.opaque = true,
            },
            '\'' => {
                b.word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => b.push(c),
                        None => {
                            b.parsed.opaque = true;
                            break;
                        }
                    }
                }
            }
            '"' => {
                b.word.get_or_insert_default();
                let start = b.word.as_ref().map_or(0, String::len);
                let mut substitutes = false;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(n @ ('"' | '\\' | '$' | '`')) => b.push(n),
                            Some('\n') => {}
                            Some(n) => {
                                b.push('\\');
                                b.push(n);
                            }
                            None => b.parsed.opaque = true,
                        },
                        Some(c) => {
                            if c == '`' || (c == '$' && chars.peek() == Some(&'(')) {
                                substitutes = true;
                                b.parsed.opaque = true;
                            } else if c == '$'
                                && expands(chars.peek())
                                && chars.peek() != Some(&'"')
                            {
                                b.parsed.opaque = true;
                            }
                            b.push(c);
                        }
                        None => {
                            b.parsed.opaque = true;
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
                b.parsed.opaque = true;
                b.end_segment();
            }
            '$' if chars.peek() == Some(&'{') => {
                b.parsed.opaque = true;
                b.push('$');
                for c in chars.by_ref() {
                    b.push(c);
                    if c == '}' {
                        break;
                    }
                }
            }
            '$' => {
                b.parsed.opaque |= expands(chars.peek());
                b.push('$');
            }
            '`' | '(' | ')' => {
                b.parsed.opaque = true;
                b.end_segment();
            }
            '{' | '}' => {
                b.parsed.opaque = true;
                b.push(c);
            }
            '<' => {
                b.end_word();
                // `<<` and `<(` hide commands or data; a plain `<` just names a file to read.
                b.parsed.opaque |= matches!(chars.peek(), Some('<' | '('));
                while chars.next_if(|c| *c == '<' || *c == '&').is_some() {}
            }
            '>' => {
                if b.word
                    .as_ref()
                    .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
                {
                    b.word = None;
                }
                b.end_word();
                while chars.next_if(|c| *c == '>' || *c == '|').is_some() {}
                if chars.next_if_eq(&'&').is_some() {
                    let mut duplicated = false;
                    while chars.next_if(|c| c.is_ascii_digit() || *c == '-').is_some() {
                        duplicated = true;
                    }
                    b.redirect = !duplicated;
                } else {
                    b.redirect = true;
                }
            }
            '*' | '?' | '[' => {
                // `[` alone is the test command, not a pattern.
                b.segment.glob |= !(c == '[' && b.word.is_none() && chars.peek() == Some(&' '));
                b.push(c);
            }
            c => b.push(c),
        }
    }
    b.end_segment();
    b.parsed
}

pub(super) fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

pub(super) fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The words with `sudo`, `env X=1`, `timeout 5`, `then` and the like removed.
pub(super) fn unwrap(words: &[String]) -> &[String] {
    const WRAPPERS: &[&str] = &[
        "sudo", "doas", "env", "nohup", "time", "nice", "ionice", "stdbuf", "setsid", "timeout",
        "command", "builtin", "exec", "xargs", "then", "do", "else", "elif", "if", "while",
        "until", "!",
    ];
    let mut rest = words;
    let mut wrapped = false;
    while let Some(first) = rest.first() {
        let wrapper = WRAPPERS.contains(&basename(first));
        let argument =
            wrapped && (first.starts_with('-') || first.starts_with(|c: char| c.is_ascii_digit()));
        if !(wrapper || argument || is_assignment(first)) {
            break;
        }
        wrapped |= wrapper;
        rest = &rest[1..];
    }
    rest
}

/// Every command that would run, including those inside substitutions, `sh -c` and `eval`.
pub(super) fn all_segments(command: &str, depth: usize, out: &mut Vec<Segment>) {
    let parsed = parse(command);
    let mut inner = parsed.nested;
    for segment in &parsed.segments {
        let words = unwrap(&segment.words);
        match words.first().map(|w| basename(w)) {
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
            all_segments(&command, depth + 1, out);
        }
    }
}
