//! Previous tracked targets at fetch boundaries, not title-based matching.
use serde::Deserialize;

use super::BOOKMARK_REF_TEMPLATE;
use super::Jj;
use super::JjError;
use super::parse_commit_refs;
use super::runner::JjRunner;
use super::types::CommitRefData;

#[derive(Deserialize)]
struct Operation {
    parents: Vec<String>,
    description: String,
}

fn parse_operations(output: &str) -> Result<Vec<Operation>, JjError> {
    output
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line).map_err(|source| JjError::ParseError {
                context: "fetch operation history".into(),
                command: String::new(),
                source,
            })
        })
        .collect()
}

impl<R: JjRunner> Jj<R> {
    pub async fn bookmark_refs(&self) -> Result<Vec<CommitRefData>, JjError> {
        self.run_parsed(
            &[
                "bookmark",
                "list",
                "--all-remotes",
                "-T",
                BOOKMARK_REF_TEMPLATE,
            ],
            parse_commit_refs,
        )
        .await
    }

    /// Bounded search. Missing/pruned history is never permission to clean up.
    pub async fn fetch_bookmark_history(&self) -> Result<Vec<Vec<CommitRefData>>, JjError> {
        let operations = self
            .run_parsed(
                &[
                    "op",
                    "log",
                    "--no-graph",
                    "--limit",
                    "100",
                    "-T",
                    "json(self) ++ \"\\n\"",
                ],
                parse_operations,
            )
            .await?;
        let mut snapshots = Vec::new();
        for operation in operations {
            if !operation.description.starts_with("fetch from git remote") {
                continue;
            }
            let [parent] = operation.parents.as_slice() else {
                continue;
            };
            snapshots.push(
                self.run_parsed(
                    &[
                        "--at-op",
                        parent,
                        "bookmark",
                        "list",
                        "--all-remotes",
                        "-T",
                        BOOKMARK_REF_TEMPLATE,
                    ],
                    parse_commit_refs,
                )
                .await?,
            );
        }
        Ok(snapshots)
    }
}
