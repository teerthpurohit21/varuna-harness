//! Formats what the model writes, with the formatter of the project.
//! The formatters, their files, when a project uses one, and the settings are from opencode:
//! `packages/core/src/formatter/builtins.ts`, `formatter.ts` and `config/plugin/formatter.ts`.
//!
//! Two things are different here. A formatter gets the text and gives it back, so a file is written once, and
//! `rustfmt` does not go on to the modules below it. And a file that was not formatted before stays as it is:
//! the change of one line must not become a change of all. Left out is `uv format`, which fetches a program.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;

use similar::TextDiff;
use tokio_util::sync::CancellationToken;

use super::edit::write_atomic;
use super::{ToolCtx, lock};
use crate::config::{FormatConfig, FormatterConfig};
use crate::process::{self, End};
use crate::verify;
use crate::workspace::Workspace;
use crate::{Error, Result};

/// Formatting is not worth more waiting than this.
const LIMIT: Duration = Duration::from_secs(10);
/// Of a formatted text.
const MAX_TEXT: usize = 16 << 20;
/// Of what the model is told about the changes. Reading the file again is shorter than more of it.
const MAX_CHANGES: usize = 4000;
/// Stands for the file in a command.
const FILE: &str = "$FILE";
/// Where a log goes that nobody reads.
const NOWHERE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// What says that a project uses a formatter. Without that it is left alone, when it has to say so. The
/// others also go on formatting a file that they have formatted before.
#[derive(Debug, Clone, Copy)]
enum Used {
    /// It comes with the language.
    Language,
    /// One of these files, for a new file.
    Maybe(&'static [&'static str]),
    /// One of these files.
    File(&'static [&'static str]),
    /// This list of packages, in one of these parts.
    Package(&'static str, [&'static str; 2]),
    /// The settings or the lists of packages of a Python project.
    Python,
}

struct Known {
    program: &'static str,
    endings: &'static [&'static str],
    /// It reads the text, and prints it as it should be.
    args: &'static [&'static str],
    used: Used,
}

const fn known(
    program: &'static str,
    endings: &'static [&'static str],
    args: &'static [&'static str],
    used: Used,
) -> Known {
    Known {
        program,
        endings,
        args,
        used,
    }
}

const NODE: Used = Used::Package("package.json", ["dependencies", "devDependencies"]);
const SCRIPTS: &[&str] = &["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"];
const WEB: &[&str] = &[
    "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "html", "htm", "css", "scss", "sass",
    "less", "vue", "svelte", "json", "jsonc", "yaml", "yml", "toml", "xml", "md", "mdx", "graphql",
    "gql",
];
const C: &[&str] = &[
    "c", "cc", "cpp", "cxx", "c++", "h", "hh", "hpp", "hxx", "h++", "ino", "C", "H",
];
const PYTHON: &[&str] = &["py", "pyi"];
const RUBY: &[&str] = &["rb", "rake", "gemspec", "ru"];
const RUBOCOP: &[&str] = &[
    "--autocorrect",
    "--stderr",
    "--fail-level",
    "fatal",
    "--stdin",
    FILE,
];
const STANDARD: &[&str] = &[
    "--fix",
    "--stderr",
    "--fail-level",
    "fatal",
    "--stdin",
    FILE,
];

