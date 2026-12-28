//! Local git workflows and the forge interface.

pub mod forge;
pub mod git;

/// What git and `gh` sign in to GitHub with, when it is not a saved login.
const GITHUB_TOKENS: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];
