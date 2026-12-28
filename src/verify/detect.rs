//! Which commands verify which project.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::Rung;
use super::run::Job;
use crate::process::find;
use crate::workspace::slashed;

/// Where a Python environment keeps its programs.
const VENV: &str = if cfg!(windows) {
    ".venv/Scripts"
} else {
    ".venv/bin"
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Cargo,
    Node,
    Python,
    Go,
}

const KINDS: [Kind; 4] = [Kind::Cargo, Kind::Node, Kind::Python, Kind::Go];

impl Kind {
    fn manifests(self) -> &'static [&'static str] {
        match self {
            Self::Cargo => &["Cargo.toml"],
            Self::Node => &["package.json"],
            Self::Python => &[
                "pyproject.toml",
                "setup.py",
                "setup.cfg",
                "requirements.txt",
            ],
            Self::Go => &["go.mod"],
        }
    }

    fn of_source(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "rs" => Some(Self::Cargo),
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "vue" | "svelte" => {
                Some(Self::Node)
            }
            "py" | "pyi" => Some(Self::Python),
            "go" => Some(Self::Go),
            _ => None,
        }
    }
}

/// The projects to verify, each with the changed files (absolute) that belong to it.
pub(super) type Projects = BTreeMap<(Kind, PathBuf), Vec<PathBuf>>;

/// The nearest manifest to each changed file; with nothing changed, the root's manifests and those
/// of other kinds up to two levels down. More of the root's own kind belong to its workspace.
pub(super) fn projects(root: &Path, changed: &[PathBuf]) -> Projects {
    let mut found = Projects::new();
    for file in changed {
        let file = root.join(file);
        let own = Kind::of_source(&file);
        let nearest = file
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(root))
            .find_map(|dir| {
                let kinds: Vec<Kind> = KINDS
                    .into_iter()
                    .filter(|k| own.is_none_or(|o| o == *k))
                    .filter(|k| k.manifests().iter().any(|m| dir.join(m).is_file()))
                    .collect();
                (!kinds.is_empty()).then(|| (dir.to_path_buf(), kinds))
            });
        if let Some((dir, kinds)) = nearest {
            for kind in kinds {
                found
                    .entry((kind, dir.clone()))
                    .or_default()
                    .push(file.clone());
            }
        }
    }
    if changed.is_empty() {
        let has = |kind: &Kind, dir: &Path| kind.manifests().iter().any(|m| dir.join(m).is_file());
        let own: Vec<Kind> = KINDS.into_iter().filter(|kind| has(kind, root)).collect();
        for kind in &own {
            found.insert((*kind, root.to_path_buf()), Vec::new());
        }
        for file in crate::graph::walk(root).filter(|file| file.depth() <= 3) {
            // Beside a real project a list of packages is a helper script's.
            let helper = !own.is_empty() && file.file_name() == "requirements.txt";
            let name = file.file_name().to_str().filter(|_| !helper);
            for kind in KINDS.into_iter().filter(|kind| !own.contains(kind)) {
                if name.is_some_and(|name| kind.manifests().contains(&name))
                    && let Some(dir) = file.path().parent()
                {
                    found.entry((kind, dir.to_path_buf())).or_default();
                }
            }
        }
    }
    found
}

