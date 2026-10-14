//! jj CLI interface.
//!
//! All VCS operations go through this module by shelling out to `jj`. No direct
//! git calls, no `git2`, no `gix`. Always pass `--config 'ui.paginate=never'`
//! to avoid pager issues.

pub mod history;
pub mod landed;
pub mod remote;
pub mod runner;
pub mod types;
pub mod version;

use std::collections::HashMap;
use std::collections::HashSet;

use miette::Diagnostic;
use serde::Deserialize;
use thiserror::Error;

use crate::jj::runner::JjRunner;
use crate::jj::types::Bookmark;
use crate::jj::types::BookmarkEntryRaw;
use crate::jj::types::BookmarkPushState;
use crate::jj::types::CommitRefData;
use crate::jj::types::GitRemote;
use crate::jj::types::LogEntry;
use crate::jj::types::LogEntryRaw;
use crate::jj::version::JjVersion;

/// Errors from interacting with `jj`.
#[derive(Debug, Error, Diagnostic)]
pub enum JjError {
    /// The `jj` command exited with a non-zero status.
    #[error("jj command failed: {command}\n{stderr}")]
    #[diagnostic(code(stakk::jj::command_failed))]
    CommandFailed { command: String, stderr: String },

    /// Failed to parse `jj` output.
    #[error("failed to parse jj output ({context}): {source}\ncommand: {command}")]
    #[diagnostic(
        code(stakk::jj::parse_error),
        help(
            "run the command shown above in the same repository to inspect jj's output; include \
             it and `jj --version` when reporting this error (review the output for private data \
             first)"
        )
    )]
    ParseError {
        context: String,
        command: String,
        source: serde_json::Error,
    },

    /// `jj` binary not found.
    #[error("could not run jj: {0}")]
    #[diagnostic(
        code(stakk::jj::not_found),
        help("make sure jj is installed and available on your PATH")
    )]
    NotFound(std::io::Error),

    /// Could not determine the default branch.
    #[error("could not determine default branch; candidates: {candidates:?}")]
    #[diagnostic(
        code(stakk::jj::no_default_branch),
        help("ensure your repo has a trunk bookmark tracked from a remote")
    )]
    NoDefaultBranch { candidates: Vec<String> },
}

// Template for `jj bookmark list`: produces one JSON object per line.
const BOOKMARK_TEMPLATE: &str =
    r#""{\"name\":" ++ json(self.name()) ++ ",\"target\":" ++ json(self.normal_target()) ++ "}\n""#;

// Template for `jj bookmark list` when only names matter: one JSON string per
// line. Deliberately does not go through `BOOKMARK_TEMPLATE`, whose parser
// drops conflicted bookmarks (no normal target) — those names are still taken.
const BOOKMARK_NAME_TEMPLATE: &str = r#"json(self.name()) ++ "\n""#;
const BOOKMARK_REF_TEMPLATE: &str = r#"json(self) ++ "\n""#;

// Template for `jj log` when only commit ids matter: one JSON string per line.
pub(crate) const COMMIT_ID_TEMPLATE: &str = r#"json(commit_id) ++ "\n""#;

// Template for `jj log`: produces one JSON object per line with commit +
// bookmarks + shortest unique change ID prefix.
const LOG_TEMPLATE: &str = r#""{\"commit\":" ++ json(self) ++ ",\"local_bookmarks\":" ++ json(local_bookmarks) ++ ",\"remote_bookmarks\":" ++ json(remote_bookmarks) ++ ",\"immutable\":" ++ immutable ++ ",\"short_change_id\":\"" ++ change_id.shortest() ++ "\"}\n""#;

const FILES_TEMPLATE: &str = r#""{\"commit_id\":" ++ json(commit_id) ++ ",\"files\":" ++ json(diff.files().map(|f| f.path().display())) ++ "}\n""#;

#[derive(Deserialize)]
struct CommitFiles {
    commit_id: String,
    files: Vec<String>,
}

/// Main interface for interacting with `jj`.
pub struct Jj<R: JjRunner> {
    runner: R,
}

