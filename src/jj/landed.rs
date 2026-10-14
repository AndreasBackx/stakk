//! Conservative reconciliation of a local prefix already present in trunk.
use futures::StreamExt;
use miette::Diagnostic;
use thiserror::Error;

use super::Jj;
use super::JjError;
use super::LOG_TEMPLATE;
use super::parse_log_entries;
use super::runner::JjRunner;
use super::types::LogEntry;
use crate::graph::types::SegmentCommit;

#[derive(Debug, Error, Diagnostic)]
pub enum LandedError {
    #[error(transparent)]
    #[diagnostic(transparent)]
    Jj(#[from] JjError),

    #[error(transparent)]
    #[diagnostic(transparent)]
    Forge(#[from] crate::forge::ForgeError),

    #[error("cannot sync landed changes: {0}")]
    #[diagnostic(
        code(stakk::jj::unsafe_landed_sync),
        help(
            "inspect the stack with `jj log`; reconcile it manually or submit without \
             --sync-landed"
        )
    )]
    Unsafe(String),
}

pub struct LandedPlan {
    pub local: Vec<String>,
    pub change_ids: Vec<String>,
    pub trunk: String,
    pub remaining_root: Option<String>,
    pub bookmark_removals: Vec<String>,
    pub(crate) operation: String,
}

impl<R: JjRunner> Jj<R> {
    pub(crate) async fn landed_log(&self, revset: &str) -> Result<Vec<LogEntry>, JjError> {
        let mut entries: Vec<LogEntry> = Vec::new();
        loop {
            let page_revset = match entries.last() {
                Some(last) => format!("({revset}) ~ {}::", last.commit_id),
                None => revset.to_string(),
            };
            let page = self
                .run_parsed(
                    &[
                        "log",
                        "-r",
                        &page_revset,
                        "--no-graph",
                        "--limit",
                        "100",
                        "-T",
                        LOG_TEMPLATE,
                    ],
                    parse_log_entries,
                )
                .await?;
            if page.is_empty() {
                break;
            }
            entries.extend(page);
        }
        Ok(entries)
    }

    /// No fetch is performed: only the already fetched trunk is evidence.
    pub async fn plan_landed(
        &self,
        path: &[SegmentCommit],
    ) -> Result<Option<LandedPlan>, LandedError> {
        self.plan_landed_with_cleanup(path, &[]).await
    }

    pub async fn plan_landed_with_cleanup(
        &self,
        path: &[SegmentCommit],
        cleanup: &[String],
    ) -> Result<Option<LandedPlan>, LandedError> {
        let operation = self
            .runner
            .run_jj(&["op", "log", "--no-graph", "--limit", "1", "-T", "id"])
            .await?;
        let trunk = self.resolve_revset("trunk()").await?;
        let [trunk] = trunk.as_slice() else {
            return Err(LandedError::Unsafe(
                "trunk must resolve to one commit".into(),
            ));
        };
        let mut local = Vec::new();
        let mut change_ids = Vec::new();
        let mut comparisons = Vec::new();
        let landed_copies = self.landed_log(&format!("::{trunk} & divergent()")).await?;
        for commit in path {
            // Change IDs, unlike commit IDs, survive GitHub's rebase merges.
            let matches: Vec<_> = landed_copies
                .iter()
                .filter(|c| c.change_id == commit.change_id)
                .collect();
            if matches.is_empty() {
                break;
            }
            let [landed] = matches.as_slice() else {
                return Err(LandedError::Unsafe("ambiguous landed change ID".into()));
            };
            if commit.is_immutable || !landed.immutable || landed.parents.len() != 1 {
                return Err(LandedError::Unsafe(
                    "expected mutable local and immutable linear landed history".into(),
                ));
            }
            if commit.description != landed.description
                || commit.author.name != landed.author.name
                || commit.author.email != landed.author.email
            {
                return Err(LandedError::Unsafe(format!(
                    "change {} has different description or author",
                    commit.short_change_id
                )));
            }
            comparisons.push((commit.commit_id.as_str(), landed.commit_id.as_str()));
            local.push(commit.commit_id.clone());
            change_ids.push(commit.change_id.clone());
        }
        for (commit, result) in path
            .iter()
            .zip(self.identical_patches(&operation, &comparisons).await)
        {
            if !result? {
                return Err(LandedError::Unsafe(format!(
                    "change {} has a different patch",
                    commit.short_change_id
                )));
            }
        }
        let Some(root) = local.first() else {
            return Ok(None);
        };
        if !self
            .resolve_revset("conflicts() & ~ immutable()")
            .await?
            .is_empty()
        {
            return Err(LandedError::Unsafe(
                "resolve existing mutable conflicts before reconciliation".into(),
            ));
        }
        let descendants = self.landed_log(&format!("{root}::")).await?;
        if descendants
            .iter()
            .any(|c| c.immutable || c.parents.len() != 1)
        {
            return Err(LandedError::Unsafe(
                "affected history contains immutable or merge commits".into(),
            ));
        }
        for commit in &descendants {
            if descendants
                .iter()
                .filter(|child| child.parents.contains(&commit.commit_id))
                .count()
                > 1
            {
                return Err(LandedError::Unsafe(
                    "affected history has another branch".into(),
                ));
            }
        }
        self.validate_obsolete_refs(&local, cleanup).await?;
        if !self
            .resolve_revset(&format!("{root}:: & (working_copies() ~ @)"))
            .await?
            .is_empty()
        {
            return Err(LandedError::Unsafe(
                "another workspace uses the affected stack".into(),
            ));
        }
        let last = local.last().unwrap();
        let remaining_root = descendants
            .iter()
            .find(|c| c.parents.contains(last))
            .map(|c| c.commit_id.clone());
        let bookmark_removals = cleanup
            .iter()
            .filter(|name| {
                path[..local.len()]
                    .iter()
                    .any(|c| c.local_bookmark_names.contains(name))
            })
            .cloned()
            .collect();
        Ok(Some(LandedPlan {
            local,
            change_ids,
            trunk: trunk.clone(),
            remaining_root,
            bookmark_removals,
            operation,
        }))
    }

