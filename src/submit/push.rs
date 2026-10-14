//! Dependency-safe publication of existing branch groups.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;

use super::BookmarkPlan;
use super::SubmitError;
use super::collect_forge_results;
use super::progress::ProgressOutput;
use crate::forge::PrBranchState;
use crate::jj::Jj;
use crate::jj::runner::JjRunner;
use crate::jj::types::BookmarkPushState;

pub(super) async fn publish<R: JjRunner>(
    jj: &Jj<R>,
    names: &[&str],
    remote: &str,
    bar: &indicatif::ProgressBar,
    published_or_uncertain: &mut HashSet<String>,
) -> Result<(), SubmitError> {
    match names {
        [] => return Ok(()),
        [name] => {
            bar.set_message(format!("Pushing bookmark: {name}"));
            jj.push_bookmark(name, remote)
                .await
                .map_err(|source| SubmitError::PushFailed {
                    bookmark: (*name).to_string(),
                    source,
                })?;
        }
        _ => {
            bar.set_message(format!("Pushing {} bookmarks in one group...", names.len()));
            bar.print_line(format!(
                "  Publishing a group of {} bookmarks.",
                names.len()
            ));
            // A failed push can have published some refs. Retain the entire
            // attempted group rather than deleting uncertain local names.
            published_or_uncertain.extend(names.iter().map(|name| (*name).to_string()));
            jj.push_bookmarks(names, remote).await.map_err(|source| {
                SubmitError::BatchPushFailed {
                    bookmarks: names.iter().map(|name| (*name).to_string()).collect(),
                    source,
                }
            })?;
        }
    }
    published_or_uncertain.extend(names.iter().map(|name| (*name).to_string()));
    bar.inc(names.len() as u64);
    Ok(())
}

/// A PR can observe either side of each branch update, even in a single
/// push. Check all four head/base combinations, not just the final diff.
pub(super) async fn safe_waves<R: JjRunner>(
    jj: &Jj<R>,
    bookmarks: &[BookmarkPlan],
    states: &HashMap<String, BookmarkPushState>,
    prs: &[PrBranchState],
) -> Option<Vec<Vec<usize>>> {
    let changed: Vec<usize> = bookmarks
        .iter()
        .enumerate()
        .filter_map(|(i, bp)| bp.needs_push.then_some(i))
        .collect();
    let by_name: HashMap<&str, usize> = changed
        .iter()
        .map(|&i| (bookmarks[i].bookmark_name.as_str(), i))
        .collect();
    for &i in &changed {
        let bp = &bookmarks[i];
        let state = states.get(&bp.bookmark_name)?;
        if !state.tracked || state.local_target.is_none() || state.remote_target.is_none() {
            return None;
        }
        if let Some(existing) = &bp.existing_pr {
            let pr = prs.iter().find(|pr| pr.number == existing.number)?;
            if !pr.head_in_repo || pr.head != bp.bookmark_name || pr.base != bp.base {
                return None;
            }
        }
    }

    let mut transitions = Vec::new();
    let mut pairs = BTreeSet::new();
    for pr in prs {
        let head_node = pr
            .head_in_repo
            .then(|| by_name.get(pr.head.as_str()).copied())
            .flatten();
        let base_node = by_name.get(pr.base.as_str()).copied();
        if head_node.is_none() && base_node.is_none() {
            continue;
        }
        let new_head = if head_node.is_some() {
            let state = states.get(&pr.head)?;
            if state.remote_target.as_deref() != Some(&pr.head_commit) {
                return None;
            }
            state.local_target.as_deref()?
        } else {
            &pr.head_commit
        };
        let new_base = if base_node.is_some() {
            let state = states.get(&pr.base)?;
            if state.remote_target.as_deref() != Some(&pr.base_commit) {
                return None;
            }
            state.local_target.as_deref()?
        } else {
            &pr.base_commit
        };
        let matrix = [
            (pr.base_commit.clone(), pr.head_commit.clone()),
            (new_base.to_string(), new_head.to_string()),
            (new_base.to_string(), pr.head_commit.clone()),
            (pr.base_commit.clone(), new_head.to_string()),
        ];
        pairs.extend(matrix.iter().cloned());
        transitions.push((head_node, base_node, matrix));
    }
    let pairs: Vec<_> = pairs.into_iter().collect();
    let results = collect_forge_results(
        pairs
            .iter()
            .map(|(base, head)| jj.has_nonempty_pr_diff(base, head)),
    )
    .await;
    let nonempty: HashMap<_, _> = pairs
        .into_iter()
        .zip(results.into_iter().collect::<Result<Vec<_>, _>>().ok()?)
        .collect();
    let mut edges = BTreeSet::new();
    for (head, base, matrix) in transitions {
        if !nonempty[&matrix[0]] || !nonempty[&matrix[1]] {
            return None;
        }
        if !nonempty[&matrix[2]] {
            // Publishing the base first would empty the old head's diff.
            edges.insert((head?, base?));
        }
        if !nonempty[&matrix[3]] {
            // Publishing the head first would empty its diff against the old
            // base.
            edges.insert((base?, head?));
        }
    }
    let mut pending = changed;
    let mut waves = Vec::new();
    while !pending.is_empty() {
        let ready: Vec<_> = pending
            .iter()
            .copied()
            .filter(|node| {
                !edges
                    .iter()
                    .any(|(before, after)| after == node && pending.contains(before))
            })
            .collect();
        if ready.is_empty() {
            return None; // Cyclic dependencies retain the original ordered path.
        }
        pending.retain(|node| !ready.contains(node));
        waves.push(ready);
    }
    Some(waves)
}

