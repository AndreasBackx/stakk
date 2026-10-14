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
It only considers a contiguous prefix of the selected path already present in fetched trunk, with identical patches,
descriptions and author names/emails.
It does not fetch or use closed PRs as evidence of landing.
Squash merges that lose the change IDs are not supported.

When a prefix is found, `--dry-run` prints the reconciliation plan and stops;
the PR submission plan is not previewed until the history has been reconciled.
Without `--dry-run`, stakk rebases the surviving stack onto trunk,
abandons redundant local copies and rebuilds the graph before submitting only the surviving selected boundaries.
Descendants above the selected tip are rebased too, but are not submitted.

Reconciliation refuses differing patches or metadata, ambiguous landed versions,
immutable or merge commits in the affected local history, side branches, existing mutable conflicts,
landed local copies with bookmarks/tags/workspaces, and other workspaces on the affected stack.
It never overrides jj immutability or deletes remote branches.
Resolve references manually rather than treating them as permission to discard history.

Rebasing and abandoning are separate jj operations.
If the rebase fails or produces conflicts, no local landed copies are abandoned and nothing is published.
Inspect `jj op log` and resolve the conflicts or undo the rebase before retrying.
Do not modify the repository concurrently while reconciling.
Once reconciled, subsequent runs have no landed prefix to remove.

The option defaults to false.
Set `sync_landed = true` in `stakk.toml` or `STAKK_SYNC_LANDED=true` to enable it persistently;
`--sync-landed=false` disables it for one submission.
