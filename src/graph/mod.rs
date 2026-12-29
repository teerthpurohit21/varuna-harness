//! The code graph: indexed once, invalidated by content hash, queried under a budget.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::workspace::{Workspace, slashed};
use crate::{Error, Result, state};

mod extract;
pub mod syntax;

use extract::{Def, extract};
use syntax::Lang;

const SCHEMA: u32 = 1;
/// Code files in one index. Past this, startup, memory and the index file grow without helping a search.
const MAX_FILES: usize = 20_000;
pub(crate) const MAX_FILE_BYTES: u64 = 1_000_000;
/// Characters kept free to say how many matches did not fit.
const CUT_NOTE: usize = 60;
/// A name defined in more files than this says nothing about who depends on whom.
const COMMON_NAME: usize = 5;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct RefreshStats {
    pub files: usize,
    pub reused: usize,
    pub parsed: usize,
    pub removed: usize,
    /// The project has more code files than the index holds.
    pub partial: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    mtime: u64,
    size: u64,
    hash: String,
    defs: Vec<Def>,
    refs: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
struct Index {
    version: u32,
    files: BTreeMap<String, Entry>,
}

/// Persisted at `.varuna/graph.json`.
pub struct Graph {
    root: PathBuf,
    index: PathBuf,
    files: BTreeMap<String, Entry>,
    /// Defining file to the files that reference it.
    dependents: HashMap<String, BTreeSet<String>>,
    rank: HashMap<String, f64>,
    stats: RefreshStats,
    /// Files that answers leave out.
    hidden: Box<dyn Fn(&Path) -> bool + Send>,
}

/// Gitignore-aware files under `root`. Symlinks are skipped, so nothing leaves the workspace.
pub(crate) fn walk(root: &Path) -> impl Iterator<Item = ignore::DirEntry> {
    WalkBuilder::new(root)
        .require_git(false)
        .parents(false)
        .filter_entry(|e| {
            let name = e.file_name();
            name != "node_modules"
                && name != "__pycache__"
                && !(name == "target" && e.path().join("CACHEDIR.TAG").exists())
        })
        .build()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
}

impl Graph {
    /// Load the saved index (discarding a corrupt or old one) and refresh it.
    pub fn open(workspace: &Workspace) -> Result<Self> {
        if workspace.is_wide() {
            return Err(Error::tool(format!(
                "{} is too wide to index. Start Varuna in a project folder.",
                workspace.root().display()
            )));
        }
        let index = workspace.state_dir().join("graph.json");
        state::check(&index)?;
        Self::open_at(workspace.root(), index)
    }

    fn open_at(root: &Path, index: PathBuf) -> Result<Self> {
        let files = std::fs::read(&index)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Index>(&bytes).ok())
            .filter(|i| i.version == SCHEMA)
            .map(|i| i.files)
            .unwrap_or_default();
        let mut graph = Self {
            root: root.to_path_buf(),
            index,
            files,
            dependents: HashMap::new(),
            rank: HashMap::new(),
            stats: RefreshStats::default(),
            hidden: Box::new(|_| false),
        };
        graph.stats = graph.refresh()?;
        Ok(graph)
    }

    /// Never names the files that `hidden` says yes to. It gets whole paths.
    pub fn without(self, hidden: impl Fn(&Path) -> bool + Send + 'static) -> Self {
        Self {
            hidden: Box::new(hidden),
            ..self
        }
    }

    fn hides(&self, file: &str) -> bool {
        (self.hidden)(&self.root.join(file))
    }

    /// Re-parse only files whose content hash changed. Gitignore-aware.
    pub fn refresh(&mut self) -> Result<RefreshStats> {
        self.refresh_up_to(MAX_FILES)
    }

    fn refresh_up_to(&mut self, max_files: usize) -> Result<RefreshStats> {
        let mut old = std::mem::take(&mut self.files);
        let mut stale = Vec::new();
        let mut stats = RefreshStats::default();
        for found in walk(&self.root) {
            let path = found.path();
            if Lang::of(path).is_none() {
                continue;
            }
            if self.files.len() + stale.len() == max_files {
                stats.partial = true;
                break;
            }
            let Ok(meta) = found.metadata() else { continue };
            if meta.len() > MAX_FILE_BYTES {
                continue;
            }
            let relative = path.strip_prefix(&self.root).ok();
            let Some(name) = relative.filter(|p| p.to_str().is_some()).map(slashed) else {
                continue;
            };
            let name = name.as_str();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64);
            match old.remove(name) {
                Some(entry) if entry.mtime == mtime && entry.size == meta.len() => {
                    stats.reused += 1;
                    self.files.insert(name.to_string(), entry);
                }
                previous => stale.push((name.to_string(), mtime, meta.len(), previous)),
            }
        }
        stats.removed = old.len();
        let dirty = !stale.is_empty() || stats.removed > 0;

        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(4);
        let chunk = stale.len().div_ceil(threads).max(1);
        let root = &self.root;
        let results: Vec<(String, Entry, bool)> = std::thread::scope(|scope| {
            let workers: Vec<_> = stale
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .filter_map(|(name, mtime, size, previous)| {
                                let bytes = std::fs::read(root.join(name)).ok()?;
                                let hash = format!("{:x}", Sha256::digest(&bytes));
                                let (mtime, size) = (*mtime, *size);
                                if let Some(p) = previous.as_ref().filter(|p| p.hash == hash) {
                                    let entry = Entry {
                                        mtime,
                                        size,
                                        ..p.clone()
                                    };
                                    return Some((name.clone(), entry, false));
                                }
                                // Binary or non-UTF-8 files are remembered, empty, so they are not reread.
                                let text = std::str::from_utf8(&bytes)
                                    .ok()
                                    .filter(|t| !t.contains('\0'));
                                let (defs, refs) = match (text, Lang::of(Path::new(name))) {
                                    (Some(text), Some(lang)) => extract(lang, text),
                                    _ => Default::default(),
                                };
                                Some((
                                    name.clone(),
                                    Entry {
                                        mtime,
                                        size,
                                        hash,
                                        defs,
                                        refs,
                                    },
                                    true,
                                ))
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap_or_default())
                .collect()
        });
        for (name, entry, parsed) in results {
            if parsed {
                stats.parsed += 1;
            } else {
                stats.reused += 1;
            }
            self.files.insert(name, entry);
        }
        stats.files = self.files.len();
        if dirty {
            self.save()?;
        }
        if dirty || self.rank.is_empty() {
            self.link();
        }
        self.stats = stats;
        Ok(stats)
    }

    fn save(&mut self) -> Result<()> {
        let parent = self
            .index
            .parent()
            .ok_or_else(|| Error::Other("graph index has no parent".into()))?;
        state::folder(parent)?;
        let index = Index {
            version: SCHEMA,
            files: std::mem::take(&mut self.files),
        };
        let written = (|| -> Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            let mut out = std::io::BufWriter::new(file.as_file_mut());
            serde_json::to_writer(&mut out, &index)?;
            out.flush()?;
            drop(out);
            file.persist(&self.index).map_err(|e| Error::Io(e.error))?;
            Ok(())
        })();
        self.files = index.files;
        written
    }

    fn link(&mut self) {
        // Names only link within one language family.
        let family = |name: &str| match Lang::of(Path::new(name)) {
            Some(Lang::Ts | Lang::Tsx) => Some(Lang::Js),
            other => other,
        };
        let mut defined: HashMap<(Option<Lang>, &str), BTreeSet<&str>> = HashMap::new();
        for (file, entry) in &self.files {
            for def in &entry.defs {
                defined
                    .entry((family(file), &def.name))
                    .or_default()
                    .insert(file);
            }
        }
        let mut dependents: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut out: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for (file, entry) in &self.files {
            let lang = family(file);
            for name in &entry.refs {
                let Some(targets) = defined.get(&(lang, name.as_str())) else {
                    continue;
                };
                // A file that defines the name itself is not depending on anyone else's.
                if targets.len() > COMMON_NAME || targets.contains(file.as_str()) {
                    continue;
                }
                for target in targets {
                    out.entry(file).or_default().insert(target);
                    dependents
                        .entry(target.to_string())
                        .or_default()
                        .insert(file.clone());
                }
            }
        }
        // PageRank over file references.
        let count = self.files.len().max(1) as f64;
        let mut rank: HashMap<&str, f64> = self
            .files
            .keys()
            .map(|f| (f.as_str(), 1.0 / count))
            .collect();
        for _ in 0..15 {
            let mut next: HashMap<&str, f64> = rank.keys().map(|f| (*f, 0.15 / count)).collect();
            for (file, targets) in &out {
                let share = 0.85 * rank.get(file).copied().unwrap_or(0.0) / targets.len() as f64;
                for target in targets {
                    *next.entry(target).or_default() += share;
                }
            }
            rank = next;
        }
        // Scaled so that 1.0 is an average file.
        self.rank = rank
            .into_iter()
            .map(|(f, r)| (f.to_string(), r * count))
            .collect();
        self.dependents = dependents;
    }

    /// Ranked symbols and files for a question, with `path:line` for each, within `max_tokens`.
    /// `scope` limits results to these workspace-relative prefixes; empty means everything.
    pub fn query(&self, question: &str, scope: &[String], max_tokens: usize) -> String {
        let answer = self.search(question, scope, max_tokens);
        if !self.stats.partial {
            return answer;
        }
        format!(
            "{answer}\n[The index covers only {} files of this project. Use grep for the rest.]",
            self.stats.files
        )
    }

    fn search(&self, question: &str, scope: &[String], max_tokens: usize) -> String {
        let terms: BTreeSet<String> = question
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .flat_map(words)
            .filter(|w| w.len() > 1 && !STOPWORDS.contains(&w.as_str()))
            .collect();
        let named: BTreeSet<&str> = question
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .collect();
        let mut hits = Vec::new();
        let mut outside = 0;
        for (file, entry) in &self.files {
            let path_words: BTreeSet<String> = file
                .split(|c: char| !c.is_alphanumeric())
                .flat_map(words)
                .collect();
            let path_score = terms.iter().filter(|t| path_words.contains(*t)).count() as f64;
            let rank = self.rank.get(file).copied().unwrap_or(0.0).min(20.0) / 20.0;
            for def in &entry.defs {
                let name: Vec<String> = words(&def.name);
                let mut score = if named.contains(def.name.as_str()) {
                    10.0
                } else {
                    0.0
                };
                for term in &terms {
                    if name.contains(term) {
                        score += 3.0;
                    } else if term.len() > 2 && name.iter().any(|w| w.starts_with(term.as_str())) {
                        score += 1.0;
                    }
                }
                if score + path_score == 0.0 || self.hides(file) {
                    continue;
                }
                if in_scope(file, scope) {
                    hits.push((score + path_score + rank, file, def));
                } else {
                    outside += 1;
                }
            }
        }
        hits.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| (a.1, a.2.line).cmp(&(b.1, b.2.line)))
        });
        let mut out = Budget::new(max_tokens);
        if outside > 0 {
            out.line(&format!(
                "({outside} more matches outside the requested scope)"
            ));
        }
        if hits.is_empty() {
            out.line("No symbols match. Search the text with grep instead.");
        }
        let reserve = out.left.min(CUT_NOTE);
        out.left -= reserve;
        let fits = |(_, file, def): &&(f64, &String, &Def)| {
            out.line(&format!("{file}:{} {}", def.line, def.signature))
        };
        let shown = hits.iter().take_while(fits).count();
        out.left += reserve;
        if shown < hits.len() {
            let missing = hits.len() - shown;
            out.line(&format!(
                "({missing} more matches did not fit; ask for less)"
            ));
        }
        out.text
    }

    /// Short map of the most referenced files and their main symbols.
    pub fn repo_map(&self, scope: &[String], max_tokens: usize) -> String {
        let mut files: Vec<(&String, &Entry)> = self
            .files
            .iter()
            .filter(|(f, e)| !e.defs.is_empty() && in_scope(f, scope) && !self.hides(f))
            .collect();
        let rank = |f: &str| self.rank.get(f).copied().unwrap_or(0.0);
        files.sort_by(|a, b| rank(b.0).total_cmp(&rank(a.0)).then_with(|| a.0.cmp(b.0)));
        let mut out = Budget::new(max_tokens);
        for (file, entry) in files {
            if !out.line(file) {
                break;
            }
            for def in entry.defs.iter().take(8) {
                if !out.line(&format!("  {file}:{} {}", def.line, def.signature)) {
                    return out.text;
                }
            }
        }
        out.text
    }

    /// Files that reference something defined in `path`. Nearest first.
    pub fn dependents(&self, path: &Path) -> Vec<PathBuf> {
        let relative = path.strip_prefix(&self.root).unwrap_or(path);
        let relative = relative.strip_prefix(".").unwrap_or(relative);
        let Some(found) = self.dependents.get(&slashed(relative)) else {
            return Vec::new();
        };
        let shared = |other: &Path| {
            relative
                .components()
                .zip(other.components())
                .take_while(|(a, b)| a == b)
                .count()
        };
        let mut files: Vec<PathBuf> = found.iter().map(PathBuf::from).collect();
        files.sort_by(|a, b| shared(b).cmp(&shared(a)).then_with(|| a.cmp(b)));
        files
    }
}

