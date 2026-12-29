//! Which commands verify which project.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::Rung;
use super::run::Job;
use crate::process::find;
use crate::workspace::slashed;

/// Where a Python environment keeps its programs.
pub(crate) const VENV: &str = if cfg!(windows) {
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

/// Where a Python project names the programs that it is worked on with.
const PYTHON_LISTS: [&str; 7] = [
    ".pre-commit-config.yaml",
    "Pipfile",
    "noxfile.py",
    "pyproject.toml",
    "setup.cfg",
    "setup.py",
    "tox.ini",
];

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

    /// Whether what a check of this rung says can depend on the file. What reads more than its own
    /// language says yes: a build can take in any file, and a script of a project can check any.
    fn reads(self, rung: Rung, file: &Path) -> bool {
        let ending = file.extension().and_then(|e| e.to_str()).unwrap_or("");
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        match (self, rung) {
            (Self::Python, Rung::Format | Rung::Lint | Rung::Diagnostics) => {
                matches!(ending, "py" | "pyi" | "ipynb" | "toml" | "cfg" | "ini")
                    || is_requirements(name)
                    || matches!(name, "pyrightconfig.json" | "Pipfile")
            }
            (Self::Cargo, Rung::Format) => matches!(ending, "rs" | "toml"),
            (Self::Go, Rung::Format) => ending == "go",
            _ => true,
        }
    }

    pub(super) fn of_source(path: &Path) -> Option<Self> {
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
    if !changed.is_empty() && !changed.iter().any(|file| kind.reads(rung, file)) {
        return Vec::new();
    }
    let scope = changed.iter().map(|f| f.strip_prefix(root).unwrap_or(f));
    let scope: Vec<PathBuf> = scope.map(Path::to_path_buf).collect();
    let job = |argv: Vec<String>| Job {
        kind: Some(kind),
        scope: scope.clone(),
        ..Job::new(rung, argv, dir)
    };
    let words = |line: &str| job(line.split(' ').map(String::from).collect());
    match kind {
        Kind::Cargo => match rung {
            Rung::Format => vec![words("cargo fmt --check")],
            Rung::Lint => vec![words("cargo clippy --all-targets")],
            Rung::Diagnostics => vec![words("cargo check --all-targets")],
            // Without the flag the tests of a target are not run after one that fails.
            Rung::Test => vec![words("cargo test --no-fail-fast")],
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
                    vec![Job {
                        targets: packages.into_iter().collect(),
                        ..words("go test")
                    }]
                }
            }
            _ => vec![],
        },
        Kind::Python => {
            let places = [dir, root];
            let argv = |name: &str, args: &[&str]| {
                let tool = local(places, name).unwrap_or_else(|| name.to_string());
                let args = args.iter().map(|a| a.to_string());
                job(std::iter::once(tool).chain(args).collect())
            };
            // Being installed on this computer says nothing about the project.
            let used = |name: &str, args: &[&str]| {
                uses(places, name)
                    .then(|| argv(name, args))
                    .into_iter()
                    .collect()
            };
            match rung {
                Rung::Format => used("ruff", &["format", "--check", "."]),
                Rung::Lint => used("ruff", &["check", "."]),
                Rung::Diagnostics => [used("mypy", &["."]), used("pyright", &[])].concat(),
                Rung::Test => {
                    // Only a change made entirely of test files says which tests are affected.
                    let narrow = !changed.is_empty()
                        && changed.iter().all(|f| is_python_test(f) && f.is_file());
                    // Without the flag no test runs at all when one file cannot be read.
                    let mut job = argv("pytest", &["--continue-on-collection-errors"]);
                    if narrow {
                        let names = changed.iter().filter_map(|f| f.strip_prefix(dir).ok());
                        job.targets = names.map(slashed).collect();
                    }
                    vec![job]
                }
                Rung::Syntax => vec![],
            }
        }
        Kind::Node => node(root, dir, rung).map(job).into_iter().collect(),
    }
}

/// The program in the environment of the project, when it has it.
fn local(places: [&Path; 2], tool: &str) -> Option<String> {
    let mut found = places.iter().map(|dir| dir.join(VENV).join(tool));
    let found = found.find(|path| find(path).is_some())?;
    Some(found.display().to_string())
}

/// Whether the project says that it is checked with this tool: by a setting for it, by naming it, or
/// by having it in its environment.
pub(crate) fn uses(places: [&Path; 2], tool: &str) -> bool {
    let settings: &[&str] = match tool {
        "mypy" => &["mypy.ini", ".mypy.ini"],
        "pyright" => &["pyrightconfig.json"],
        "ruff" => &["ruff.toml", ".ruff.toml"],
        _ => &[],
    };
    let lists = |dir: &Path| {
        let inside = [dir.to_path_buf(), dir.join("requirements")];
        let entries = inside.into_iter().filter_map(|dir| dir.read_dir().ok());
        let files = entries.flatten().flatten().map(|entry| entry.path());
        let is_list = |path: &PathBuf| {
            let name = path.file_name().and_then(|name| name.to_str());
            let in_folder = path
                .parent()
                .is_some_and(|dir| dir.ends_with("requirements"));
            name.is_some_and(|name| {
                PYTHON_LISTS.contains(&name)
                    || is_requirements(name)
                    || (in_folder && name.ends_with(".txt"))
            })
        };
        files.filter(is_list).collect::<Vec<_>>()
    };
    places.iter().any(|dir| {
        settings.iter().any(|name| dir.join(name).is_file())
            || lists(dir).iter().any(|path| {
                // A list that cannot be read names nothing that anybody could use.
                std::fs::read_to_string(path).is_ok_and(|text| names(&text, tool))
            })
    }) || local(places, tool).is_some()
}

fn is_requirements(name: &str) -> bool {
    name.starts_with("requirements") && (name.ends_with(".txt") || name.ends_with(".in"))
}

/// `mypy>=1` and `[tool.mypy]` name mypy. `mypy-extensions` and a remark do not.
fn names(list: &str, tool: &str) -> bool {
    let of_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    list.lines().any(|line| {
        let said = line.trim_start();
        let said = said.split_once(" #").map_or(said, |(said, _)| said);
        !said.starts_with('#') && said.split(|c| !of_name(c)).any(|word| word == tool)
    })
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
