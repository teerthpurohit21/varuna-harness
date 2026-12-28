//! Programs that Varuna works with and that somebody may not have yet.
//!
//! The commands are the makers' own, read on 2026-12-29 on the page each entry names. They are fixed
//! text: no part of one ever comes from a setting, a project or a model.

use std::path::{Path, PathBuf};

use crate::process;

pub struct Program {
    /// What it is started with.
    pub id: &'static str,
    /// As its maker calls it.
    pub name: &'static str,
    pub maker: &'static str,
    /// What it is for, and what it takes.
    pub what: &'static str,
    /// The same in a few words.
    pub short: &'static str,
    /// Where the commands come from.
    pub page: &'static str,
    unix: &'static str,
    /// For PowerShell.
    windows: &'static str,
    /// Where its installer puts it, below the home folder.
    unix_folder: Option<&'static str>,
    /// The same, below the folder for a user's programs, or for `.local` below the home folder.
    windows_folder: &'static str,
}

pub const PROGRAMS: &[Program] = &[
    Program {
        id: "claude",
        name: "Claude Code",
        maker: "Anthropic",
        what: "Anthropic's coding agent. It does whole tasks, and Varuna checks what it did. It needs a paid Claude plan or a Console account. The free plan is not enough.",
        short: "by Anthropic, uses your Claude account",
        page: "https://code.claude.com/docs/en/setup",
        unix: "curl -fsSL https://claude.ai/install.sh | bash",
        windows: "irm https://claude.ai/install.ps1 | iex",
        unix_folder: Some(".local/bin"),
        windows_folder: r".local\bin",
    },
    Program {
        id: "codex",
        name: "Codex",
        maker: "OpenAI",
        what: "OpenAI's coding agent. It does whole tasks, and Varuna checks what it did. It comes with ChatGPT plans such as Plus and Pro.",
        short: "by OpenAI, uses your ChatGPT account",
        page: "https://github.com/openai/codex",
        unix: "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        windows: r#"powershell -ExecutionPolicy ByPass -c "irm https://chatgpt.com/codex/install.ps1 | iex""#,
        unix_folder: Some(".local/bin"),
        windows_folder: r"Programs\OpenAI\Codex\bin",
    },
    Program {
        id: "agy",
        name: "Antigravity CLI",
        maker: "Google",
        what: "Google's coding agent. It does whole tasks, and Varuna checks what it did. A personal Google account is enough, also without a paid plan.",
        short: "by Google, uses your Google account",
        page: "https://antigravity.google/download",
        unix: "curl -fsSL https://antigravity.google/cli/install.sh | bash",
        windows: "irm https://antigravity.google/cli/install.ps1 | iex",
        unix_folder: Some(".local/bin"),
        windows_folder: r"agy\bin",
    },
    Program {
        id: "ollama",
        name: "Ollama",
        maker: "Ollama",
        what: "It runs models on this computer. They are free, need no account, and what you write stays here. How good they are depends on how much memory this computer has.",
        short: "free, runs models on this computer",
        page: "https://ollama.com/download",
        unix: "curl -fsSL https://ollama.com/install.sh | sh",
        windows: "irm https://ollama.com/install.ps1 | iex",
        unix_folder: None,
        windows_folder: r"Programs\Ollama",
    },
];

pub fn find(id: &str) -> Option<&'static Program> {
    PROGRAMS.iter().find(|program| program.id == id)
}

impl Program {
    /// The maker's command for this system.
    pub fn command(&self) -> &'static str {
        if cfg!(windows) {
            self.windows
        } else {
            self.unix
        }
    }

    /// The program and its arguments that run exactly that command.
    pub fn arguments(&self) -> [&'static str; 3] {
        if cfg!(windows) {
            ["powershell", "-Command", self.windows]
        } else {
            ["sh", "-c", self.unix]
        }
    }

    fn folder(&self) -> Option<PathBuf> {
        if !cfg!(windows) {
            return Some(dirs::home_dir()?.join(self.unix_folder?));
        }
        let below = if self.windows_folder.starts_with('.') {
            dirs::home_dir()
        } else {
            dirs::data_local_dir()
        };
        Some(below?.join(self.windows_folder))
    }
}

/// The file of a program that was installed a moment ago. Its installer writes the new PATH down for
/// the terminals that are opened from then on, and Varuna runs in an older one.
fn beside_path(id: &str, folder: &Path) -> Option<PathBuf> {
    process::find(&folder.join(id))
}

/// Where this program is, on the PATH or where its maker's installer puts it.
pub fn located(program: &Path) -> Option<PathBuf> {
    process::find(program).or_else(|| {
        let known = find(program.to_str()?)?;
        beside_path(known.id, &known.folder()?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_agent_has_a_way_to_install_it() {
        for agent in super::super::agents() {
            assert!(find(agent.id()).is_some(), "{}", agent.id());
        }
    }

    /// The maker's address, and nothing that fetches over an open line.
    #[test]
    fn a_command_fetches_only_from_its_makers_own_site() {
        let sites = [
            "claude.ai",
            "chatgpt.com",
            "antigravity.google",
            "ollama.com",
        ];
        for (program, site) in PROGRAMS.iter().zip(sites) {
            for command in [program.unix, program.windows] {
                let addresses: Vec<&str> = command.split("://").skip(1).collect();
                assert_eq!(addresses.len(), 1, "{command}");
                assert!(addresses[0].starts_with(&format!("{site}/")), "{command}");
                assert!(command.contains("https://"), "{command}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_is_found_before_a_new_terminal_knows_its_folder() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(beside_path("agy", folder.path()), None);
        let file = folder.path().join("agy");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(beside_path("agy", folder.path()), Some(file));
    }
}