const STOPWORDS: [&str; 22] = [
    "the", "is", "are", "of", "to", "in", "on", "and", "or", "for", "how", "what", "where", "does",
    "do", "it", "this", "that", "with", "an", "be", "we",
];

/// `parseHTTPRequest_v2` to `parse`, `http`, `request`, `v2`.
fn words(identifier: &str) -> Vec<String> {
    let chars: Vec<char> = identifier.chars().collect();
    let mut words = vec![String::new()];
    for (i, &c) in chars.iter().enumerate() {
        let boundary = i > 0
            && c.is_uppercase()
            && (chars[i - 1].is_lowercase()
                || chars[i - 1].is_numeric()
                || chars.get(i + 1).is_some_and(|n| n.is_lowercase()));
        if c == '_' || boundary {
            words.push(String::new());
        }
        if c != '_' {
            words
                .last_mut()
                .into_iter()
                .for_each(|w| w.extend(c.to_lowercase()));
        }
    }
    words.retain(|w| !w.is_empty());
    words
}

fn in_scope(file: &str, scope: &[String]) -> bool {
    scope.is_empty()
        || scope.iter().any(|s| {
            let prefix = s.trim_start_matches("./");
            prefix.is_empty() || prefix == "." || Path::new(file).starts_with(prefix)
        })
}