/// The first one that fits a file formats it.
const KNOWN: [Known; 27] = [
    known("gofmt", &["go"], &[], Used::Language),
    known(
        "mix",
        &["ex", "exs", "eex", "heex", "leex", "neex", "sface"],
        &["format", "--stdin-filename", FILE, "-"],
        Used::File(&["mix.exs"]),
    ),
    known("oxfmt", SCRIPTS, &["--stdin-filepath", FILE], NODE),
    known(
        "prettier",
        WEB,
        &["--ignore-unknown", "--stdin-filepath", FILE],
        NODE,
    ),
    known(
        "biome",
        WEB,
        &["format", "--stdin-file-path", FILE],
        Used::File(&["biome.json", "biome.jsonc"]),
    ),
    known("zig", &["zig"], &["fmt", "--stdin"], Used::Language),
    known(
        "zig",
        &["zon"],
        &["fmt", "--stdin", "--zon"],
        Used::Language,
    ),
    known(
        "clang-format",
        C,
        &["--assume-filename", FILE],
        Used::File(&[".clang-format"]),
    ),
    known(
        "ktlint",
        &["kt", "kts"],
        &[
            "--format",
            "--log-level=none",
            "--stdin",
            "--stdin-path",
            FILE,
        ],
        Used::Maybe(&[".editorconfig"]),
    ),
    known(
        "ruff",
        PYTHON,
        &["format", "--quiet", "--stdin-filename", FILE, "-"],
        Used::Python,
    ),
    known(
        "black",
        PYTHON,
        &["--quiet", "--stdin-filename", FILE, "-"],
        Used::Python,
    ),
    known(
        "air",
        &["R"],
        &["format", "--stdin-file-path", FILE],
        Used::Maybe(&["air.toml", ".air.toml"]),
    ),
    known("rubocop", RUBY, RUBOCOP, Used::Maybe(&[".rubocop.yml"])),
    known(
        "standardrb",
        RUBY,
        STANDARD,
        Used::Maybe(&[".standard.yml"]),
    ),
    known("htmlbeautifier", &["erb"], &[], Used::Maybe(&[])),
    known(
        "dart",
        &["dart"],
        &["format", "--stdin-name", FILE],
        Used::Language,
    ),
    known(
        "ocamlformat",
        &["ml", "mli"],
        &["--name", FILE, "-"],
        Used::File(&[".ocamlformat"]),
    ),
    known(
        "terraform",
        &["tf", "tfvars"],
        &["fmt", "-"],
        Used::Language,
    ),
    known(
        "latexindent",
        &["tex"],
        &["-s", "-g", NOWHERE, "-"],
        Used::Maybe(&[]),
    ),
    known("gleam", &["gleam"], &["format", "--stdin"], Used::Language),
    known(
        "shfmt",
        &["sh", "bash"],
        &["--filename", FILE],
        Used::Maybe(&[".editorconfig"]),
    ),
    known("nixfmt", &["nix"], &["-"], Used::Maybe(&[])),
    known("rustfmt", &["rs"], &["--quiet"], Used::Language),
    known(
        "pint",
        &["php"],
        &["--quiet", "--stdin-filename", FILE],
        Used::Package("composer.json", ["require", "require-dev"]),
    ),
    known(
        "ormolu",
        &["hs"],
        &["--stdin-input-file", FILE],
        Used::Maybe(&[".ormolu"]),
    ),
    known(
        "cljfmt",
        &["clj", "cljs", "cljc", "edn"],
        &["fix", "--quiet", "-"],
        Used::Maybe(&[".cljfmt.edn", "cljfmt.edn"]),
    ),
    known("dfmt", &["d"], &[], Used::Maybe(&[".editorconfig"])),
];

/// Where a project keeps programs of its own.
const FOLDERS: [&str; 3] = ["node_modules/.bin", verify::VENV, "vendor/bin"];

/// How the files of a project are formatted after an edit. The default does nothing.
#[derive(Clone, Default)]
pub struct Format(Option<Arc<FormatConfig>>);

/// A formatter for one file.
struct Formatter<'a> {
    name: &'a str,
    /// The program and what follows it, with the file in its place.
    argv: Vec<String>,
    dir: PathBuf,
    env: Option<&'a BTreeMap<String, String>>,
    /// A command of the user works on the file itself. The known ones get the text.
    is_own: bool,
    formats_new: bool,
}

/// The text for a file, what is left to do with it once it is written, and what the model has to know,
/// which has seen its own words only.
pub(super) struct Formatted<'a> {
    pub text: String,
    pub note: String,
    then: Option<Formatter<'a>>,
}

impl Format {
    /// Formatters read settings of the project, and some of those are programs.
    pub fn new(config: &FormatConfig, trusted: bool) -> Result<Self> {
        for (name, one) in &config.programs {
            let is_known = KNOWN.iter().any(|known| known.program == name);
            let missing = match &one.command {
                _ if one.disabled => continue,
                Some(command) if command.first().is_none_or(String::is_empty) => {
                    "a program in `command`"
                }
                None if !is_known => "a `command`: Varuna does not know this formatter",
                Some(_) if !is_known && one.extensions.is_none() => "the `extensions` of its files",
                _ => continue,
            };
            return Err(Error::Config(format!(
                "`format.programs.{name}` needs {missing}"
            )));
        }
        Ok(Self(
            (trusted && config.after_edit).then(|| Arc::new(config.clone())),
        ))
    }