impl<R: JjRunner> Jj<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }

    /// Keep the invocation attached to errors from parsing its output.
    async fn run_parsed<T>(
        &self,
        args: &[&str],
        parse: fn(&str) -> Result<T, JjError>,
    ) -> Result<T, JjError> {
        let output = self.runner.run_jj(args).await?;
        parse(&output).map_err(|mut error| {
            if let JjError::ParseError { command, .. } = &mut error {
                *command = runner::render_command(args);
            }
            error
        })
    }

    /// Query and parse `jj --version`.
    ///
    /// Returns `Ok(None)` when jj ran but produced output we couldn't parse
    /// (e.g. an unusual dev build) — callers should stay silent in that case.
    /// Returns `Err` only when jj could not be run at all.
    pub async fn version(&self) -> Result<Option<JjVersion>, JjError> {
        let output = self.runner.run_jj(&["--version"]).await?;
        Ok(version::parse(&output))
    }

    /// List bookmarks matching the given revset, snapshotting working-copy
    /// changes before the graph's subsequent read-only queries.
    pub async fn get_my_bookmarks(&self, revset: &str) -> Result<Vec<Bookmark>, JjError> {
        self.run_parsed(
            &["bookmark", "list", "-r", revset, "-T", BOOKMARK_TEMPLATE],
            parse_bookmarks,
        )
        .await
    }

    /// Every local bookmark name in the repo — the set of names
    /// `jj bookmark create` rejects.
    ///
    /// Unlike [`Jj::get_my_bookmarks`], this takes no revset: it includes
    /// trunk's bookmark, other people's bookmarks, bookmarks on immutable
    /// commits, conflicted bookmarks, and bookmarks deleted locally but still
    /// tracked on a remote. All of those collide on creation, and none of
    /// them are necessarily visible in the change graph.
    pub async fn get_local_bookmark_names(&self) -> Result<HashSet<String>, JjError> {
        self.run_parsed(
            &["bookmark", "list", "-T", BOOKMARK_NAME_TEMPLATE],
            parse_bookmark_names,
        )
        .await
    }

    /// One query for local refs and all recorded remote refs. This uses jj's
    /// cached view, like its own no-op push decision; it does not fetch.
    pub async fn get_bookmark_push_states(
        &self,
        remote: &str,
    ) -> Result<HashMap<String, BookmarkPushState>, JjError> {
        let refs = self
            .run_parsed(
                &[
                    "bookmark",
                    "list",
                    "--all-remotes",
                    "-T",
                    BOOKMARK_REF_TEMPLATE,
                ],
                parse_commit_refs,
            )
            .await?;
        let mut states: HashMap<String, BookmarkPushState> = HashMap::new();
        for reference in refs {
            let target = match reference.target.as_slice() {
                [Some(target)] => Some(target.clone()),
                _ => None,
            };
            match reference.remote.as_deref() {
                None => states.entry(reference.name).or_default().local_target = target,
                Some(name) if name == remote => {
                    let state = states.entry(reference.name).or_default();
                    state.remote_target = target;
                    state.tracked = reference.tracking_target.is_some();
                }
                Some(_) => {}
            }
        }
        Ok(states)
    }

    /// Load combined ancestry in bounded pages, indexed by commit ID. Call
    /// after bookmark discovery has snapshotted working-copy edits.
    pub async fn get_graph_changes(
        &self,
        commit_ids: &[String],
    ) -> Result<HashMap<String, LogEntry>, JjError> {
        let mut changes = HashMap::new();
        // Bound command-line size as well as each response. Shared ancestry
        // within a batch is emitted only once by jj's revset union.
        for batch in commit_ids.chunks(100) {
            let range = format!("trunk()..({})", batch.join(" | "));
            let mut offset = 0;
            loop {
                // Timestamp-ranked set differences work across independent
                // branches. Excluding last_seen:: would repeat other branches
                // already returned on a previous page.
                let end = offset + 100;
                let revset = if offset == 0 {
                    format!("latest(({range}), {end})")
                } else {
                    format!("latest(({range}), {end}) ~ latest(({range}), {offset})")
                };
                let page = self
                    .run_parsed(
                        &[
                            "log",
                            "-r",
                            &revset,
                            "--no-graph",
                            "--limit",
                            "100",
                            "--ignore-working-copy",
                            "-T",
                            LOG_TEMPLATE,
                        ],
                        parse_log_entries,
                    )
                    .await?;
                let len = page.len();
                for change in page {
                    changes.insert(change.commit_id.clone(), change);
                }
                if len < 100 {
                    break;
                }
                offset += 100;
            }
        }
        Ok(changes)
    }

    /// List git remotes.
    pub async fn get_git_remote_list(&self) -> Result<Vec<GitRemote>, JjError> {
        let output = self.runner.run_jj(&["git", "remote", "list"]).await?;
        Ok(parse_git_remote_list(&output))
    }

    /// Detect the default branch name from `trunk()`.
    pub async fn get_default_branch(&self) -> Result<String, JjError> {
        let entries = self
            .run_parsed(
                &[
                    "log",
                    "-r",
                    "trunk()",
                    "--no-graph",
                    "--limit",
                    "1",
                    "-T",
                    LOG_TEMPLATE,
                ],
                parse_log_entries,
            )
            .await?;
        let entry = entries
            .first()
            .ok_or_else(|| JjError::NoDefaultBranch { candidates: vec![] })?;

        // Filter out the internal "git" remote — we want the real remote name
        // like "origin".
        let candidates: Vec<&str> = entry
            .remote_bookmark_names
            .iter()
            .filter(|name| {
                // Remote bookmark names from jj include entries like
                // "main@origin" and "main@git". Filter for non-"git" remotes.
                !name.ends_with("@git")
            })
            .map(String::as_str)
            .collect();

        match candidates.first() {
            Some(name) => {
                // Strip the "@remote" suffix to get just the branch name.
                let branch = name.split('@').next().unwrap_or(name);
                Ok(branch.to_string())
            }
            None => Err(JjError::NoDefaultBranch {
                candidates: entry.remote_bookmark_names.clone(),
            }),
        }
    }

    /// Push a bookmark to a remote.
    pub async fn push_bookmark(&self, bookmark: &str, remote: &str) -> Result<(), JjError> {
        self.push_bookmarks(&[bookmark], remote).await
    }

    /// Publish multiple bookmarks using one connection and jj operation.
    pub async fn push_bookmarks(&self, bookmarks: &[&str], remote: &str) -> Result<(), JjError> {
        if bookmarks.is_empty() {
            return Ok(());
        }
        let mut args = vec!["git", "push", "--remote", remote];
        for bookmark in bookmarks {
            args.extend(["--bookmark", bookmark]);
        }
        self.runner.run_jj(&args).await?;
        Ok(())
    }

    /// Create a bookmark on a specific revision.
    pub async fn create_bookmark(&self, name: &str, revision: &str) -> Result<(), JjError> {
        self.runner
            .run_jj(&["bookmark", "create", name, "-r", revision])
            .await?;
        Ok(())
    }

    /// Delete local bookmarks in one repository operation.
    ///
    /// For a bookmark that was never pushed this is purely local. A bookmark
    /// with a tracked remote counterpart would have its deletion propagated
    /// on the next push, so callers pass only never-pushed names.
    pub async fn delete_bookmarks(&self, names: &[&str]) -> Result<(), JjError> {
        if names.is_empty() {
            return Ok(());
        }
        let mut args = vec!["bookmark", "delete", "--"];
        args.extend_from_slice(names);
        self.runner.run_jj(&args).await?;
        Ok(())
    }

    /// Get head changes matching the given revset.
    ///
    /// These are the tips of branches that may not have bookmarks yet.
    /// Used to discover unbookmarked changes beyond the last bookmark.
    /// Call after `get_my_bookmarks` has snapshotted the working copy.
    pub async fn get_heads(&self, revset: &str) -> Result<Vec<LogEntry>, JjError> {
        self.run_parsed(
            &[
                "log",
                "-r",
                revset,
                "--no-graph",
                "--limit",
                "100",
                "--ignore-working-copy",
                "-T",
                LOG_TEMPLATE,
            ],
            parse_log_entries,
        )
        .await
    }

    /// Commit ids of every commit in `revset`, in `jj log` order.
    ///
    /// The revset goes to jj verbatim, so anything `jj log -r` accepts
    /// resolves here. A revset jj rejects — an unknown symbol, an ambiguous
    /// id prefix, a syntax error — surfaces as [`JjError::CommandFailed`]
    /// carrying jj's message; a valid revset that selects nothing is
    /// `Ok(vec![])`.
    pub async fn resolve_revset(&self, revset: &str) -> Result<Vec<String>, JjError> {
        self.run_parsed(
            &["log", "-r", revset, "--no-graph", "-T", COMMIT_ID_TEMPLATE],
            parse_commit_ids,
        )
        .await
    }

    /// Check the three-dot diff used by PRs. Ambiguous merge bases or missing
    /// commits fail the check, so callers must fall back to ordered pushes.
    pub async fn has_nonempty_pr_diff(&self, base: &str, head: &str) -> Result<bool, JjError> {
        let base = serde_json::to_string(base).expect("string serialization");
        let quoted_head = serde_json::to_string(head).expect("string serialization");
        let merge_base = format!("heads(::{base} & ::{quoted_head})");
        let output = self
            .runner
            .run_jj(&[
                "--ignore-working-copy",
                "diff",
                "--from",
                &merge_base,
                "--to",
                head,
                "--name-only",
            ])
            .await?;
        Ok(!output.trim().is_empty())
    }

    /// Fetch changed paths once per commit, in bounded batches. Graph discovery
    /// has already snapshotted the working copy; these explicit IDs need no
    /// scan.
    pub async fn get_diff_files(
        &self,
        commit_ids: &[String],
    ) -> Result<HashMap<String, Vec<String>>, JjError> {
        let mut files = HashMap::new();
        for batch in commit_ids.chunks(100) {
            let revset = batch.join(" | ");
            let entries = self
                .run_parsed(
                    &[
                        "log",
                        "-r",
                        &revset,
                        "--no-graph",
                        "--ignore-working-copy",
                        "-T",
                        FILES_TEMPLATE,
                    ],
                    parse_commit_files,
                )
                .await?;
            for entry in entries {
                files.insert(entry.commit_id, entry.files);
            }
        }
        Ok(files)
    }
}