/// Output that never exceeds `max_tokens`, estimated as four characters each.
struct Budget {
    text: String,
    left: usize,
}

impl Budget {
    fn new(max_tokens: usize) -> Self {
        Self {
            text: String::new(),
            left: max_tokens.saturating_mul(4),
        }
    }

    fn line(&mut self, line: &str) -> bool {
        let cost = line.chars().count() + 1;
        if cost > self.left {
            return false;
        }
        self.left -= cost;
        self.text.push_str(line);
        self.text.push('\n');
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, name: &str, text: &str) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn fixture() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        write(
            r,
            "src/a.rs",
            "pub fn parseHttpRequest(x: u32) {}\npub struct Ledger;\n",
        );
        write(
            r,
            "src/b.rs",
            "fn caller(l: Ledger) { parseHttpRequest(1); }\n",
        );
        write(
            r,
            "web/c.py",
            "MAX_SIZE = 3\nclass Widget:\n    def render(self):\n        pass\n",
        );
        write(
            r,
            "web/d.ts",
            "export const limit = 1;\nexport interface Shape {}\n",
        );
        write(
            r,
            "g/e.go",
            "package g\nconst Max = 1\ntype T struct{}\nfunc (t T) Run() {}\n",
        );
        write(r, "skipped/f.rs", "fn ignored_thing() {}\n");
        write(r, ".gitignore", "skipped/\n");
        write(r, "blob.py", "def x\0yz(): pass\n");
        write(r, "huge.py", &"def huge_fn(): pass\n".repeat(60_000));
        let ws = Workspace::at(r).unwrap();
        (dir, ws)
    }

    #[test]
    fn indexes_queries_and_links() {
        let (_dir, ws) = fixture();
        let graph = Graph::open(&ws).unwrap();
        assert_eq!(
            graph.stats.parsed, 6,
            "ignored and oversized files are not indexed"
        );
        let hit = graph.query("how do we parse an http request?", &[], 500);
        assert!(
            hit.starts_with("src/a.rs:1 pub fn parseHttpRequest(x: u32)"),
            "{hit}"
        );
        let all = graph.repo_map(&[], 2000);
        for symbol in [
            "MAX_SIZE", "Widget", "render", "limit", "Shape", "Max", "Run",
        ] {
            assert!(all.contains(symbol), "{symbol} missing from {all}");
        }
        assert!(!all.contains("ignored_thing") && !all.contains("huge_fn"));
        assert_eq!(
            graph.dependents(Path::new("src/a.rs")),
            [PathBuf::from("src/b.rs")]
        );
        assert!(graph.dependents(&ws.root().join("src/a.rs")).len() == 1);
        assert!(graph.dependents(Path::new("../x.rs")).is_empty());
    }

    #[test]
    fn scope_and_budget_are_respected() {
        let (_dir, ws) = fixture();
        let graph = Graph::open(&ws).unwrap();
        let scoped = graph.query("ledger widget", &["web".into()], 500);
        assert!(scoped.contains("web/c.py") && !scoped.contains("src/a.rs:"));
        assert!(scoped.contains("outside the requested scope"));
        assert!(!graph.query("ledger", &["../".into()], 500).contains("src/"));
        for budget in [0, 1, 10, 30] {
            assert!(graph.query("ledger parse widget", &[], budget).len() <= budget * 4);
            assert!(graph.repo_map(&[], budget).len() <= budget * 4);
        }
    }

    #[test]
    fn a_huge_project_gets_a_partial_index_that_says_so() {
        let (_dir, ws) = fixture();
        let mut graph = Graph::open(&ws).unwrap();
        assert!(!graph.query("parse", &[], 500).contains("covers only"));
        assert_eq!(graph.refresh_up_to(3).unwrap().files, 3);
        assert!(
            graph
                .query("parse", &[], 500)
                .contains("covers only 3 files")
        );
        assert!(Graph::open(&Workspace::at("/").unwrap()).is_err());
    }

    #[test]
    fn refresh_reuses_invalidates_and_recovers() {
        let (dir, ws) = fixture();
        Graph::open(&ws).unwrap();
        let mut graph = Graph::open(&ws).unwrap();
        assert_eq!((graph.stats.parsed, graph.stats.reused), (0, 6));

        // Touched but identical: hashed, not reparsed.
        let b = dir.path().join("src/b.rs");
        std::fs::File::options()
            .write(true)
            .open(&b)
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        assert_eq!(graph.refresh().unwrap().parsed, 0);

        write(dir.path(), "src/a.rs", "pub fn renamed_entry() {}\n");
        std::fs::remove_file(dir.path().join("web/d.ts")).unwrap();
        let stats = graph.refresh().unwrap();
        assert_eq!((stats.parsed, stats.removed, stats.files), (1, 1, 5));
        assert!(
            !graph
                .query("parse http request", &[], 500)
                .contains("src/a.rs")
        );
        assert!(graph.dependents(Path::new("src/a.rs")).is_empty());

        for bad in ["not json", r#"{"version":0,"files":{}}"#] {
            std::fs::write(ws.state_dir().join("graph.json"), bad).unwrap();
            assert_eq!(Graph::open(&ws).unwrap().stats.parsed, 5);
        }
    }

    #[test]
    fn symlinks_out_of_the_workspace_are_not_followed() {
        if !crate::workspace::can_link() {
            return;
        }
        let (dir, ws) = fixture();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "s.rs", "fn secret_outside() {}\n");
        crate::workspace::symlink(outside.path(), dir.path().join("link")).unwrap();
        crate::workspace::symlink(outside.path().join("s.rs"), dir.path().join("s.rs")).unwrap();
        assert!(
            !Graph::open(&ws)
                .unwrap()
                .repo_map(&[], 5000)
                .contains("secret_outside")
        );

        let (_dir, ws) = fixture();
        crate::workspace::symlink(outside.path(), ws.state_dir()).unwrap();
        assert!(Graph::open(&ws).is_err());
    }

    /// `VARUNA_BENCH=/some/tree cargo test --lib graph::tests::bench -- --ignored --nocapture`
    #[test]
    #[ignore = "measurement, needs VARUNA_BENCH"]
    fn bench() {
        let Ok(tree) = std::env::var("VARUNA_BENCH") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        for pass in ["cold", "warm"] {
            let start = std::time::Instant::now();
            let graph = Graph::open_at(Path::new(&tree), dir.path().join("graph.json")).unwrap();
            println!("{pass}: {:?} in {:?}", graph.stats, start.elapsed());
            let start = std::time::Instant::now();
            graph.query("parse http request headers", &[], 1000);
            println!("query: {:?}", start.elapsed());
        }
    }

    #[test]
    fn an_answer_that_was_cut_says_how_much_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (0..400)
            .map(|i| format!("pub fn parse_thing_{i}() {{}}\n"))
            .collect();
        write(dir.path(), "a.rs", &text);
        let graph = Graph::open(&Workspace::at(dir.path()).unwrap()).unwrap();
        let answer = graph.query("parse", &[], 100);
        let shown = answer.matches("a.rs:").count();
        assert!(shown > 5 && answer.len() <= 400, "{answer}");
        assert!(
            answer.contains(&format!("{} more matches", 400 - shown)),
            "{answer}"
        );
        assert!(
            !graph
                .query("parse_thing_7", &[], 100_000)
                .contains("more matches")
        );
    }

    #[test]
    fn the_index_is_not_written_through_a_link_to_a_file_of_the_project() {
        if !crate::workspace::can_link() {
            return;
        }
        let (dir, ws) = fixture();
        let own = "fn own() {}\n";
        write(dir.path(), "own.rs", own);
        std::fs::create_dir(ws.state_dir()).unwrap();
        crate::workspace::symlink("../own.rs", ws.state_dir().join("graph.json")).unwrap();
        // The link itself may be replaced.
        let _ = Graph::open(&ws);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("own.rs")).unwrap(),
            own
        );
    }
}
