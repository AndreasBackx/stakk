<!--- stakk-docs
summary: Reconciling local changes already landed in trunk.
--->

# Reconciling landed changes

Rebase merges can preserve jj change IDs while changing commit IDs.
After fetching, jj can therefore show both a landed version in `trunk()` and a divergent local version.
Opt in to conservative reconciliation when submitting:

```console
jj git fetch
stakk submit --sync-landed --new @- --dry-run
stakk submit --sync-landed --new @-
```

Use your normal selection flags, or omit them for the TUI.
Reconciliation runs after selection and before PR planning.
For a contiguous local prefix already present in fetched trunk, patches,
descriptions and author names/emails must match.
It does not fetch.
Squash merges that lose the change IDs are not supported.

## Rewritten remote stacks

When a forge rebases open PR branches with new change IDs,
fetch can move their tracked bookmarks while leaving your workspace on the original chain.
Select the **published, bookmarked stack** to reconcile that original workspace too.
Stakk searches the last 100 jj operations for pre-fetch tracked targets,
maps each original remaining commit to its current local and tracked remote bookmark,
and verifies every patch against the selected published chain.
Titles alone are never used to match commits.
Patch comparisons run concurrently against the fixed planning operation, without snapshotting the working copy.
The concurrency limit is the number of available logical CPUs reported by Rust's `std::thread::available_parallelism()`,
falling back to one when detection fails.
Comparison results are checked in stack order; forge traffic and mutations keep their existing ordering.
Missing history, unmapped commits, local-only committed edits or different patches prevent cleanup.

The current workspace's working-copy commit is rebased onto the published tip, preserving its edits and description;
the proven obsolete original chain is then abandoned.
Other workspaces are never moved.
If the original stack is selected instead, only its landed prefix is reconciled;
stakk does not silently replace your requested new PR boundaries with published ones.

## Deleted remote branches and local bookmarks

A bookmark on an obsolete local copy may be forgotten only when:

- Pre-fetch history proves its exact target was tracked on the selected remote.
- That remote's fetched bookmark is absent and the live forge confirms the branch is deleted.
- Exactly one same-repository PR matches that branch and head commit, and it is merged, not merely closed.
- The PR's merge commit is an ancestor of fetched trunk.
- The bookmark target passes the independent patch checks for obsolete history.

Stakk queries all PR states and preserves ambiguous/reused branch names, fork PRs, unknown PRs,
closed-unmerged PRs and locally modified targets.
Bookmarks referenced on other remotes, tags and other workspaces remain protected.
An API failure stops reconciliation rather than granting permission to delete.
`jj bookmark forget` removes approved local bookmarks without deleting remote branches.

When a prefix is found, `--dry-run` prints the reconciliation plan and stops;
the PR submission plan is not previewed until the history has been reconciled.
The preview lists bookmark removals and distinguishes landed-prefix cleanup from original-workspace reconciliation.
It may read forge PR/branch endpoints, but does not mutate local or remote state.
Without `--dry-run`, stakk rebases the surviving stack onto trunk,
abandons redundant local copies and rebuilds the graph before submitting only the surviving selected boundaries.
Descendants above the selected tip are rebased too, but are not submitted.

Reconciliation refuses differing patches or metadata, ambiguous landed versions,
immutable or merge commits in the affected local history, side branches, existing mutable conflicts,
landed local copies with unapproved bookmarks/tags/workspaces, and other workspaces on the affected stack.
It never overrides jj immutability or deletes remote branches.
Resolve protected references manually rather than treating them as permission to discard history.

Rebasing and abandoning are separate jj operations.
If the rebase fails or produces conflicts, no local landed copies are abandoned and nothing is published.
Inspect `jj op log` and resolve the conflicts or undo the rebase before retrying.
Do not modify the repository concurrently while reconciling.
Once reconciled, subsequent runs have no landed prefix to remove.

The option defaults to false.
Set `sync_landed = true` in `stakk.toml` or `STAKK_SYNC_LANDED=true` to enable it persistently;
`--sync-landed=false` disables it for one submission.
