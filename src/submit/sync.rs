//! Reconcile fetched PR rewrites using prior tracked targets, not titles.
use crate::forge::Forge;
use crate::forge::PrHistory;
use crate::graph::types::SegmentCommit;
use crate::jj::Jj;
use crate::jj::landed::LandedError;
use crate::jj::landed::LandedPlan;
use crate::jj::runner::JjRunner;
use crate::jj::types::CommitRefData;
use crate::jj::types::LogEntry;

pub struct SyncPlan {
    pub landed: LandedPlan,
    pub rewritten: usize,
}

fn target(reference: &CommitRefData) -> Option<&str> {
    match reference.target.as_slice() {
        [Some(id)] => Some(id),
        _ => None,
    }
}

fn tracked(reference: &CommitRefData, remote: &str) -> bool {
    reference.remote.as_deref() == Some(remote)
        && reference.tracking_target == Some(reference.target.clone())
        && target(reference).is_some()
}

fn matching_merge<'a>(prs: &'a [PrHistory], old: &str) -> Option<&'a PrHistory> {
    // A reused branch name is ambiguous even if one old PR was merged.
    match prs {
        [pr] if pr.merged && pr.closed && pr.head_in_repo && pr.head_commit == old => Some(pr),
        _ => None,
    }
}

fn segment(commit: &LogEntry) -> SegmentCommit {
    SegmentCommit {
        commit_id: commit.commit_id.clone(),
        change_id: commit.change_id.clone(),
        description: commit.description.clone(),
        author: commit.author.clone(),
        committer: commit.committer.clone(),
        short_change_id: commit.short_change_id.clone(),
        files: vec![],
        is_immutable: commit.immutable,
        local_bookmark_names: commit.local_bookmark_names.clone(),
    }
}