    /// `new` as the project writes it. `old` is what the file holds, `None` when there is none yet.
    pub(super) async fn text(
        &self,
        path: &Path,
        old: Option<&str>,
        new: String,
        ctx: &ToolCtx,
    ) -> Result<Formatted<'_>> {
        let mut note = String::new();
        // An empty file does not say how the project writes.
        let old = old.filter(|old| !old.trim().is_empty());
        let used = lock(&ctx.state).formatters.get(path).cloned();
        for one in self.formatters(path, &ctx.workspace) {
            if one.is_own {
                return Ok(Formatted {
                    text: new,
                    note: String::new(),
                    then: Some(one),
                });
            }
            let Some(plain) = Plain::new(&new) else {
                break;
            };
            // An edit that breaks a file for a moment must not end this.
            let unsure = old.filter(|_| used.as_deref() != Some(one.name));
            let was = unsure.map(|old| old.trim_start_matches('\u{feff}').replace("\r\n", "\n"));
            let (made, before) = match &was {
                Some(was) => tokio::join!(
                    one.format(&plain.text, &ctx.cancel),
                    one.format(was, &ctx.cancel)
                ),
                None if old.is_some() || one.formats_new => {
                    (one.format(&plain.text, &ctx.cancel).await, Ok(None))
                }
                None => continue,
            };
            if ctx.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            // What cannot be formatted was not formatted either.
            let before = before.ok().flatten().map(|text| text.replace("\r\n", "\n"));
            if was.is_some() && before != was {
                continue;
            }
            if !matches!(made, Ok(None)) {
                let mut state = lock(&ctx.state);
                state
                    .formatters
                    .insert(path.to_path_buf(), one.name.to_owned());
            }
            match made {
                Ok(Some(text)) => {
                    let note = changes(one.name, &plain.text, &text.replace("\r\n", "\n"));
                    let text = plain.like_it(&text, old.is_none());
                    return Ok(Formatted {
                        text,
                        note,
                        then: None,
                    });
                }
                Ok(None) => {}
                Err(why) => note = format!("Not formatted. {}: {why}", one.name),
            }
        }
        Ok(Formatted {
            text: new,
            note,
            then: None,
        })
    }

    /// Those that fit a file, the best first.
    fn formatters(&self, path: &Path, ws: &Workspace) -> Vec<Formatter<'_>> {
        let Some(config) = &self.0 else {
            return Vec::new();
        };
        let ending = path.extension().and_then(|ending| ending.to_str());
        let up = path.ancestors().skip(1);
        let up: Vec<&Path> = up.take_while(|dir| dir.starts_with(ws.root())).collect();
        let (Some(ending), Some(here)) = (ending, up.iter().find(|dir| dir.is_dir())) else {
            return Vec::new();
        };
        let ours = |one: &FormatterConfig| {
            let endings = one.extensions.as_ref();
            endings.map(|all| all.iter().any(|one| one.trim_start_matches('.') == ending))
        };
        let own = config.programs.iter().filter_map(|(name, one)| {
            let command = one.command.as_ref().filter(|_| !one.disabled)?;
            let known = || {
                let mut known = KNOWN.iter().filter(|known| known.program == name);
                known.any(|known| known.endings.contains(&ending))
            };
            ours(one).unwrap_or_else(known).then(|| Formatter {
                name,
                argv: with_file(command, path),
                dir: ws.root().to_path_buf(),
                env: Some(&one.environment),
                is_own: true,
                formats_new: true,
            })
        });
        let known = KNOWN.iter().filter_map(|known| {
            let set = config.programs.get(known.program);
            if set.is_some_and(|one| one.disabled || one.command.is_some()) {
                return None;
            }
            let fits = set.and_then(ours);
            if !fits.unwrap_or_else(|| known.endings.contains(&ending)) {
                return None;
            }
            let (must, named) = known.used.by(known.program, &up);
            let formats_new = set.is_some() || named.is_some();
            if must && !formats_new {
                return None;
            }
            let program = find(ws, &up, known.program)?;
            let mut argv = vec![program.to_str()?.to_owned()];
            argv.extend(with_file(known.args, path));
            if known.program == "rustfmt"
                && let Some(edition) = edition(&up)
            {
                argv.extend(["--edition".to_owned(), edition]);
            }
            Some(Formatter {
                name: known.program,
                argv,
                dir: named.unwrap_or(here).to_path_buf(),
                env: set.map(|one| &one.environment),
                is_own: false,
                formats_new,
            })
        });
        own.chain(known).collect()
    }
}

