//! The routing file as one decision about a worktree sees it ([`governed`]): `remote.json`, with the patterns and the
//! `requireSiblings` answer the worktree's own routing declaration gives its repo in place of `remote.json`'s, each only once
//! `repoRouting` names it. The decision reads the file once, before it asks anything else of the worktree, and every later
//! question it puts to [`Config`] about that repo is answered by this view. The reading goes on to the run's target, which
//! takes the file's other settings from it.

use std::borrow::Cow;

use crate::config::{BuilderOs, Config};
use crate::decide::{Facts, Place};
use crate::escape::escaped;
use crate::key::repo_name;
use crate::like::{Pattern, eq_ignoring_case};
use crate::routing_file::{DeclaredFile, PerSystem, RoutingProblem, consented, patterns_key};

/// What a worktree's own file says of its repo in place of the routing file, as a [`Config`] holds it.
#[derive(Debug, Clone)]
pub(crate) struct Governing {
    /// The worktree's repo.
    repo: String,
    /// How the lines name the file.
    file: String,
    /// The patterns of each system's builders; `None` keeps every builder's own list.
    patterns: PerSystem<Option<Vec<Pattern>>>,
    /// Whether every declared sibling is required; `None` keeps the routing file's answer.
    require_siblings: Option<bool>,
}

impl Governing {
    /// The patterns the file gives the builders that run `os` for `repo`, matched in any letter case.
    pub(crate) fn patterns(&self, os: BuilderOs, repo: &str) -> Option<&[Pattern]> {
        self.patterns.of(os).as_deref().filter(|_| eq_ignoring_case(&self.repo, repo))
    }

    /// The file's `requireSiblings` for `repo`, matched in any letter case.
    pub(crate) fn require_siblings(&self, repo: &str) -> Option<bool> {
        self.require_siblings.filter(|_| eq_ignoring_case(&self.repo, repo))
    }

    /// How `gate remote match` names the file's list for the builders that run `os`.
    pub(crate) fn list_name(&self, os: BuilderOs) -> String {
        format!("{} of {}", patterns_key(os), escaped(&self.file))
    }
}

/// The routing file as a decision sees it, and its reading of the worktree's own file, `None` when it did not read it.
pub(crate) type Governed<'c> = (Cow<'c, Config>, Option<DeclaredFile>);

/// `config` as a decision about the worktree at `root`, one of `repo`, sees it. The view is made from the file as it reads
/// ([`Config::as_read`]), never from another worktree's view. The worktree's file is read only when `config` lets it
/// declare its patterns or its `requireSiblings`, and `config` is copied only when it declares one or is such a view.
///
/// # Errors
///
/// The file's problem, whichever key has it.
pub(crate) fn governed<'c>(config: &'c Config, facts: &dyn Facts, root: &str, repo: &str) -> Result<Governed<'c>, RoutingProblem> {
    let config = config.as_read();
    let kinds = consented(&config, repo);
    if !kinds.patterns && !kinds.require_siblings {
        return Ok((config, None));
    }
    let declared = facts.declared_lists(root, repo)?;
    let patterns = if kinds.patterns {
        declared.lists.patterns.clone()
    } else {
        PerSystem::default()
    };
    let require_siblings = declared.lists.require_siblings.filter(|_| kinds.require_siblings);
    let view = if patterns == PerSystem::default() && require_siblings.is_none() {
        config
    } else {
        Cow::Owned(config.governed_by(Governing {
            repo: repo.to_owned(),
            file: declared.file.clone(),
            patterns,
            require_siblings,
        }))
    };
    Ok((view, Some(declared)))
}

/// `config` as a decision about the worktree at `place` sees it ([`governed`]), for a caller that asks it itself.
///
/// # Errors
///
/// The problem of the worktree's own file, which keeps every command of its repo here.
pub fn config_at<'c>(config: &'c Config, place: &Place, facts: &dyn Facts) -> Result<Cow<'c, Config>, RoutingProblem> {
    governed(config, facts, &place.root, &repo_name(&place.checkout)).map(|(view, _)| view)
}