/// Observe PR metadata before crossing a dependency, not just Git ref writes.
pub(super) fn publication_observed(
    names: &[&str],
    expected: &[PrBranchState],
    observed: &[PrBranchState],
) -> bool {
    expected
        .iter()
        .filter(|pr| {
            (pr.head_in_repo && names.contains(&pr.head.as_str()))
                || names.contains(&pr.base.as_str())
        })
        .all(|pr| {
            observed.iter().any(|actual| {
                actual.number == pr.number
                    && actual.head == pr.head
                    && actual.head_in_repo == pr.head_in_repo
                    && actual.head_commit == pr.head_commit
                    && actual.base == pr.base
                    && actual.base_commit == pr.base_commit
            })
        })
}

/// Advance the model only after a successful publication.
pub(super) fn record_publication(
    names: &[&str],
    states: &mut HashMap<String, BookmarkPushState>,
    prs: &mut [PrBranchState],
) {
    for name in names {
        if let Some(state) = states.get_mut(*name) {
            state.remote_target.clone_from(&state.local_target);
            if let Some(target) = &state.local_target {
                for pr in &mut *prs {
                    if pr.head_in_repo && pr.head == *name {
                        pr.head_commit.clone_from(target);
                    }
                    if pr.base == *name {
                        pr.base_commit.clone_from(target);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::PullRequest;
    use crate::jj::JjError;

    struct DiffRunner {
        empty: BTreeSet<(String, String)>,
        fail: bool,
    }

    impl JjRunner for DiffRunner {
        fn run_jj(&self, args: &[&str]) -> impl Future<Output = Result<String, JjError>> {
            assert_eq!(&args[..3], ["--ignore-working-copy", "diff", "--from"]);
            if self.fail {
                return std::future::ready(Err(JjError::NotFound(std::io::Error::other(
                    "missing commit",
                ))));
            }
            let base_json = args[3]
                .strip_prefix("heads(::")
                .unwrap()
                .split(" & ::")
                .next()
                .unwrap();
            let base: String = serde_json::from_str(base_json).unwrap();
            std::future::ready(Ok(if self.empty.contains(&(base, args[5].to_string())) {
                String::new()
            } else {
                "file\n".into()
            }))
        }
    }

    fn fixture() -> (
        Vec<BookmarkPlan>,
        HashMap<String, BookmarkPushState>,
        Vec<PrBranchState>,
    ) {
        let bookmarks = ["a", "b"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| BookmarkPlan {
                bookmark_name: name.into(),
                base: if i == 0 { "main".into() } else { "a".into() },
                title: name.into(),
                body: None,
                existing_pr: Some(PullRequest {
                    number: i as u64 + 1,
                    html_url: name.into(),
                    title: name.into(),
                    base_ref: if i == 0 { "main".into() } else { "a".into() },
                    body: None,
                }),
                needs_push: true,
                needs_create: false,
                needs_base_update: false,
                needs_title_sync: false,
                needs_body_sync: false,
            })
            .collect();
        let states = ["a", "b"]
            .into_iter()
            .map(|name| {
                (
                    name.into(),
                    BookmarkPushState {
                        local_target: Some(format!("{name}_new")),
                        remote_target: Some(format!("{name}_old")),
                        tracked: true,
                    },
                )
            })
            .collect();
        let prs = vec![
            PrBranchState {
                number: 1,
                head: "a".into(),
                head_commit: "a_old".into(),
                head_in_repo: true,
                base: "main".into(),
                base_commit: "main".into(),
            },
            PrBranchState {
                number: 2,
                head: "b".into(),
                head_commit: "b_old".into(),
                head_in_repo: true,
                base: "a".into(),
                base_commit: "a_old".into(),
            },
        ];
        (bookmarks, states, prs)
    }

    #[tokio::test]
    async fn batches_only_when_both_mixed_head_base_states_are_nonempty() {
        let (bookmarks, states, prs) = fixture();
        for (empty, expected) in [
            (vec![], Some(vec![vec![0, 1]])),
            (vec![("a_new", "b_old")], Some(vec![vec![1], vec![0]])),
            (vec![("a_old", "b_new")], Some(vec![vec![0], vec![1]])),
            (vec![("a_new", "b_old"), ("a_old", "b_new")], None),
            (vec![("a_new", "b_new")], None),
            (vec![("a_old", "b_old")], None),
        ] {
            let jj = Jj::new(DiffRunner {
                empty: empty
                    .into_iter()
                    .map(|(b, h)| (b.into(), h.into()))
                    .collect(),
                fail: false,
            });
            assert_eq!(safe_waves(&jj, &bookmarks, &states, &prs).await, expected);
        }
    }

    #[tokio::test]
    async fn protects_prs_outside_the_submission_including_fork_heads() {
        let (bookmarks, states, mut prs) = fixture();
        prs.push(PrBranchState {
            number: 99,
            head: "outside".into(),
            head_commit: "outside_old".into(),
            head_in_repo: false,
            base: "a".into(),
            base_commit: "a_old".into(),
        });
        let jj = Jj::new(DiffRunner {
            empty: [("a_new".into(), "outside_old".into())].into(),
            fail: false,
        });
        assert!(safe_waves(&jj, &bookmarks, &states, &prs).await.is_none());
    }

    #[tokio::test]
    async fn stale_missing_untracked_or_unknown_data_falls_back_to_serial() {
        let (bookmarks, states, prs) = fixture();
        let jj = Jj::new(DiffRunner {
            empty: BTreeSet::new(),
            fail: false,
        });
        assert!(safe_waves(&jj, &bookmarks, &states, &[]).await.is_none());
        let mut stale = prs.clone();
        stale[0].head_commit = "changed-on-server".into();
        assert!(safe_waves(&jj, &bookmarks, &states, &stale).await.is_none());
        let mut untracked = states.clone();
        untracked.get_mut("a").unwrap().tracked = false;
        assert!(
            safe_waves(&jj, &bookmarks, &untracked, &prs)
                .await
                .is_none()
        );
        let mut missing = states.clone();
        missing.get_mut("a").unwrap().local_target = None;
        assert!(safe_waves(&jj, &bookmarks, &missing, &prs).await.is_none());
        let jj = Jj::new(DiffRunner {
            empty: BTreeSet::new(),
            fail: true,
        });
        assert!(safe_waves(&jj, &bookmarks, &states, &prs).await.is_none());
    }

    #[test]
    fn successful_publication_advances_head_and_base_snapshots() {
        let (_, mut states, mut prs) = fixture();
        record_publication(&["b", "a"], &mut states, &mut prs);
        assert_eq!(states["a"].remote_target.as_deref(), Some("a_new"));
        assert_eq!(prs[0].head_commit, "a_new");
        assert_eq!(prs[1].head_commit, "b_new");
        assert_eq!(prs[1].base_commit, "a_new");
    }
}
