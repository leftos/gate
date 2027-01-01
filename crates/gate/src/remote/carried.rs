//! The siblings a routed run's call carries: made only from the route's decision ([`carried`]) and read through
//! accessors, so no other part of the client can write one or change what it holds. Making one re-checks only its name
//! and its root, as text; it reads no folder, so whoever sends a sibling must open its folder again at use.

use gate_router::{CarriedSibling, FolderId, is_layout_name, sibling_root};

/// A sibling a routed run carries: its folder name, its root and its folder's id, borrowed from the route's decision,
/// never a fresh read of the siblings file or the routing file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Sibling<'a> {
    name: &'a str,
    root: &'a str,
    id: FolderId,
    repo: &'a str,
    inputs: &'a [String],
}

impl<'a> Sibling<'a> {
    /// The sibling's repo name, its main checkout's folder name, which its `inputs` and log lines are named by.
    pub(crate) fn repo(&self) -> &'a str {
        self.repo
    }

    /// The `inputs` globs the routing file gives the sibling's repo, relative to the sibling's own tree.
    pub(crate) fn inputs(&self) -> &'a [String] {
        self.inputs
    }

    /// The folder name as `.gate/siblings.toml` declares it.
    pub(crate) fn name(&self) -> &'a str {
        self.name
    }

    /// The sibling's root: the worktree root's parent and the name, joined with the root's separator.
    pub(crate) fn root(&self) -> &'a str {
        self.root
    }

    /// The id the decision's folder check gave the sibling's folder.
    pub(crate) fn id(&self) -> FolderId {
        self.id
    }
}

/// The `siblings` the route's decision gave a call from the worktree `root`, in declared order, each checked again: its
/// name a folder name the builder can lay out ([`is_layout_name`]) and its root the one [`sibling_root`] makes of `root`
/// and that name.
///
/// # Errors
///
/// The first sibling that fails either check, named; the call is then not sent, and no sibling is ever dropped from it.
pub(crate) fn carried<'a>(root: &str, siblings: &'a [CarriedSibling]) -> Result<Vec<Sibling<'a>>, String> {
    siblings
        .iter()
        .map(|sibling| {
            if !is_layout_name(&sibling.name) {
                return Err(format!("the sibling {:?} is not a folder name the builder can lay out", sibling.name));
            }
            if sibling.root != sibling_root(root, &sibling.name) {
                return Err(format!(
                    "the sibling {:?} has the root {:?}, not one beside the worktree",
                    sibling.name, sibling.root
                ));
            }
            Ok(Sibling {
                name: &sibling.name,
                root: &sibling.root,
                id: sibling.id,
                repo: &sibling.repo,
                inputs: &sibling.inputs,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use gate_router::{CarriedSibling, FolderId, RemoteRun};

    use super::carried;

    const ID: FolderId = FolderId { volume: 1, file: [2; 16] };

    /// A routed run from the root `X:/dev/app` carrying `siblings`, each `(name, root)`.
    fn run(siblings: &[(&str, &str)]) -> RemoteRun {
        RemoteRun {
            builder: gate_router::Builder {
                alias: "builder".to_owned(),
                os: gate_router::BuilderOs::Windows,
                root: None,
                slots: 1,
                id: None,
                data: None,
            },
            root: "X:/dev/app".to_owned(),
            root_id: ID,
            leaf: "app".to_owned(),
            siblings: siblings
                .iter()
                .map(|(name, root)| CarriedSibling {
                    name: (*name).to_owned(),
                    root: (*root).to_owned(),
                    id: ID,
                    repo: (*name).to_owned(),
                    inputs: Vec::new(),
                    inputs_file: None,
                })
                .collect(),
            absent_siblings: Vec::new(),
            carried_folders_problem: None,
            user_tools: Vec::new(),
            user_tools_problem: None,
            repo: "app".to_owned(),
            key: "app-1a2b3c4d".to_owned(),
            subfolder: String::new(),
            pattern: "*".to_owned(),
            words: Vec::new(),
            fallback: Vec::new(),
            program_named: false,
            outputs: Vec::new(),
            outputs_list: None,
            inputs: Vec::new(),
            inputs_file: None,
            dropped_no_build: false,
            send: None,
            outputs_withheld: false,
            failure_outputs: Vec::new(),
            desktop: None,
            source_revision: None,
            later: Vec::new(),
            balanced: None,
            cross_build: None,
            cross_build_blocked: None,
            bins_withheld: false,
            declared: gate_router::Declared::No,
            pre_restore: None,
            standings: gate_router::balance::Standings::default(),
        }
    }

    #[test]
    fn each_sibling_is_borrowed_as_the_decision_made_it() {
        let run = run(&[("b", "X:/dev/b"), ("c.d", "X:/dev/c.d")]);
        let siblings = carried(&run.root, &run.siblings);
        let seen: Option<Vec<(&str, &str, FolderId)>> = siblings
            .ok()
            .map(|siblings| siblings.iter().map(|sibling| (sibling.name(), sibling.root(), sibling.id())).collect());
        assert_eq!(seen, Some(vec![("b", "X:/dev/b", ID), ("c.d", "X:/dev/c.d", ID)]));
    }

    #[test]
    fn a_sibling_whose_name_or_root_does_not_check_refuses_the_call() {
        for (name, root, why) in [
            (r"x\y", r"X:/dev/x\y", "a name holding a separator"),
            ("..", "X:/dev/..", "a name that climbs"),
            ("b", "X:/elsewhere/b", "a root not beside the worktree"),
            ("b", "X:/dev/B", "a root naming another folder"),
        ] {
            let run = run(&[("c", "X:/dev/c"), (name, root)]);
            let refused = carried(&run.root, &run.siblings).map(|siblings| siblings.len());
            assert!(
                refused.as_ref().is_err_and(|why| why.contains(&format!("{name:?}"))),
                "{why}: {refused:?}"
            );
        }
    }
}