fn parse_commit_files(output: &str) -> Result<Vec<CommitFiles>, JjError> {
    output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line).map_err(|source| JjError::ParseError {
                context: "commit file lists".into(),
                command: String::new(),
                source,
            })
        })
        .collect()
}

fn parse_commit_refs(output: &str) -> Result<Vec<CommitRefData>, JjError> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            serde_json::from_str(line).map_err(|source| JjError::ParseError {
                context: "bookmark push targets".into(),
                command: String::new(),
                source,
            })
        })
        .collect()
}

fn parse_bookmarks(output: &str) -> Result<Vec<Bookmark>, JjError> {
    let mut seen = std::collections::HashSet::new();
    let mut bookmarks = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let raw: BookmarkEntryRaw =
            serde_json::from_str(line).map_err(|e| JjError::ParseError {
                context: "bookmark list".to_string(),
                command: String::new(),
                source: e,
            })?;
        // When a bookmark is unsynced, jj emits separate entries for the local
        // and remote tracking targets. Keep only the first (local) entry.
        if !seen.insert(raw.name.clone()) {
            continue;
        }
        // Skip conflicted bookmarks (no normal target).
        if let Some(target) = raw.target {
            bookmarks.push(Bookmark {
                name: raw.name,
                commit_id: target.commit_id,
                change_id: target.change_id,
            });
        }
    }
    Ok(bookmarks)
}

/// Parse the output of [`BOOKMARK_NAME_TEMPLATE`]: one JSON string per line.
///
/// A bookmark can appear more than once (unsynced bookmarks emit a local and a
/// remote entry, deleted-but-tracked ones only remote entries); the set
/// collapses those.
fn parse_bookmark_names(output: &str) -> Result<HashSet<String>, JjError> {
    let mut names = HashSet::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let name: String = serde_json::from_str(line).map_err(|e| JjError::ParseError {
            context: "bookmark name list".to_string(),
            command: String::new(),
            source: e,
        })?;
        names.insert(name);
    }
    Ok(names)
}