/// Every command for one rung of one project.
pub(super) fn jobs(
    root: &Path,
    kind: Kind,
    dir: &Path,
    changed: &[PathBuf],
    rung: Rung,
) -> Vec<Job> {
    let job = |argv: Vec<String>| Job {
        rung,
        argv,
        dir: dir.to_path_buf(),
        scope: changed
            .iter()
            .map(|f| f.strip_prefix(root).unwrap_or(f).to_path_buf())
            .collect(),
        output_fails: false,
    };
    let words = |line: &str| job(line.split(' ').map(String::from).collect());
    match kind {
        Kind::Cargo => match rung {
            Rung::Format => vec![words("cargo fmt --check")],
            Rung::Lint => vec![words("cargo clippy --all-targets")],
            Rung::Diagnostics => vec![words("cargo check --all-targets")],
            Rung::Test => vec![words("cargo test")],
            Rung::Syntax => vec![],
        },
        Kind::Go => match rung {
            Rung::Format => vec![Job {
                output_fails: true,
                ..words("gofmt -l .")
            }],
            Rung::Diagnostics => vec![words("go vet ./...")],
            Rung::Test => {
                let whole = changed.is_empty()
                    || changed
                        .iter()
                        .any(|f| f.extension().is_none_or(|e| e != "go"));
                let packages: BTreeSet<String> = changed
                    .iter()
                    .filter_map(|f| f.parent().filter(|d| d.is_dir())?.strip_prefix(dir).ok())
                    .map(|p| format!("./{}", slashed(p)))
                    .collect();
                if whole || packages.is_empty() {
                    vec![words("go test ./...")]
                } else {
                    let mut argv = vec!["go".to_string(), "test".to_string()];
                    argv.extend(packages);
                    vec![job(argv)]
                }
            }
            _ => vec![],
        },
        Kind::Python => {
            let local = |tool: &str| {
                [dir, root]
                    .iter()
                    .map(|d| d.join(VENV).join(tool))
                    .find(|p| find(p).is_some())
                    .map(|p| p.display().to_string())
            };
            let tool = |name: &str| local(name).unwrap_or_else(|| name.to_string());
            let argv = |name: &str, args: &[&str]| {
                job(std::iter::once(tool(name))
                    .chain(args.iter().map(|a| a.to_string()))
                    .collect())
            };
            match rung {
                Rung::Format => vec![argv("ruff", &["format", "--check", "."])],
                Rung::Lint => vec![argv("ruff", &["check", "."])],
                Rung::Diagnostics => {
                    let wants_mypy = dir.join("mypy.ini").is_file()
                        || std::fs::read_to_string(dir.join("pyproject.toml"))
                            .is_ok_and(|t| t.contains("[tool.mypy"));
                    let has = |name: &str| local(name).is_some() || find(Path::new(name)).is_some();
                    if wants_mypy || (!has("pyright") && has("mypy")) {
                        vec![argv("mypy", &["."])]
                    } else {
                        vec![argv("pyright", &[])]
                    }
                }
                Rung::Test => {
                    // Only a change made entirely of test files says which tests are affected.
                    let narrow = !changed.is_empty()
                        && changed.iter().all(|f| is_python_test(f) && f.is_file());
                    let mut job = argv("pytest", &[]);
                    if narrow {
                        job.argv.extend(
                            changed
                                .iter()
                                .filter_map(|f| f.strip_prefix(dir).ok().map(slashed)),
                        );
                    }
                    vec![job]
                }
                Rung::Syntax => vec![],
            }
        }
        Kind::Node => node(root, dir, rung).map(job).into_iter().collect(),
    }
}

fn is_python_test(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".py"))
        .is_some_and(|n| n.starts_with("test_") || n.ends_with("_test"))
}

fn node(root: &Path, dir: &Path, rung: Rung) -> Option<Vec<String>> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
    let up = || dir.ancestors().take_while(|d| d.starts_with(root));
    let manager = up()
        .find_map(|d| {
            [
                ("pnpm-lock.yaml", "pnpm"),
                ("yarn.lock", "yarn"),
                ("bun.lock", "bun"),
                ("bun.lockb", "bun"),
            ]
            .into_iter()
            .chain([("package-lock.json", "npm")])
            .find(|(lock, _)| d.join(lock).is_file())
            .map(|(_, manager)| manager)
        })
        .unwrap_or("npm");
    let names: &[&str] = match rung {
        Rung::Format => &["format:check", "fmt:check"],
        Rung::Lint => &["lint"],
        Rung::Diagnostics => &["typecheck", "type-check"],
        Rung::Test => &["test"],
        Rung::Syntax => &[],
    };
    let script = names.iter().find(|name| {
        manifest["scripts"][**name]
            .as_str()
            .is_some_and(|s| !s.contains("no test specified"))
    });
    if let Some(script) = script {
        return Some(vec![manager.into(), "run".into(), (*script).into()]);
    }
    let typescript = ["dependencies", "devDependencies"]
        .iter()
        .any(|k| manifest[k].get("typescript").is_some());
    if rung != Rung::Diagnostics || !typescript {
        return None;
    }
    // The installed compiler only: a package runner could download one.
    let tsc = up()
        .map(|d| d.join("node_modules/.bin/tsc"))
        .find(|p| p.is_file())
        .map_or_else(|| "tsc".to_string(), |p| p.display().to_string());
    Some(vec![tsc, "--noEmit".into()])
}
