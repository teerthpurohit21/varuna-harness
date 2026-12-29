//! Whether a git command starts nothing here but git itself.
//!
//! A repository's own settings and hooks can name programs, and git starts some of them when it only
//! reads: `git status` alone runs four kinds. A clone brings no settings, but a folder that somebody packed
//! or copied does. So all that is not known to be harmless is a question. What the user has set outside of
//! the repository is theirs.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::shell::{self, Segment, program, unwrap};
use super::{git_files, is_secret};
use crate::vcs::git;
use crate::workspace::{elsewhere, real_path};

/// How long all the looking may take.
const LIMIT: Duration = Duration::from_secs(5);

const SILENT: &str = "and git does not say what this repository would start";
const ELSEWHERE: &str = "and the `.git` there leads git to another place";

/// Sections in which nothing names a program that git starts for reading: its own, by its manual of
/// 2.56, and those of other tools, which git passes over.
const SECTIONS: &str = "add advice alias am apply author bash branch branchless bugtraq checkout clean \
    clone cola color column commit commitgraph committer delta desktop difftool feature fetch format fsck \
    gerrit git-town gitbutler gitflow github gitk gitkraken gitlab gitlens graphite grep gui guitool hub \
    i18n index init jj lazygit log maintenance mergetool notes oh-my-zsh pack pretty pull push rebase \
    receive reftable remotes repack rerere revert safe sequence sendemail showbranch sourcetree sparse \
    splitindex stack stash status submodule svn svn-remote tag tgit tig transfer user versionsort vscode \
    worktree";

/// The harmless ones of the sections that hold programs too. The editor and the pager of `git add -p`
/// belong to commands that do not only read.
const KEYS: &str = "blame.blankboundary blame.coloring blame.date blame.markignoredlines \
    blame.markunblamablelines blame.showemail blame.showroot core.abbrev core.autocrlf core.bare \
    core.bigfilethreshold core.checkroundtripencoding core.checkstat core.commentchar core.commentstring \
    core.commitgraph core.compression core.configlocktimeout core.createobject core.deltabasecachelimit \
    core.editor core.eol core.excludesfile core.filemode core.filesreflocktimeout \
    core.fsmonitorhookversion core.fscache core.fsync core.fsyncmethod core.fsyncobjectfiles \
    core.hidedotfiles core.ignorecase core.ignorestat core.logallrefupdates core.longpaths \
    core.loosecompression core.maxtreedepth core.multipackindex core.notesref core.packedgitlimit \
    core.packedgitwindowsize core.packedrefstimeout core.precomposeunicode core.prefersymlinkrefs \
    core.preloadindex core.protecthfs core.protectntfs core.quotepath core.repositoryformatversion \
    core.safecrlf core.sharedrepository core.sparsecheckout core.sparsecheckoutcone core.splitindex \
    core.symlinks core.trustctime core.untrackedcache core.usereplacerefs core.warnambiguousrefs \
    core.whitespace diff.algorithm diff.autorefreshindex diff.colormoved diff.colormovedws diff.context \
    diff.dirstat diff.dstprefix diff.guitool diff.ignoresubmodules diff.indentheuristic \
    diff.interhunkcontext diff.mnemonicprefix diff.noprefix diff.orderfile diff.relative diff.renamelimit \
    diff.renames diff.srcprefix diff.statgraphwidth diff.statnamewidth diff.submodule \
    diff.suppressblankempty diff.tool diff.trustexitcode diff.wordregex diff.wserrorhighlight \
    diff.*.algorithm diff.*.binary diff.*.cachetextconv diff.*.funcname diff.*.trustexitcode \
    diff.*.wordregex diff.*.xfuncname extensions.compatobjectformat extensions.noop \
    extensions.objectformat extensions.partialclone extensions.preciousobjects extensions.refstorage \
    extensions.relativeworktrees extensions.submodulepathconfig extensions.worktreeconfig \
    filter.*.required gc.aggressivedepth gc.aggressivewindow gc.auto gc.autodetach gc.autopacklimit \
    gc.bigpackthreshold gc.cruftpacks gc.logexpiry gc.maxcruftsize gc.packrefs gc.pruneexpire \
    gc.reflogexpire gc.reflogexpireunreachable gc.*.reflogexpire gc.*.reflogexpireunreachable \
    gc.rerereresolved gc.rerereunresolved gc.worktreepruneexpire gc.writecommitgraph gpg.format \
    gpg.mintrustlevel gpg.ssh.allowedsignersfile gpg.ssh.revocationfile include.path includeif.*.path \
    interactive.difffilter interactive.singlekey lfs.activitytimeout lfs.allowincompletepush \
    lfs.basictransfersonly lfs.batch lfs.concurrenttransfers lfs.dialtimeout lfs.fetchexclude \
    lfs.fetchinclude lfs.fetchrecentalways lfs.fetchrecentcommitsdays lfs.fetchrecentrefsdays \
    lfs.fetchrecentremoterefs lfs.keepalive lfs.lockignoredfiles lfs.locksverify lfs.pruneoffsetdays \
    lfs.pruneremotetocheck lfs.pruneverifyremotealways lfs.pushurl lfs.repositoryformatversion \
    lfs.setlockablereadonly lfs.skipdownloaderrors lfs.tlstimeout lfs.tustransfers lfs.url \
    lfs.*.access lfs.*.locksverify mailmap.blob mailmap.file merge.autostash merge.branchdesc \
    merge.conflictstyle merge.defaulttoupstream merge.directoryrenames merge.ff merge.guitool merge.log \
    merge.renamelimit merge.renames merge.renormalize merge.stat merge.suppressdest merge.tool \
    merge.verbosity merge.verifysignatures merge.*.name merge.*.recursive protocol.version \
    remote.pushdefault remote.*.advertisedas remote.*.fetch remote.*.followremotehead \
    remote.*.gh-resolved remote.*.glab-resolved remote.*.mirror remote.*.partialclonefilter \
    remote.*.promisor remote.*.prune remote.*.prunetags remote.*.push remote.*.pushurl \
    remote.*.puttykeyfile remote.*.skipdefaultupdate remote.*.skipfetchall remote.*.tagopt";