    pub(crate) async fn validate_obsolete_refs(
        &self,
        local: &[String],
        cleanup: &[String],
    ) -> Result<(), LandedError> {
        let prefix = local.join(" | ");
        if !self
            .resolve_revset(&format!("({prefix}) & (tags() | working_copies())"))
            .await?
            .is_empty()
        {
            return Err(LandedError::Unsafe(
                "landed local copies still have bookmarks, tags, or workspaces".into(),
            ));
        }
        for reference in self.bookmark_refs().await? {
            if reference
                .target
                .iter()
                .flatten()
                .any(|id| local.contains(id))
                && !(cleanup.contains(&reference.name)
                    && matches!(reference.remote.as_deref(), None | Some("git")))
            {
                return Err(LandedError::Unsafe(
                    "landed local copies still have bookmarks, tags, or workspaces".into(),
                ));
            }
        }
        Ok(())
    }

    /// Queue every comparison, bound running jj processes by available logical
    /// CPUs, and retain input order after draining all outcomes. Reads are
    /// pinned to the planning operation so concurrent commands never
    /// snapshot the workspace.
    pub(crate) async fn identical_patches(
        &self,
        operation: &str,
        pairs: &[(&str, &str)],
    ) -> Vec<Result<bool, JjError>> {
        let concurrency =
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        self.identical_patches_with_limit(operation, pairs, concurrency)
            .await
    }

    async fn identical_patches_with_limit(
        &self,
        operation: &str,
        pairs: &[(&str, &str)],
        concurrency: usize,
    ) -> Vec<Result<bool, JjError>> {
        let mut results: Vec<_> = futures::stream::iter(pairs.iter().copied().enumerate().map(
            |(index, (from, to))| async move {
                let result = self
                    .runner
                    .run_jj(&[
                        "--at-op",
                        operation,
                        "interdiff",
                        "--from",
                        from,
                        "--to",
                        to,
                        "--summary",
                    ])
                    .await;
                (index, result.map(|output| output.trim().is_empty()))
            },
        ))
        .buffer_unordered(concurrency)
        .collect()
        .await;
        results.sort_unstable_by_key(|(index, _)| *index);
        results.into_iter().map(|(_, result)| result).collect()
    }

    /// Rebase survivors first. If that fails or conflicts, retain every local
    /// landed copy and do not publish anything. Never override immutability.
    pub async fn apply_landed(&self, plan: &LandedPlan) -> Result<(), LandedError> {
        let operation = self
            .runner
            .run_jj(&["op", "log", "--no-graph", "--limit", "1", "-T", "id"])
            .await?;
        if operation != plan.operation {
            return Err(LandedError::Unsafe(
                "repository changed since reconciliation was planned; re-run submission".into(),
            ));
        }
        if let Some(root) = &plan.remaining_root {
            self.runner
                .run_jj(&["rebase", "--source", root, "--destination", &plan.trunk])
                .await?;
            let conflicts = self.resolve_revset("conflicts() & ~ immutable()").await?;
            if !conflicts.is_empty() {
                return Err(LandedError::Unsafe(
                    "rebase produced conflicts; local landed copies were retained; inspect `jj op \
                     log` and resolve or undo the rebase"
                        .into(),
                ));
            }
        }
        if !plan.bookmark_removals.is_empty() {
            let mut args = vec!["bookmark", "forget", "--"];
            args.extend(plan.bookmark_removals.iter().map(String::as_str));
            self.runner.run_jj(&args).await?;
        }
        let mut args = vec!["abandon"];
        args.extend(plan.local.iter().map(String::as_str));
        self.runner.run_jj(&args).await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "landed_tests.rs"]
mod tests;
