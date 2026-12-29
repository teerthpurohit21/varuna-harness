//! What codex's commands may read outside the project: the folders of build tools. The system's own programs
//! are open already, and nothing else on the disk is there for them.
//!
//! The list is the same for everybody, so it says nothing about this user. Each folder in it is as narrow as
//! it can be, because logins lie beside the tools, such as `~/.cargo/credentials.toml` and
//! `~/.m2/settings.xml`. They are only read: what is changed in `~/.cargo/bin` runs later as the user.

use std::path::{Path, PathBuf};

use super::files::{is_pattern, real};
use crate::workspace::slashed;

/// Open with all that is in them, below the home folder unless it is a whole path. A `*` is any folder.
const WHOLE: &str = "
    .agents/skills  .codex/plugins/cache  .codex/skills
    .local/bin  .local/lib  .tool-versions  .nix-profile  .local/state/nix/profiles
    /nix/var/nix/profiles  /run/current-system
    .cargo/bin  .cargo/env  .cargo/git  .cargo/registry  .rustup/settings.toml  .rustup/toolchains
    .nvm/alias  .nvm/nvm-exec  .nvm/nvm.sh  .npm/_cacache  .cache/node  .cache/node-gyp
    .local/share/fnm/aliases  .local/state/fnm_multishells  /run/user/*/fnm_multishells
    .volta/bin  .volta/layout.v4  .volta/tools/user  .volta/tools/image/npm  .volta/tools/image/packages
    .volta/tools/image/pnpm  .volta/tools/image/yarn
    .local/share/pnpm/bin  .local/share/pnpm/global  .local/share/pnpm/pnpm  .local/share/pnpm/store
    .yarn/berry/cache  .yarn/bin  .yarn/releases  .cache/yarn  .config/yarn/global/node_modules
    .bun/bin  .bun/install/cache  .bun/install/global  .deno/bin  .cache/deno
    .cache/Cypress  .cache/electron  .cache/ms-playwright  .cache/puppeteer
    .pyenv/bin  .pyenv/libexec  .pyenv/plugins  .pyenv/pyenv.d  .pyenv/shims  .pyenv/version
    .local/share/uv/python  .cache/uv  .cache/pip  .cache/pre-commit  .cache/pypoetry/artifacts
    .cache/pypoetry/cache  .local/share/pipx/shared  .local/pipx/shared
    go/bin  go/pkg  .goenv/bin  .goenv/libexec  .goenv/plugins  .goenv/shims  .goenv/version
    .goenv/versions
    .rbenv/bin  .rbenv/libexec  .rbenv/plugins  .rbenv/shims  .rbenv/version  .gem/ruby
    .local/share/gem/ruby  .bundle/cache  .bundle/plugin  .rvm/bin  .rvm/environments  .rvm/gems
    .rvm/scripts  .rvm/wrappers
    .jdks  .jenv/bin  .jenv/libexec  .jenv/shims  .jenv/version  .jenv/versions  .sdkman/bin
    .sdkman/candidates/java  .m2/repository  .m2/wrapper  .gradle/caches  .gradle/jdks  .gradle/native
    .gradle/wrapper  .ivy2/cache  .sbt/boot  .sbt/launchers  .cache/coursier  .konan
    .dotnet/dotnet  .dotnet/host  .dotnet/packs  .dotnet/sdk  .dotnet/sdk-manifests  .dotnet/shared
    .dotnet/templates  .dotnet/tools  .nuget/packages
    .composer/cache  .composer/vendor  .cache/composer  .config/composer/vendor
    Android/Sdk  Library/Android/sdk  /opt/android-sdk  flutter/bin  flutter/packages  /opt/flutter
    .pub-cache/bin  .pub-cache/git  .pub-cache/global_packages  .pub-cache/hosted
    .pub-cache/hosted-hashes
    .ghcup/bin  .ghcup/cabal  .ghcup/ghc  .ghcup/hls  .ghcup/stack  .cabal/bin  .cabal/packages
    .cabal/store  .local/state/cabal/store  .cache/cabal/packages  .stack/programs  .stack/snapshots
    .hex/packages  .mix/archives  .mix/elixir  .julia/artifacts  .julia/compiled  .julia/packages
    .julia/registries  .conan/data  .conan2/p  /opt/cuda  /opt/rocm
    .asdf/asdf.sh  .asdf/bin  .asdf/lib  .asdf/libexec  .asdf/plugins  .asdf/shims
    .asdf/installs/elixir  .asdf/installs/erlang  .asdf/installs/golang  .asdf/installs/java
    .local/share/mise/plugins  .local/share/mise/shims  .local/share/mise/installs/elixir
    .local/share/mise/installs/erlang  .local/share/mise/installs/go  .local/share/mise/installs/java
    /Applications/Xcode.app/Contents/Developer  /Library/Developer  /Library/Frameworks  /Library/Java
";

/// Tools that keep their settings beside their programs, a login such as `etc/npmrc` or
/// `conf/settings.xml` among them. Of these only `PARTS` are open.
const IN_PARTS: &str = "
    .nvm/versions/node/*  .fnm/node-versions/*/installation  .local/share/fnm/node-versions/*/installation
    .volta/tools/image/node/*  .local/share/pnpm/nodejs/*  .npm-global  .npm-packages  n
    .pyenv/versions/*  .virtualenvs/*  .local/share/virtualenvs/*  .cache/pypoetry/virtualenvs/*
    .local/share/uv/tools/*  .local/share/pipx/venvs/*  .local/pipx/venvs/*
    anaconda3  anaconda3/envs/*  mambaforge  mambaforge/envs/*  micromamba  micromamba/envs/*
    miniconda3  miniconda3/envs/*  miniforge3  miniforge3/envs/*  .conda/envs/*
    .rbenv/versions/*  .rvm/rubies/*  .sdkman/candidates/*/*  .opam/*  .juliaup/*
    .asdf/installs/*/*  .local/share/mise/installs/*/*
    .linuxbrew  /home/linuxbrew/.linuxbrew  /opt/homebrew  /usr/local
";
const PARTS: [&str; 16] = [
    "Cellar",
    "Frameworks",
    "bin",
    "boot",
    "condabin",
    "include",
    "lib",
    "lib64",
    "libexec",
    "opt",
    "pyvenv.cfg",
    "sbin",
    "share",
    "ssl",
    "toolchains",
    "x86_64-conda-linux-gnu",
];

/// So many cost codex a few hundredths of a second before each command.
const MAX_PLACES: usize = 400;

/// Where the user's things are on this computer.
#[derive(Debug, Clone, Default)]
pub(in super::super) struct Home {
    pub user: Option<PathBuf>,
    /// Of codex, when it is not the usual one.
    pub codex: Option<PathBuf>,
}

/// Names for codex's permission profile. Those in the project are open anyway, and there only what exists
/// may be named: codex makes an empty file of anything else.
pub(super) fn tools(home: &Home, program: &Path, workdir: &Path) -> Vec<String> {
    let mut found: Vec<Place> = own_program(program).into_iter().collect();
    if let Some(codex) = &home.codex {
        let parts = ["skills", "plugins/cache"].map(|part| codex.join(part));
        found.extend(parts.into_iter().filter_map(Place::at));
    }
    let user = home.user.as_deref().map(real);
    let places = |list: &'static str| {
        let lines = list.split_whitespace();
        lines.flat_map(|line| places(line, user.as_deref()))
    };
    found.extend(places(WHOLE));
    for version in places(IN_PARTS) {
        let parts = PARTS.map(|part| version.join(part));
        let is_new = |part: &Place| {
            let mut open = found.iter();
            part.path.exists() && !open.any(|place| part.path.starts_with(&place.path))
        };
        let new: Vec<_> = parts.into_iter().filter(is_new).collect();
        found.extend(new);
        found.extend(programs(&version));
    }
    found.retain(|place| !place.path.starts_with(workdir) || place.path.exists());
    // shortcut: a user with more versions than this loses the last ones, until codex takes them by pattern
    found.truncate(MAX_PLACES);
    found.into_iter().map(|place| place.name).collect()
}

struct Place {
    path: PathBuf,
    /// As codex takes it.
    name: String,
}

impl Place {
    /// `None` when codex cannot be told: it ends at once when a folder to read has a bracket in its name.
    fn at(path: PathBuf) -> Option<Self> {
        let name = slashed(&path);
        (!is_pattern(&name)).then_some(Self { path, name })
    }

    fn join(&self, part: &str) -> Self {
        Self {
            path: self.path.join(part),
            name: format!("{}/{part}", self.name),
        }
    }
}

/// What a line of the lists stands for on this computer.
fn places(line: &str, home: Option<&Path>) -> Vec<Place> {
    let (path, name) = match (line.strip_prefix('/'), home) {
        (Some(rest), _) => (PathBuf::from("/"), rest),
        (None, Some(home)) => (home.to_owned(), line),
        (None, None) => return Vec::new(),
    };
    let start = match line.starts_with('/') {
        true => String::new(),
        false => "~".into(),
    };
    let mut found = vec![Place { path, name: start }];
    for part in name.split('/') {
        found = match part {
            "*" => found.iter().flat_map(folders).collect(),
            part => found.iter().map(|place| place.join(part)).collect(),
        };
    }
    found
}

fn folders(place: &Place) -> Vec<Place> {
    inside(place, |path| path.is_dir())
}

/// Some tools have no `bin`, and their program lies beside a `LICENSE`.
fn programs(place: &Place) -> Vec<Place> {
    #[cfg(unix)]
    let runs = |path: &Path| {
        use std::os::unix::fs::PermissionsExt;
        let about = path.metadata();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        // On a disk from Windows every file may be run, `credentials.toml` too.
        !name.contains('.')
            && about.is_ok_and(|about| about.is_file() && about.permissions().mode() & 0o111 != 0)
    };
    #[cfg(not(unix))]
    let runs = |path: &Path| path.extension().is_some_and(|ending| ending == "exe");
    inside(place, runs)
}

fn inside(place: &Place, fits: impl Fn(&Path) -> bool) -> Vec<Place> {
    // Most of these tools are not there.
    let entries = std::fs::read_dir(&place.path).into_iter().flatten();
    let names = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    let names = names.filter(|name| !is_pattern(name));
    let mut found: Vec<_> = names.map(|name| place.join(&name)).collect();
    found.retain(|place| fits(&place.path));
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Codex starts itself in its sandbox, and without this every command fails. As a package it is a script and
/// a program in a package beside it.
fn own_program(program: &Path) -> Option<Place> {
    let program = Some(real(program)).filter(|program| program.is_absolute())?;
    let packages = program.ancestors().find_map(|folder| {
        let is_scope = folder.parent()?.file_name()? == "node_modules";
        is_scope.then(|| folder.to_owned())
    });
    Place::at(packages.unwrap_or(program))
}