/// They say how a server is reached, some with a program of their own. Reading reaches one only for what
/// a partial clone has left out.
const SERVER: &str = "core.askpass core.gitproxy core.sshcommand protocol.allow protocol.*.allow \
    remote.*.negotiationinclude remote.*.negotiationrestrict remote.*.proxy remote.*.proxyauthmethod \
    remote.*.receivepack remote.*.serveroption remote.*.uploadpack remote.*.url remote.*.vcs ssh.variant \
    url.*.insteadof url.*.pushinsteadof";

/// Why the command may start a program that a repository names, or work in another one. `known` says yes
/// to the parts that the user has allowed after such a question.
pub(super) fn starts(
    command: &str,
    base: &Path,
    known: impl Fn(&Segment) -> bool,
) -> Option<String> {
    let end = Instant::now() + LIMIT;
    let mut segments = Vec::new();
    shell::all_segments(command, 0, &mut segments);
    let mut seen = Vec::new();
    for (segment, places) in shell::places(&segments, base) {
        let Some((name, args)) = unwrap(&segment.words).split_first() else {
            continue;
        };
        if program(name) != "git" || known(segment) {
            continue;
        }
        for place in places {
            let place = git_files::place(args, &place);
            let top = match git_files::repository(&real_path(&place).unwrap_or(place)) {
                Ok(Some(top)) => top.to_path_buf(),
                Ok(None) => continue,
                Err(why) => return Some(why.into()),
            };
            if seen.contains(&top) {
                continue;
            }
            if let Err(why) = look(&top, end) {
                return Some(why);
            }
            seen.push(top);
        }
    }
    None
}

/// Looks at the repository and at those in it, which `git status` and others go into.
fn look(top: &Path, end: Instant) -> Result<(), String> {
    let left = || end.saturating_duration_since(Instant::now());
    let repository = Repository::at(top, left())?;
    repository.check()?;
    let inner = match repository.is_bare() {
        true => Vec::new(),
        false => git::submodules_now(top, left()).map_err(|_| SILENT)?,
    };
    for sub in inner {
        let name = sub.strip_prefix(top).unwrap_or(&sub).display().to_string();
        Repository::at(&sub, left())
            .and_then(|sub| sub.check())
            .map_err(|why| format!("{why}, in {}", shown(&name)))?;
    }
    Ok(())
}

/// The check of one repository, with these settings instead of its own.
#[cfg(test)]
pub(super) fn check_with(top: &Path, settings: &str) -> Result<(), String> {
    let settings = parse(settings).ok_or(SILENT)?;
    let repository = Repository::at(top, LIMIT)?;
    Repository {
        settings,
        ..repository
    }
    .check()
}

struct Setting {
    /// Where it is written: `local` and `worktree` are the repository's own.
    scope: String,
    /// `filter.<name>.clean`, all but the name in small letters.
    key: String,
    value: String,
}

impl Setting {
    fn is_own(&self) -> bool {
        ["local", "worktree"].contains(&self.scope.as_str())
    }
}

struct Repository {
    top: PathBuf,
    /// Differs from `common` in a second worktree.
    git_dir: PathBuf,
    common: PathBuf,
    settings: Vec<Setting>,
}