/// Parse the output of [`COMMIT_ID_TEMPLATE`]: one JSON string per line.
fn parse_commit_ids(output: &str) -> Result<Vec<String>, JjError> {
    let mut ids = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let id: String = serde_json::from_str(line).map_err(|e| JjError::ParseError {
            context: "commit id list".to_string(),
            command: String::new(),
            source: e,
        })?;
        ids.push(id);
    }
    Ok(ids)
}

fn parse_log_entries(output: &str) -> Result<Vec<LogEntry>, JjError> {
    let mut entries = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let raw: LogEntryRaw = serde_json::from_str(line).map_err(|e| JjError::ParseError {
            context: "log entry".to_string(),
            command: String::new(),
            source: e,
        })?;
        entries.push(LogEntry {
            commit_id: raw.commit.commit_id,
            change_id: raw.commit.change_id,
            description: raw.commit.description,
            parents: raw.commit.parents,
            author: raw.commit.author,
            committer: raw.commit.committer,
            local_bookmark_names: raw.local_bookmarks.iter().map(|b| b.name.clone()).collect(),
            remote_bookmark_names: raw
                .remote_bookmarks
                .iter()
                .map(|b| match &b.remote {
                    Some(remote) => format!("{}@{}", b.name, remote),
                    None => b.name.clone(),
                })
                .collect(),
            immutable: raw.immutable,
            short_change_id: raw.short_change_id,
        });
    }
    Ok(entries)
}

