use super::{Client, Skill};
use std::path::PathBuf;

/// What registering did, for the caller to put in the user's language.
#[derive(Debug, PartialEq)]
pub enum Done {
    Already,
    /// A new entry, in this config file.
    AddedTo(PathBuf),
    /// The entry ran another copy, at `from`; now this one.
    Repointed {
        from: PathBuf,
        config: PathBuf,
    },
    /// The entry ran this copy; keys it lacked were added.
    Updated(PathBuf),
}

impl std::fmt::Display for Done {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Done::Already => write!(f, "already connected"),
            Done::AddedTo(path) => write!(f, "added to {}", path.display()),
            Done::Repointed { from, config } => write!(
                f,
                "repointed from {} in {}",
                from.display(),
                config.display()
            ),
            Done::Updated(path) => write!(f, "updated in {}", path.display()),
        }
    }
}

pub struct Outcome {
    pub client: &'static Client,
    pub config: PathBuf,
    pub result: Result<Done, String>,
    /// The skill for this client, when it has a folder of its own.
    pub skill: Option<Result<Skill, String>>,
}

pub struct Options {
    /// Only these; every client this Mac has when None.
    pub clients: Option<Vec<&'static Client>>,
    pub skill: bool,
    /// Say what would change, and change nothing.
    pub dry_run: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            clients: None,
            skill: true,
            dry_run: false,
        }
    }
}

pub struct Report {
    pub outcomes: Vec<Outcome>,
    /// The copy in ~/.agents/skills, which most agents read.
    pub shared_skill: Option<Result<Skill, String>>,
    /// The clients this Mac doesn't have, when none were named.
    pub missing: Vec<&'static Client>,
}

/// What removing did.
#[derive(Debug, PartialEq)]
pub enum Removed {
    /// Taken out of this config file.
    From(PathBuf),
    NotThere,
}

pub struct Removal {
    pub client: &'static Client,
    pub config: PathBuf,
    pub result: Result<Removed, String>,
}