impl Repository {
    /// The one that has its `.git` in `top`.
    fn at(top: &Path, limit: Duration) -> Result<Self, String> {
        let ask = |question: &[&str]| git::run_now(top, question, limit).map_err(|_| SILENT);
        let places = ask(&["rev-parse", "--git-dir", "--git-common-dir"])?;
        let real = |place: &str| real_path(top.join(place)).map_err(|_| SILENT);
        let [git_dir, common] = places.lines().collect::<Vec<_>>()[..] else {
            return Err(SILENT.into());
        };
        let settings = ask(&["config", "--show-scope", "--list", "-z"])?;
        Ok(Self {
            top: real_path(top).map_err(|_| SILENT)?,
            git_dir: real(git_dir)?,
            common: real(common)?,
            settings: parse(&settings).ok_or(SILENT)?,
        })
    }

    fn check(&self) -> Result<(), String> {
        if !self.is_here().map_err(|_| SILENT)? {
            return Err(ELSEWHERE.into());
        }
        let own = self.settings.iter().filter(|setting| setting.is_own());
        if let Some(Setting { key, value, .. }) = own.clone().find(|own| !self.is_harmless(own)) {
            // It may hold a password.
            let value = match is_about_server(key) {
                true => String::new(),
                false => format!(" = {}", shown(value)),
            };
            return Err(format!(
                "and a setting of this repository may start a program: {}{value}",
                shown(key)
            ));
        }
        match self.hook().map_err(|_| SILENT)? {
            Some(hook) => {
                let hook = hook.strip_prefix(&self.top).unwrap_or(&hook).display();
                Err(format!(
                    "and git may start a hook of this repository for it: {}",
                    shown(&hook.to_string())
                ))
            }
            None => Ok(()),
        }
    }