impl Formatted<'_> {
    /// Runs what works on the written file. Gives back what the file holds then, and the note about it.
    pub(super) async fn finish(self, path: &Path, ctx: &ToolCtx) -> Result<(String, String)> {
        let Some(one) = self.then else {
            return Ok((self.text, self.note));
        };
        let why = match one.run(None, &ctx.cancel).await {
            Ok(_) => match std::fs::read_to_string(path) {
                Ok(text) => {
                    let note = changes(one.name, &self.text, &text);
                    return Ok((text, note));
                }
                Err(error) => format!("it left no text behind: {error}"),
            },
            Err(why) => why.to_string(),
        };
        // It may have stopped halfway.
        write_atomic(path, self.text.as_bytes())?;
        Ok((self.text, format!("Not formatted. {}: {why}", one.name)))
    }
}

impl Used {
    /// Whether a project has to say that it uses it, and the folder where this one does.
    fn by<'a>(self, name: &str, up: &[&'a Path]) -> (bool, Option<&'a Path>) {
        let find = |says: &dyn Fn(&Path) -> bool| up.iter().copied().find(|dir| says(dir));
        let has = |files: &[&str]| find(&|dir| files.iter().any(|file| dir.join(file).is_file()));
        match self {
            Self::Language => (false, up.iter().copied().find(|dir| dir.is_dir())),
            Self::Maybe(files) => (false, has(files)),
            Self::File(files) => (true, has(files)),
            Self::Python => (true, find(&|dir| verify::uses([dir, dir], name))),
            Self::Package(list, parts) => {
                let package = match name {
                    "pint" => "laravel/pint",
                    name => name,
                };
                let names = |dir: &Path| {
                    // A list that cannot be read names nothing that anybody could use.
                    let list = std::fs::read(dir.join(list)).unwrap_or_default();
                    let list: serde_json::Value = serde_json::from_slice(&list).unwrap_or_default();
                    parts.iter().any(|part| list[part].get(package).is_some())
                };
                (true, find(&names))
            }
        }
    }
}

impl Formatter<'_> {
    /// `None` when it does not format such a file.
    async fn format(&self, text: &str, cancel: &CancellationToken) -> Result<Option<String>> {
        if self.name == "air" && !self.is_for_r(cancel).await {
            return Ok(None);
        }
        let made = self.run(Some(text), cancel).await;
        Ok(made?.filter(|made| !made.trim().is_empty() || text.trim().is_empty()))
    }

    /// There is another `air`, for Go. That one would start the project.
    async fn is_for_r(&self, cancel: &CancellationToken) -> bool {
        let mut command = process::program(&self.argv[0]);
        command.arg("--help").current_dir(&self.dir);
        let said = process::capture(command, None, LIMIT, MAX_CHANGES, cancel).await;
        said.is_ok_and(|said| {
            let said = String::from_utf8_lossy(&said.stdout).into_owned();
            let first = said.lines().next().unwrap_or("");
            first.contains("R language") && first.contains("formatter")
        })
    }

    /// What it printed for a text, `None` when it left that alone. An error is for the model.
    async fn run(&self, text: Option<&str>, cancel: &CancellationToken) -> Result<Option<String>> {
        let mut command = process::program(&self.argv[0]);
        command
            .args(&self.argv[1..])
            .current_dir(&self.dir)
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .envs(self.env.into_iter().flatten());
        let input = text.map(|text| text.as_bytes().to_vec());
        let ran = process::capture(command, input, LIMIT, MAX_TEXT, cancel).await?;
        let printed = String::from_utf8(ran.stdout);
        let why = match ran.end {
            End::Cancelled => return Err(Error::Cancelled),
            End::TimedOut | End::Stalled => format!("no answer within {} s", LIMIT.as_secs()),
            End::Exited if text.is_none() && self.is_done(ran.status) => return Ok(None),
            End::Exited if ran.cut => "its answer is too long".to_owned(),
            End::Exited if self.is_done(ran.status) => {
                return printed
                    .map(Some)
                    .map_err(|_| Error::tool("its answer is not UTF-8 text"));
            }
            End::Exited if text.is_some() && printed.as_deref().ok() == text => return Ok(None),
            End::Exited => {
                let lines = ran.stderr.lines().map(str::trim_end);
                let lines: Vec<&str> = lines.filter(|line| !line.is_empty()).take(4).collect();
                let said: String = lines.join("\n").chars().take(400).collect();
                format!("{}\n{said}", ran.status)
            }
        };
        Err(Error::tool(why.trim_end()))
    }

    fn is_done(&self, status: ExitStatus) -> bool {
        // `ktlint` has formatted then, and also found something that it cannot correct.
        status.success() || (self.name == "ktlint" && status.code() == Some(1))
    }
}