fn parse_git_remote_list(output: &str) -> Vec<GitRemote> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(2, char::is_whitespace);
            let name = parts.next()?.trim();
            let url = parts.next()?.trim();
            if name.is_empty() || url.is_empty() {
                return None;
            }
            Some(GitRemote {
                name: name.to_string(),
                url: url.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- parse_bookmarks tests --

    #[tokio::test]
    async fn file_list_batches_are_bounded_and_keep_empty_commits() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;

        let calls = AtomicUsize::new(0);
        let jj = Jj::new(MockJjRunner {
            handler: |args: &[&str]| {
                calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(args[0], "log");
                assert!(args.contains(&"--ignore-working-copy"));
                assert!(!args.contains(&"--limit"));
                let ids: Vec<_> = args[2].split(" | ").collect();
                assert!(ids.len() <= 100);
                Ok(ids
                    .iter()
                    .map(|id| format!(r#"{{"commit_id":"{id}","files":[]}}"#))
                    .collect::<Vec<_>>()
                    .join("\n"))
            },
        });
        assert!(jj.get_diff_files(&[]).await.unwrap().is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let ids: Vec<_> = (0..201).map(|i| format!("c{i}")).collect();
        let files = jj.get_diff_files(&ids).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(files.len(), 201);
        assert!(files.values().all(Vec::is_empty));
    }

    #[test]
    fn file_lists_preserve_json_paths_and_require_files() {
        let files = parse_commit_files(
            r#"{"commit_id":"c1","files":["space name.rs","quote\".rs","line\nbreak.rs","{old => new}.rs"]}"#,
        )
        .unwrap();
        assert_eq!(
            files[0].files,
            vec![
                "space name.rs",
                "quote\".rs",
                "line\nbreak.rs",
                "{old => new}.rs"
            ]
        );
        assert!(parse_commit_files(r#"{"commit_id":"c1"}"#).is_err());
    }

    #[tokio::test]
    async fn file_list_parse_error_keeps_command() {
        let jj = Jj::new(MockJjRunner {
            handler: |_| Ok("not json".into()),
        });
        let error = jj.get_diff_files(&["c1".into()]).await.unwrap_err();
        let JjError::ParseError { command, .. } = error else {
            panic!("expected parse error");
        };
        assert!(command.contains("--ignore-working-copy"));
        assert!(command.contains("c1"));
    }

    #[test]
    fn parse_bookmarks_single() {
        let input = r#"{"name":"feature","target":{"commit_id":"abc123","parents":["def456"],"change_id":"xyz789","description":"my feature\n","author":{"name":"A","email":"a@b.c","timestamp":"2026-01-01T00:00:00Z"},"committer":{"name":"A","email":"a@b.c","timestamp":"2026-01-01T00:00:00Z"}}}"#;
        let bookmarks = parse_bookmarks(input).unwrap();
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].name, "feature");
        assert_eq!(bookmarks[0].commit_id, "abc123");
        assert_eq!(bookmarks[0].change_id, "xyz789");
    }

    #[test]
    fn parse_bookmarks_multiple() {
        let input = concat!(
            r#"{"name":"a","target":{"commit_id":"111","parents":[],"change_id":"aaa","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}}}"#,
            "\n",
            r#"{"name":"b","target":{"commit_id":"222","parents":[],"change_id":"bbb","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}}}"#,
        );
        let bookmarks = parse_bookmarks(input).unwrap();
        assert_eq!(bookmarks.len(), 2);
        assert_eq!(bookmarks[0].name, "a");
        assert_eq!(bookmarks[1].name, "b");
    }

    #[test]
    fn parse_bookmarks_conflicted_skipped() {
        let input = r#"{"name":"conflict","target":null}"#;
        let bookmarks = parse_bookmarks(input).unwrap();
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn parse_bookmarks_empty_input() {
        let bookmarks = parse_bookmarks("").unwrap();
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn parse_bookmarks_deduplicates_unsynced() {
        // When a bookmark is unsynced, jj emits two entries: local and remote
        // tracking target. We should keep only the first (local) entry.
        let local = r#"{"name":"feat","target":{"commit_id":"new","parents":[],"change_id":"x1","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}}}"#;
        let remote = r#"{"name":"feat","target":{"commit_id":"old","parents":[],"change_id":"x2","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}}}"#;
        let input = format!("{local}\n{remote}");
        let bookmarks = parse_bookmarks(&input).unwrap();
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].name, "feat");
        assert_eq!(bookmarks[0].commit_id, "new");
    }

    // -- parse_bookmark_names tests --

    #[test]
    fn parse_bookmark_names_collects_and_dedupes() {
        // A deleted-but-tracked bookmark emits one line per remote entry, so
        // the same name can repeat.
        let input = "\"main\"\n\"feat\"\n\"feat\"\n";
        let names = parse_bookmark_names(input).unwrap();
        assert_eq!(
            names,
            HashSet::from(["main".to_string(), "feat".to_string()])
        );
    }

    #[test]
    fn parse_bookmark_names_keeps_conflicted_bookmarks() {
        // Conflicted bookmarks have no normal target and are dropped by
        // `parse_bookmarks`, but their names are still taken.
        let conflicted = r#"{"name":"conflict","target":null}"#;
        assert!(parse_bookmarks(conflicted).unwrap().is_empty());
        assert!(
            parse_bookmark_names("\"conflict\"\n")
                .unwrap()
                .contains("conflict")
        );
    }

    #[test]
    fn parse_bookmark_names_handles_quoting_and_empty_input() {
        assert!(parse_bookmark_names("").unwrap().is_empty());
        let names = parse_bookmark_names("\"weird\\\"name\"\n").unwrap();
        assert!(names.contains("weird\"name"));
    }

    #[test]
    fn parse_bookmark_names_rejects_malformed_output() {
        let err = parse_bookmark_names("not-json\n").unwrap_err();
        assert!(matches!(err, JjError::ParseError { .. }));
    }

    #[tokio::test]
    async fn get_local_bookmark_names_passes_no_revset() {
        let runner = MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(args[0], "bookmark");
                assert_eq!(args[1], "list");
                // No `-r`: the reserved-name set must not be narrowed by any
                // revset.
                assert!(!args.contains(&"-r"), "unexpected revset: {args:?}");
                assert_eq!(args[2], "-T");
                Ok("\"main\"\n\"feat\"\n".to_string())
            },
        };
        let jj = Jj::new(runner);
        let names = jj.get_local_bookmark_names().await.unwrap();
        assert_eq!(
            names,
            HashSet::from(["main".to_string(), "feat".to_string()])
        );
    }

    // -- parse_log_entries tests --

    #[test]
    fn parse_log_entries_conflicted_bookmark_with_absent_target() {
        // jj 0.46 emits null for the absent side of a modify/delete conflict.
        let input = r#"{"commit":{"commit_id":"abc","parents":[],"change_id":"xyz","description":"desc\n","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[{"name":"conflict","target":["abc","def",null]}],"remote_bookmarks":[{"name":"conflict","remote":"origin","target":[null,"abc"],"tracking_target":[null]}],"immutable":false,"short_change_id":"xyz"}"#;
        let entries = parse_log_entries(input).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].commit_id, "abc");
        assert_eq!(entries[0].local_bookmark_names, vec!["conflict"]);
        assert_eq!(entries[0].remote_bookmark_names, vec!["conflict@origin"]);
    }

    #[test]
    fn parse_log_entries_single() {
        let input = r#"{"commit":{"commit_id":"abc","parents":["def"],"change_id":"xyz","description":"desc\n","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[{"name":"feat","target":["abc"]}],"remote_bookmarks":[{"name":"feat","remote":"origin","target":["abc"],"tracking_target":["abc"]}],"immutable":false,"short_change_id":"xyz"}"#;
        let entries = parse_log_entries(input).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].commit_id, "abc");
        assert_eq!(entries[0].local_bookmark_names, vec!["feat"]);
        assert_eq!(entries[0].remote_bookmark_names, vec!["feat@origin"]);
    }

    #[test]
    fn parse_log_entries_no_bookmarks() {
        let input = r#"{"commit":{"commit_id":"abc","parents":[],"change_id":"xyz","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[],"remote_bookmarks":[],"immutable":false,"short_change_id":"xyz"}"#;
        let entries = parse_log_entries(input).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].local_bookmark_names.is_empty());
        assert!(entries[0].remote_bookmark_names.is_empty());
    }

    #[test]
    fn parse_log_entries_multiple() {
        let line1 = r#"{"commit":{"commit_id":"aaa","parents":[],"change_id":"x1","description":"first","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[],"remote_bookmarks":[],"immutable":false,"short_change_id":"x1"}"#;
        let line2 = r#"{"commit":{"commit_id":"bbb","parents":["aaa"],"change_id":"x2","description":"second","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[],"remote_bookmarks":[],"immutable":false,"short_change_id":"x2"}"#;
        let input = format!("{line1}\n{line2}");
        let entries = parse_log_entries(&input).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].commit_id, "aaa");
        assert_eq!(entries[1].commit_id, "bbb");
    }

    #[test]
    fn parse_log_entries_immutable_true() {
        let input = r#"{"commit":{"commit_id":"abc","parents":[],"change_id":"xyz","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[{"name":"pinned","target":["abc"]}],"remote_bookmarks":[],"immutable":true,"short_change_id":"xyz"}"#;
        let entries = parse_log_entries(input).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].immutable);
        assert_eq!(entries[0].local_bookmark_names, vec!["pinned"]);
    }

    /// The `immutable` field is deliberately not serde-defaulted: output from
    /// a template that doesn't emit it must fail loudly, not parse as false.
    #[test]
    fn parse_log_entries_missing_immutable_is_error() {
        let input = r#"{"commit":{"commit_id":"abc","parents":[],"change_id":"xyz","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[],"remote_bookmarks":[],"short_change_id":"xyz"}"#;
        let result = parse_log_entries(input);
        assert!(matches!(result, Err(JjError::ParseError { .. })));
    }

    // -- parse_git_remote_list tests --

    #[test]
    fn parse_git_remote_list_single() {
        let input = "origin git@github.com:glennib/stakk.git\n";
        let remotes = parse_git_remote_list(input);
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].name, "origin");
        assert_eq!(remotes[0].url, "git@github.com:glennib/stakk.git");
    }

    #[test]
    fn parse_git_remote_list_multiple() {
        let input =
            "origin git@github.com:owner/repo.git\nupstream https://github.com/other/repo.git\n";
        let remotes = parse_git_remote_list(input);
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes[0].name, "origin");
        assert_eq!(remotes[1].name, "upstream");
        assert_eq!(remotes[1].url, "https://github.com/other/repo.git");
    }

    #[test]
    fn parse_git_remote_list_empty() {
        let remotes = parse_git_remote_list("");
        assert!(remotes.is_empty());
    }

    // -- Integration tests with mock runner --

    #[tokio::test]
    async fn pr_diff_checks_use_the_merge_base_and_do_not_snapshot_the_working_copy() {
        let jj = Jj::new(MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(
                    args,
                    [
                        "--ignore-working-copy",
                        "diff",
                        "--from",
                        "heads(::\"base\" & ::\"head\")",
                        "--to",
                        "head",
                        "--name-only"
                    ]
                );
                Ok("a.txt\n".into())
            },
        });
        assert!(jj.has_nonempty_pr_diff("base", "head").await.unwrap());
        let jj = Jj::new(MockJjRunner {
            handler: |_: &[&str]| Ok(String::new()),
        });
        assert!(!jj.has_nonempty_pr_diff("base", "head").await.unwrap());
    }

    #[tokio::test]
    async fn push_states_skip_only_normal_tracked_matching_targets() {
        let refs = serde_json::json!([
            {"name":"synced","target":["a"]},
            {"name":"synced","remote":"origin","target":["a"],"tracking_target":["a"]},
            {"name":"changed","target":["b"]},
            {"name":"changed","remote":"origin","target":["old"],"tracking_target":["old"]},
            {"name":"untracked","target":["a"]},
            {"name":"untracked","remote":"origin","target":["a"]},
            {"name":"local-conflict","target":["a",null]},
            {"name":"local-conflict","remote":"origin","target":["a"],"tracking_target":["a"]},
            {"name":"remote-conflict","target":["a"]},
            {"name":"remote-conflict","remote":"origin","target":["a",null],"tracking_target":["a"]},
            {"name":"other-remote","target":["a"]},
            {"name":"other-remote","remote":"git","target":["a"],"tracking_target":["a"]},
            {"name":"remote-only","remote":"origin","target":["a"],"tracking_target":["a"]},
        ]);
        let input = refs
            .as_array()
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let jj = Jj::new(MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(
                    args,
                    [
                        "bookmark",
                        "list",
                        "--all-remotes",
                        "-T",
                        BOOKMARK_REF_TEMPLATE
                    ]
                );
                Ok(input.clone())
            },
        });
        let states = jj.get_bookmark_push_states("origin").await.unwrap();
        assert!(states["synced"].is_synced());
        for name in [
            "changed",
            "untracked",
            "local-conflict",
            "remote-conflict",
            "other-remote",
            "remote-only",
        ] {
            assert!(!states[name].is_synced(), "must not skip {name}");
        }
    }

    #[tokio::test]
    async fn push_bookmarks_uses_one_command_with_explicit_names() {
        let jj = Jj::new(MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(
                    args,
                    [
                        "git",
                        "push",
                        "--remote",
                        "origin",
                        "--bookmark",
                        "feat-a",
                        "--bookmark",
                        "feat-b"
                    ]
                );
                Ok(String::new())
            },
        });
        jj.push_bookmarks(&["feat-a", "feat-b"], "origin")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn push_bookmarks_empty_batch_does_not_run_jj() {
        let jj = Jj::new(MockJjRunner {
            handler: |_: &[&str]| panic!("empty batch must not run jj"),
        });
        jj.push_bookmarks(&[], "origin").await.unwrap();
    }

    #[tokio::test]
    async fn delete_bookmarks_uses_one_command_and_separates_names_from_options() {
        let jj = Jj::new(MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(args, ["bookmark", "delete", "--", "feat-a", "feat-b"]);
                Ok(String::new())
            },
        });
        jj.delete_bookmarks(&["feat-a", "feat-b"]).await.unwrap();
    }

    #[tokio::test]
    async fn delete_bookmarks_empty_batch_does_not_run_jj() {
        let jj = Jj::new(MockJjRunner {
            handler: |_: &[&str]| panic!("empty batch must not run jj"),
        });
        jj.delete_bookmarks(&[]).await.unwrap();
    }

    #[tokio::test]
    async fn parse_error_includes_the_command_that_produced_the_output() {
        let jj = Jj::new(MockJjRunner {
            handler: |_: &[&str]| Ok("not-json\n".to_string()),
        });
        let error = jj.get_heads("trunk()..@").await.unwrap_err();
        let message = error.to_string();
        assert!(message.contains("log entry"));
        assert!(message.contains(&runner::render_command(&[
            "log",
            "-r",
            "trunk()..@",
            "--no-graph",
            "--limit",
            "100",
            "--ignore-working-copy",
            "-T",
            LOG_TEMPLATE,
        ])));
    }

    struct MockJjRunner<F: Fn(&[&str]) -> Result<String, JjError> + Send + Sync> {
        handler: F,
    }

    impl<F> JjRunner for MockJjRunner<F>
    where
        F: Fn(&[&str]) -> Result<String, JjError> + Send + Sync,
    {
        fn run_jj(
            &self,
            args: &[&str],
        ) -> impl std::future::Future<Output = Result<String, JjError>> + Send {
            std::future::ready((self.handler)(args))
        }
    }

    #[tokio::test]
    async fn get_my_bookmarks_integration() {
        let runner = MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(args[0], "bookmark");
                assert_eq!(args[1], "list");
                assert_eq!(args[3], "custom-revset");
                assert!(!args.contains(&"--ignore-working-copy"));
                Ok(r#"{"name":"my-feature","target":{"commit_id":"abc","parents":[],"change_id":"xyz","description":"feat","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}}}"#.to_string())
            },
        };
        let jj = Jj::new(runner);
        let bookmarks = jj.get_my_bookmarks("custom-revset").await.unwrap();
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].name, "my-feature");
    }

    #[tokio::test]
    async fn resolve_revset_passes_the_revset_verbatim_and_keeps_order() {
        let runner = MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(
                    args,
                    [
                        "log",
                        "-r",
                        "trunk()..@",
                        "--no-graph",
                        "-T",
                        COMMIT_ID_TEMPLATE
                    ]
                );
                Ok("\"bbb222\"\n\"aaa111\"\n".to_string())
            },
        };
        let jj = Jj::new(runner);
        let ids = jj.resolve_revset("trunk()..@").await.unwrap();
        assert_eq!(ids, vec!["bbb222", "aaa111"]);
    }

    #[tokio::test]
    async fn resolve_revset_empty_selection_is_ok_and_empty() {
        let runner = MockJjRunner {
            handler: |_: &[&str]| Ok(String::new()),
        };
        let jj = Jj::new(runner);
        assert!(jj.resolve_revset("none()").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn get_git_remote_list_integration() {
        let runner = MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(args[0], "git");
                assert_eq!(args[1], "remote");
                Ok("origin git@github.com:glennib/stakk.git\n".to_string())
            },
        };
        let jj = Jj::new(runner);
        let remotes = jj.get_git_remote_list().await.unwrap();
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].name, "origin");
    }

    #[tokio::test]
    async fn get_default_branch_integration() {
        let runner = MockJjRunner {
            handler: |_args: &[&str]| {
                Ok(r#"{"commit":{"commit_id":"abc","parents":[],"change_id":"xyz","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[{"name":"main","target":["abc"]}],"remote_bookmarks":[{"name":"main","remote":"git","target":["abc"],"tracking_target":["abc"]},{"name":"main","remote":"origin","target":["abc"],"tracking_target":["abc"]}],"immutable":false,"short_change_id":"xyz"}"#.to_string())
            },
        };
        let jj = Jj::new(runner);
        let branch = jj.get_default_branch().await.unwrap();
        assert_eq!(branch, "main");
    }

    #[tokio::test]
    async fn get_default_branch_no_remote_bookmarks() {
        let runner = MockJjRunner {
            handler: |_args: &[&str]| {
                Ok(r#"{"commit":{"commit_id":"abc","parents":[],"change_id":"xyz","description":"","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[],"remote_bookmarks":[],"immutable":false,"short_change_id":"xyz"}"#.to_string())
            },
        };
        let jj = Jj::new(runner);
        let result = jj.get_default_branch().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn graph_changes_batch_starting_points() {
        let runner = MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(args[0], "log");
                assert!(args.contains(&"--ignore-working-copy"));
                assert_eq!(args[2], "latest((trunk()..(c1 | c2)), 100)");
                Ok(r#"{"commit":{"commit_id":"c1","parents":["c0"],"change_id":"ch1","description":"change 1","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[],"remote_bookmarks":[],"immutable":false,"short_change_id":"ch1"}"#.to_string())
            },
        };
        let jj = Jj::new(runner);
        let entries = jj
            .get_graph_changes(&["c1".into(), "c2".into()])
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries["c1"].commit_id, "c1");
    }

    #[tokio::test]
    async fn empty_graph_does_not_query_ancestry() {
        let runner = MockJjRunner {
            handler: |_: &[&str]| panic!("empty graph must not query ancestry"),
        };
        let jj = Jj::new(runner);
        let entries = jj.get_graph_changes(&[]).await.unwrap();
        assert!(entries.is_empty());
    }

    #[tokio::test]
    async fn ancestry_batches_bound_command_line_size() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;

        let calls = AtomicUsize::new(0);
        let jj = Jj::new(MockJjRunner {
            handler: |args: &[&str]| {
                let batch = calls.fetch_add(1, Ordering::SeqCst);
                let ids = (batch * 100..((batch + 1) * 100).min(201))
                    .map(|i| format!("c{i}"))
                    .collect::<Vec<_>>()
                    .join(" | ");
                assert_eq!(args[2], format!("latest((trunk()..({ids})), 100)"));
                assert!(args.contains(&"--ignore-working-copy"));
                Ok(String::new())
            },
        });
        let ids = (0..201).map(|i| format!("c{i}")).collect::<Vec<_>>();
        assert!(jj.get_graph_changes(&ids).await.unwrap().is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn ancestry_pagination_handles_exact_page_boundaries() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;

        for count in [100, 101, 200] {
            let calls = AtomicUsize::new(0);
            let jj = Jj::new(MockJjRunner {
                handler: |args: &[&str]| {
                    let offset = calls.fetch_add(1, Ordering::SeqCst) * 100;
                    let end = offset + 100;
                    let expected = if offset == 0 {
                        format!("latest((trunk()..(left | right)), {end})")
                    } else {
                        format!(
                            "latest((trunk()..(left | right)), {end}) ~ latest((trunk()..(left | \
                             right)), {offset})"
                        )
                    };
                    assert_eq!(args[2], expected);
                    Ok((offset..end.min(count))
                        .map(|i| {
                            serde_json::json!({
                                "commit": {
                                    "commit_id": format!("c{i}"), "parents": [],
                                    "change_id": format!("ch{i}"), "description": "",
                                    "author": {"name": "T", "email": "t@t.t", "timestamp": "T"},
                                    "committer": {"name": "T", "email": "t@t.t", "timestamp": "T"}
                                },
                                "local_bookmarks": [], "remote_bookmarks": [],
                                "immutable": false, "short_change_id": format!("ch{i}")
                            })
                            .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join("\n"))
                },
            });
            let changes = jj
                .get_graph_changes(&["left".into(), "right".into()])
                .await
                .unwrap();
            assert_eq!(changes.len(), count);
            assert_eq!(calls.load(Ordering::SeqCst), count / 100 + 1);
        }
    }

    #[tokio::test]
    async fn get_heads_integration() {
        let runner = MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(args[0], "log");
                assert!(args.contains(&"--ignore-working-copy"));
                assert_eq!(args[2], "custom-heads-revset");
                Ok(r#"{"commit":{"commit_id":"h1","parents":["c_a"],"change_id":"ch_h1","description":"unbookmarked head","author":{"name":"A","email":"a@b.c","timestamp":"T"},"committer":{"name":"A","email":"a@b.c","timestamp":"T"}},"local_bookmarks":[],"remote_bookmarks":[],"immutable":false,"short_change_id":"ch_h"}"#.to_string())
            },
        };
        let jj = Jj::new(runner);
        let heads = jj.get_heads("custom-heads-revset").await.unwrap();
        assert_eq!(heads.len(), 1);
        assert_eq!(heads[0].commit_id, "h1");
        assert_eq!(heads[0].change_id, "ch_h1");
        assert!(heads[0].local_bookmark_names.is_empty());
    }

    #[tokio::test]
    async fn create_bookmark_integration() {
        let runner = MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(args[0], "bookmark");
                assert_eq!(args[1], "create");
                assert_eq!(args[2], "stakk-abcdefghijkl");
                assert_eq!(args[3], "-r");
                assert_eq!(args[4], "abcdefghijklmnop");
                Ok(String::new())
            },
        };
        let jj = Jj::new(runner);
        jj.create_bookmark("stakk-abcdefghijkl", "abcdefghijklmnop")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn version_parses_plain() {
        let runner = MockJjRunner {
            handler: |args: &[&str]| {
                assert_eq!(args, ["--version"]);
                Ok("jj 0.42.0\n".to_string())
            },
        };
        let jj = Jj::new(runner);
        let version = jj.version().await.unwrap();
        assert_eq!(
            version,
            Some(JjVersion {
                major: 0,
                minor: 42,
                patch: 0
            })
        );
    }

    #[tokio::test]
    async fn version_dev_build_parses() {
        let runner = MockJjRunner {
            handler: |_args: &[&str]| {
                Ok("jj 0.42.0-b8f7c455170e3273897aaf94431f8ccfb1afa7ad\n".to_string())
            },
        };
        let jj = Jj::new(runner);
        let version = jj.version().await.unwrap();
        assert_eq!(
            version,
            Some(JjVersion {
                major: 0,
                minor: 42,
                patch: 0
            })
        );
    }

    #[tokio::test]
    async fn version_garbage_is_none() {
        let runner = MockJjRunner {
            handler: |_args: &[&str]| Ok("not a version\n".to_string()),
        };
        let jj = Jj::new(runner);
        assert_eq!(jj.version().await.unwrap(), None);
    }

    #[tokio::test]
    async fn version_runner_error_propagates() {
        let runner = MockJjRunner {
            handler: |_args: &[&str]| Err(JjError::NotFound(std::io::Error::other("boom"))),
        };
        let jj = Jj::new(runner);
        assert!(jj.version().await.is_err());
    }
}