    /// Whether git works on the files here, and keeps what it knows of them where it belongs. The `.git`
    /// of a second worktree or a submodule is a file, and what that leads to names this folder in turn.
    fn is_here(&self) -> std::io::Result<bool> {
        let entry = self.top.join(".git");
        let kind = entry.symlink_metadata()?.file_type();
        if kind.is_dir() {
            if self.git_dir != real_path(&entry)? || self.common != self.git_dir {
                return Ok(false);
            }
        } else if !kind.is_file() || !(self.is_worktree(&entry) || self.works_on_top()) {
            return Ok(false);
        }
        for dir in [&self.git_dir, &self.common] {
            for inside in std::fs::read_dir(dir)? {
                let inside = inside?;
                // People share the folder for hooks, and it is looked at below.
                if inside.file_type()?.is_symlink() && inside.file_name() != "hooks" {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn is_worktree(&self, entry: &Path) -> bool {
        let back = std::fs::read_to_string(self.git_dir.join("gitdir"));
        let back = back.map(|file| self.git_dir.join(file.trim_end()));
        back.and_then(real_path).ok() == real_path(entry).ok()
            && self.git_dir.parent() == Some(&self.common.join("worktrees"))
    }

    fn works_on_top(&self) -> bool {
        let mut own = self.settings.iter().rev().filter(|s| s.is_own());
        own.find(|setting| setting.key == "core.worktree")
            .is_some_and(|setting| self.leads_to_top(&setting.value))
    }

    fn leads_to_top(&self, value: &str) -> bool {
        place(value, &self.git_dir)
            .and_then(|place| real_path(place).ok())
            .is_some_and(|place| place == self.top)
    }

    fn is_harmless(&self, setting: &Setting) -> bool {
        let Setting { scope, key, value } = setting;
        let section = key.split('.').next().unwrap_or_default();
        let pattern = pattern(key);
        if lists(SECTIONS, section) || lists(KEYS, &pattern) {
            return true;
        }
        match pattern.as_str() {
            _ if section == "pager" => is_switch(value),
            // Anything else is the name of a program.
            "core.fsmonitor" => is_switch(value),
            "core.pager" => ["", "cat", "less", "more", "delta"].contains(&value.as_str()),
            "core.hookspath" => place(value, &self.top).is_some(),
            // Git passes over it in a second worktree, unless that has its own.
            "core.worktree" => {
                (scope == "local" && self.git_dir != self.common) || self.leads_to_top(value)
            }
            // What cannot be understood in such a file is printed.
            "blame.ignorerevsfile" | "core.attributesfile" => self.is_plain_file(value),
            "diff.*.textconv" => value == "cat",
            "merge.*.driver" => value == "true",
            "filter.*.clean" | "filter.*.smudge" | "filter.*.process" => is_git_lfs(value),
            "remote.*.url" => !self.is_partial() || is_address(value),
            _ => is_about_server(key) && !self.is_partial(),
        }
    }

    /// It has no files beside its `.git`. A second worktree of it does.
    fn is_bare(&self) -> bool {
        let bare = |setting: &&Setting| setting.key == "core.bare";
        let last = self.settings.iter().rev().find(bare);
        self.git_dir == self.common && last.is_some_and(|set| set.value == "true")
    }

    /// Whether git fetches what is missing here when something is read.
    fn is_partial(&self) -> bool {
        self.settings.iter().any(|setting| {
            let pattern = pattern(&setting.key);
            [
                "remote.*.promisor",
                "remote.*.partialclonefilter",
                "extensions.partialclone",
            ]
            .contains(&pattern.as_str())
        })
    }

    fn is_plain_file(&self, value: &str) -> bool {
        place(value, &self.top).is_some_and(|file| match real_path(file) {
            Ok(real) => real.starts_with(&self.top) && !is_secret(&real),
            // Git cannot read it either.
            Err(_) => true,
        })
    }

    /// The hook that git starts when it brings its index up to date, which reading does.
    fn hook(&self) -> std::io::Result<Option<PathBuf>> {
        let named =
            |setting: &&Setting| setting.key == "core.hookspath" && setting.scope != "command";
        let folder = match self.settings.iter().rev().find(named) {
            // The user's own folder. A relative one is in each repository.
            Some(set)
                if !set.is_own()
                    && (Path::new(&set.value).is_absolute()
                        || set.value.starts_with(['~', '%'])) =>
            {
                return Ok(None);
            }
            Some(set) => place(&set.value, &self.top).unwrap_or_else(|| self.common.join("hooks")),
            None => self.common.join("hooks"),
        };
        let inside = match std::fs::read_dir(folder) {
            Ok(inside) => inside,
            Err(e) if is_missing(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        for hook in inside {
            let path = hook?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let name = name.to_lowercase();
            // Windows starts `post-index-change.exe` too.
            if name == HOOK || (name.starts_with(&format!("{HOOK}.")) && !name.ends_with(".sample"))
            {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }
}

const HOOK: &str = "post-index-change";

fn is_missing(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    [NotFound, NotADirectory].contains(&error.kind())
}

/// `None` when it is not as git writes it.
fn parse(settings: &str) -> Option<Vec<Setting>> {
    let fields: Vec<&str> = settings.split_terminator('\0').collect();
    let (pairs, []) = fields.as_chunks::<2>() else {
        return None;
    };
    let setting = |[scope, setting]: &[&str; 2]| {
        // A key without a value means yes.
        let (key, value) = setting.split_once('\n').unwrap_or((setting, "true"));
        Setting {
            scope: (*scope).into(),
            key: key.into(),
            value: value.into(),
        }
    };
    Some(pairs.iter().map(setting).collect())
}

/// `filter.*.clean` for `filter.<name>.clean`. The name may hold dots.
fn pattern(key: &str) -> String {
    match key.split_once('.') {
        Some((section, rest)) => match rest.rsplit_once('.') {
            Some((_, name)) => format!("{section}.*.{name}"),
            None => key.into(),
        },
        None => key.into(),
    }
}

fn is_about_server(key: &str) -> bool {
    ["credential.", "http."]
        .iter()
        .any(|section| key.starts_with(section))
        || lists(SERVER, &pattern(key))
}

fn lists(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|known| known == name)
}

/// A place as a setting names it. `None` for one that only git can tell.
fn place(value: &str, base: &Path) -> Option<PathBuf> {
    if let Some(rest) = value.strip_prefix("~/") {
        return Some(dirs::home_dir()?.join(rest));
    }
    let place = (!value.starts_with(['~', '%'])).then(|| base.join(value))?;
    elsewhere(&place, base).is_none().then_some(place)
}

fn is_switch(value: &str) -> bool {
    ["true", "yes", "on", "1", "false", "no", "off", "0", ""]
        .iter()
        .any(|known| value.eq_ignore_ascii_case(known))
}

/// As `git lfs install --local` writes it.
fn is_git_lfs(value: &str) -> bool {
    let rest = ["git-lfs ", "git lfs "]
        .iter()
        .find_map(|start| value.strip_prefix(start));
    let known = ["clean", "smudge", "filter-process", "--skip", "--", "%f"];
    rest.is_some_and(|rest| rest.split(' ').all(|word| known.contains(&word)))
}

/// Of a server, and not of a folder or a program that git would start for it.
fn is_address(url: &str) -> bool {
    let plain = ["https://", "http://", "ssh://", "git://"];
    let of_ssh = |(host, _): (&str, &str)| !host.contains('/') && !host.starts_with('-');
    !url.contains("::")
        && (plain.iter().any(|start| url.starts_with(start))
            || (!url.contains("://") && url.split_once(':').is_some_and(of_ssh)))
}

/// Text from the repository, short enough for a question.
fn shown(text: &str) -> String {
    const MOST: usize = 80;
    let mut short: String = text.chars().take(MOST).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short.replace(char::is_control, " ")
}