/// A text as every formatter can take it. Some of them drop the mark at its start or change its line ends.
struct Plain {
    text: String,
    has_mark: bool,
    is_crlf: bool,
}

impl Plain {
    /// `None` for a text with both kinds of line ends: nobody can say which one is meant.
    fn new(text: &str) -> Option<Self> {
        let body = text.strip_prefix('\u{feff}');
        let has_mark = body.is_some();
        let body = body.unwrap_or(text);
        let crlf = body.matches("\r\n").count();
        (crlf == 0 || crlf == body.matches('\n').count()).then(|| Self {
            text: body.replace("\r\n", "\n"),
            has_mark,
            is_crlf: crlf > 0,
        })
    }

    /// `made` with the mark and the line ends of this text. In a new file those of the formatter count.
    fn like_it(&self, made: &str, is_new: bool) -> String {
        let is_crlf = self.is_crlf || (is_new && made.contains("\r\n"));
        let made = made.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let made = match is_crlf {
            true => made.replace('\n', "\r\n"),
            false => made,
        };
        match self.has_mark {
            true => format!("\u{feff}{made}"),
            false => made,
        }
    }
}

/// What a formatter did with the words of the model. Its next edit has to find the new ones.
fn changes(name: &str, sent: &str, text: &str) -> String {
    if sent == text {
        return String::new();
    }
    let diff = TextDiff::from_lines(sent, text);
    let diff = diff.unified_diff().context_radius(1).to_string();
    match diff.len() > MAX_CHANGES {
        true => {
            format!("{name} then formatted it and changed a lot. Read it again before you edit it.")
        }
        false => {
            format!("{name} then formatted it, so these lines are not as you sent them:\n{diff}")
        }
    }
}

fn with_file(argv: &[impl AsRef<str>], path: &Path) -> Vec<String> {
    let path: Cow<str> = path.to_string_lossy();
    let argv = argv.iter().map(|word| word.as_ref().replace(FILE, &path));
    argv.collect()
}

/// The program of the project before the one of this computer. A copy of a project has none of its own.
fn find(ws: &Workspace, up: &[&Path], name: &str) -> Option<PathBuf> {
    let original = ws.original();
    let there = |dir: &&Path| {
        let inside = dir.strip_prefix(ws.root()).ok()?;
        Some(original.as_ref()?.root().join(inside))
    };
    let dirs = up.iter().map(|dir| dir.to_path_buf());
    let mut dirs = dirs.chain(up.iter().filter_map(there));
    let own = dirs.find_map(|dir| {
        let mut own = FOLDERS.iter().map(|folder| dir.join(folder).join(name));
        own.find_map(|path| process::find(&path))
    });
    own.or_else(|| process::find(Path::new(name)))
}

/// `cargo fmt` tells `rustfmt` the edition, which does not look for it by itself.
fn edition(up: &[&Path]) -> Option<String> {
    let manifests = up.iter().filter_map(|dir| {
        let text = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
        toml::from_str::<toml::Table>(&text).ok()
    });
    let manifests: Vec<toml::Table> = manifests.collect();
    let own = manifests.first()?.get("package")?.get("edition")?;
    if let Some(edition) = own.as_str() {
        return Some(edition.to_owned());
    }
    let shared = |manifest: &toml::Table| {
        let package = manifest.get("workspace")?.get("package")?;
        Some(package.get("edition")?.as_str()?.to_owned())
    };
    manifests.iter().find_map(shared)
}