/// Live merge evidence only authorizes forgetting a bookmark. Commit removal
/// still requires the independent patch/history checks below.
pub async fn plan<R: JjRunner, F: Forge>(
    jj: &Jj<R>,
    forge: &F,
    path: &[SegmentCommit],
    remote: &str,
) -> Result<Option<SyncPlan>, LandedError> {
    let current = jj.bookmark_refs().await?;
    let snapshots = jj.fetch_bookmark_history().await?;
    let mut original = jj.landed_log("trunk()..@-").await?;
    original.reverse();
    // Do not inspect or clean bookmarks on an unrelated active workspace.
    let related = path
        .last()
        .zip(original.last())
        .is_some_and(|(published, old)| {
            snapshots.iter().any(|snapshot| {
                snapshot.iter().any(|prior| {
                    tracked(prior, remote)
                        && target(prior) == Some(old.commit_id.as_str())
                        && current.iter().any(|r| {
                            r.name == prior.name
                                && r.remote.is_none()
                                && target(r) == Some(published.commit_id.as_str())
                        })
                        && current.iter().any(|r| {
                            r.name == prior.name
                                && tracked(r, remote)
                                && target(r) == Some(published.commit_id.as_str())
                        })
                })
            })
        });
    let relevant: Vec<_> = path
        .iter()
        .map(|c| c.commit_id.as_str())
        .chain(
            original
                .iter()
                .filter(|_| related)
                .map(|c| c.commit_id.as_str()),
        )
        .collect();
    let mut cleanup = Vec::new();
    for reference in current.iter().filter(|r| r.remote.is_none()) {
        let Some(id) = target(reference) else {
            continue;
        };
        if !relevant.contains(&id)
            || current.iter().any(|r| {
                r.name == reference.name
                    && r.remote.as_deref() == Some(remote)
                    && r.target.iter().any(Option::is_some)
            })
        {
            continue;
        }
        let previous = snapshots
            .iter()
            .flat_map(|s| s.iter())
            .find(|r| r.name == reference.name && tracked(r, remote));
        let Some(previous) = previous else {
            continue;
        };
        if target(previous) != Some(id) {
            continue;
        }
        let prs = forge.get_pr_history(&reference.name).await?;
        let Some(pr) = matching_merge(&prs, id) else {
            eprintln!(
                "Keeping {}: closed-unmerged, missing, reused, or mismatched PR history.",
                reference.name
            );
            continue;
        };
        let Some(merge) = &pr.merge_commit else {
            continue;
        };
        let quoted = serde_json::to_string(merge).expect("string serialization");
        if jj
            .resolve_revset(&format!("present({quoted}) & ::trunk()"))
            .await?
            .len()
            != 1
            || forge.branch_exists(&reference.name).await?
        {
            continue;
        }
        eprintln!(
            "Merged PR #{} and deleted remote branch: {}",
            pr.number, reference.name
        );
        cleanup.push(reference.name.clone());
    }

    if let (Some(published), Some(workspace_tip)) = (path.last(), original.last()) {
        for snapshot in &snapshots {
            for prior in snapshot.iter().filter(|r| tracked(r, remote)) {
                let Some(old_tip) = target(prior) else {
                    continue;
                };
                if old_tip == published.commit_id {
                    continue;
                }
                let maps_tip = current.iter().any(|r| {
                    r.name == prior.name
                        && r.remote.is_none()
                        && target(r) == Some(published.commit_id.as_str())
                }) && current.iter().any(|r| {
                    r.name == prior.name
                        && tracked(r, remote)
                        && target(r) == Some(published.commit_id.as_str())
                });
                if !maps_tip {
                    continue;
                }
                let old = jj.landed_log(old_tip).await?;
                if old.len() != 1 || old[0].change_id != workspace_tip.change_id {
                    continue;
                }
                if old_tip != workspace_tip.commit_id {
                    return Err(LandedError::Unsafe(
                        "original workspace has local-only edits since its last published version"
                            .into(),
                    ));
                }
                let old_path: Vec<_> = original.iter().map(segment).collect();
                let Some(mut landed) = jj.plan_landed_with_cleanup(&old_path, &cleanup).await?
                else {
                    continue;
                };
                let suffix = &original[landed.local.len()..];
                if suffix.len() != path.len() {
                    return Err(LandedError::Unsafe(
                        "original and published stacks have different lengths; refusing to \
                         discard local-only commits"
                            .into(),
                    ));
                }
                for (old, new) in suffix.iter().zip(path) {
                    let mapped = snapshot.iter().any(|r| {
                        tracked(r, remote)
                            && target(r) == Some(old.commit_id.as_str())
                            && current.iter().any(|c| {
                                c.name == r.name
                                    && c.remote.is_none()
                                    && target(c) == Some(new.commit_id.as_str())
                            })
                            && current.iter().any(|c| {
                                c.name == r.name
                                    && tracked(c, remote)
                                    && target(c) == Some(new.commit_id.as_str())
                            })
                    });
                    if !mapped {
                        return Err(LandedError::Unsafe(
                            "unmapped or local-only patch in the original workspace stack".into(),
                        ));
                    }
                }
                let comparisons: Vec<_> = suffix
                    .iter()
                    .zip(path)
                    .map(|(old, new)| (old.commit_id.as_str(), new.commit_id.as_str()))
                    .collect();
                for result in jj.identical_patches(&landed.operation, &comparisons).await {
                    if !result? {
                        return Err(LandedError::Unsafe(
                            "unmapped or local-only patch in the original workspace stack".into(),
                        ));
                    }
                }
                let working = jj.landed_log("@").await?;
                if working.len() != 1 || working[0].parents != [workspace_tip.commit_id.clone()] {
                    return Err(LandedError::Unsafe(
                        "workspace is not a linear child of the original stack".into(),
                    ));
                }
                landed.local = original.iter().map(|c| c.commit_id.clone()).collect();
                landed.change_ids = original.iter().map(|c| c.change_id.clone()).collect();
                landed.bookmark_removals = cleanup
                    .iter()
                    .filter(|name| {
                        original
                            .iter()
                            .any(|c| c.local_bookmark_names.contains(name))
                    })
                    .cloned()
                    .collect();
                jj.validate_obsolete_refs(&landed.local, &cleanup).await?;
                landed.remaining_root = Some(working[0].commit_id.clone());
                landed.trunk = published.commit_id.clone();
                return Ok(Some(SyncPlan {
                    landed,
                    rewritten: suffix.len(),
                }));
            }
        }
    }
    let landed = if cleanup.is_empty() {
        jj.plan_landed(path).await?
    } else {
        jj.plan_landed_with_cleanup(path, &cleanup).await?
    };
    Ok(landed.map(|landed| SyncPlan {
        landed,
        rewritten: 0,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(merged: bool) -> PrHistory {
        PrHistory {
            number: 1,
            head_commit: "old".into(),
            head_in_repo: true,
            merged,
            closed: true,
            merge_commit: Some("merge".into()),
        }
    }

    #[test]
    fn merged_is_not_the_same_as_closed() {
        assert!(matching_merge(&[pr(true)], "old").is_some());
        assert!(matching_merge(&[pr(false)], "old").is_none());
    }

    #[test]
    fn reused_branch_and_different_head_are_not_cleanup_evidence() {
        assert!(matching_merge(&[pr(true), pr(false)], "old").is_none());
        assert!(matching_merge(&[pr(true)], "edited").is_none());
        let mut fork = pr(true);
        fork.head_in_repo = false;
        assert!(matching_merge(&[fork], "old").is_none());
    }
}
