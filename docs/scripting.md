<!--- stakk-docs
summary: Driving stakk from a program: exit codes and a worked example.
--->

# Scripting stakk

Exit codes and a worked example.
The submission model and diagnostic codes are in `stakk docs agents`, the JSON schema in `stakk docs graph`,
and what a program may rely on across releases in `stakk docs stability`.

## Properties that matter to a program

- **`stacks[]` has no stable order** and a stack need not carry a bookmark.
  Select by bookmark name or by `committer_timestamp`, never by index.
- **`committer_timestamp` is offset-aware.**
  `2026-02-19T19:47:54+01:00` sorts after `2026-02-19T19:00:00Z` as a string while being earlier as an instant.
- **`short_change_id` is unique only right now.**
  Store and pass `change_id`; the short form can later fail as `stakk::selection::rev_unresolvable`.
- **The exit code carries the outcome.**
  A wrapper that discards it turns a stopped submission into a silent one.

## Exit codes

| Code | Meaning |
|------|---------|
| `0` | Success (`--help` and `--version` too) |
| `1` | stakk failed; the diagnostic with its `stakk::…` code is on stderr |
| `2` | Usage error — unknown flag, subcommand or enum value (clap's convention, not stakk's contract) |
| `130` | Interrupted (`Ctrl-C` in the TUI) |

`stakk submit` with no selection flags means the TUI; without a terminal that is `stakk::not_interactive`, exit `1`.
That is what an empty selection looks like when a shell substitution expands to nothing.

## Concurrent submission operations

Execution reports five numbered phases: preparation, publication/base updates, PR creation/title sync,
native-stack reconciliation, and body/stack-artifact updates.
The terminal spinner counts finished workflows, not requests merely started;
a batch push reports the number of bookmarks being published without pretending they finish individually.
When output is redirected, phase boundaries are printed as ordinary lines.
Permanent messages use real newlines, without padding to the terminal width, so resizing does not join them together.

Independent forge operations run concurrently, with at most eight in flight per phase.
Each phase waits for every operation to finish before reporting an error;
a failed submission can therefore have completed some of its writes.
Re-run the submission to converge on the requested state.
Distinct native stacks are dissolved concurrently,
but all required dissolutions finish before retargeting PRs or creating a replacement stack.
Local bookmark creation overlaps native-stack preparation; both finish before pushing,
including when creation fails and needs rollback.
Rollback deletes bookmarks known to be unpushed in one jj command,
falling back to individual deletion attempts if that command fails.

Stacks whose PRs are all new publish their bookmarks in one `jj git push` before PR creation.
Planning and execution each read local and recorded remote targets in one jj query.
Normal tracked bookmarks with equal targets are skipped, using the same recorded view as jj's no-op push decision;
this is not a fetch or a promise that nobody changed the remote independently.
Missing, untracked, or conflicted targets still go through push validation.
PR base changes retain trunk-to-tip push/base-update barriers.
Between barriers, existing branches can publish in dependency-safe groups: stakk reads all open PR branch targets,
including PRs outside the submission, and checks old/new head and base combinations against their merge-base diffs.
Branches publish together only when their intermediate diffs remain non-empty;
otherwise dependency ordering splits them into separate groups.
Before crossing a dependency, the forge must confirm the preceding group's PR head/base targets;
`stakk::submit::publication_unconfirmed` stops publication if the forge is lagging or state changed concurrently.
Already-published bookmarks are retained, so waiting and re-running is safe.
Missing or stale targets, ambiguous merge bases, failed safety lookups, and dependency cycles retain ordered pushes.
Safety checks use recorded commit targets;
concurrent external branch/PR changes still require re-running the submission.
If a batch push fails, its local bookmarks are retained because some remote branches may already have changed;
the diagnostic code is `stakk::submit::batch_push_failed`.
Missing PR creation and title updates run concurrently after branch publication and PR base updates,
so metadata writes do not delay the ordered push/base-update sequence.
Results retain trunk-to-tip stack order even when requests finish out of order;
native-stack reconciliation waits until all required PRs exist.

## Debugging jj parse errors

`stakk::jj::parse_error` includes the jj command that produced the unparseable output,
with shell-quoted arguments and the template stakk used.
Run that command in the same repository to inspect the raw output.
When reporting the error, include the diagnostic, `stakk --version`, `jj --version`, and the failing JSON entry.
Review the output before sharing it: it can contain private commit descriptions, names, and email addresses.

## A worked example

Submits the most recently modified stack, keeping its bookmarks and auto-naming an unbookmarked tip.
Python 3.11 or newer, for `datetime.fromisoformat` to accept jj's offsets.

```python
#!/usr/bin/env python3
"""Submit the most recently modified stack, without the TUI.

Usage: submit-stack.py [--dry-run]
"""

import json
import subprocess
import sys
from datetime import datetime


def graph_json() -> dict:
    """stakk graph is offline: jj only, never GitHub."""
    proc = subprocess.run(
        ["stakk", "graph", "--format=json"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        sys.exit(proc.returncode)
    return json.loads(proc.stdout)


def last_touched(stack: dict) -> datetime:
    """Parsed, not string-compared: the timestamps are offset-aware."""
    return max(
        datetime.fromisoformat(commit["committer_timestamp"])
        for segment in stack["segments"]
        for commit in segment["commits"]
    )


def latest_stack(stacks: list) -> dict:
    """Chosen by content: the order of stacks[] is not a contract."""
    if not stacks:
        sys.exit("no bookmark stacks in this repository")
    return max(stacks, key=last_touched)


def selection_flags(stack: dict) -> list:
    """One mark per segment: every PR boundary is named explicitly."""
    flags = []
    for segment in stack["segments"]:
        if segment["bookmarks"]:
            # One mark per segment, not per name: two marks on one
            # commit is stakk::selection::duplicate_mark.
            flags.append(f"--keep={segment['bookmarks'][0]['name']}")
            continue
        # The unbookmarked head, always last when present. Unmarked,
        # it is above the topmost boundary and not submitted.
        tip = segment["commits"][-1]
        if tip["is_immutable"]:
            print(
                f"tip {tip['short_change_id']} is immutable, skipping",
                file=sys.stderr,
            )
            continue
        # change_id, not short_change_id: the short form is unique
        # only against the repository as it stands right now.
        flags.append(f"--new-auto={tip['change_id']}")
    return flags


def describe(stack: dict) -> None:
    """The stack's bookmarks, trunk-first; what a push would do is
    `stakk submit --dry-run`'s answer, below."""
    for segment in stack["segments"]:
        for bookmark in segment["bookmarks"]:
            print(f"  {bookmark['name']}")


def submit(flags: list, dry_run: bool) -> None:
    """Run stakk submit, streaming output, and adopt its exit code."""
    argv = ["stakk", "submit", *flags]
    if dry_run:
        argv.append("--dry-run")
    # The child inherits stdout; flush so our lines land before its.
    sys.stdout.flush()
    proc = subprocess.run(argv)
    if proc.returncode != 0:
        sys.exit(proc.returncode)


def main() -> None:
    dry_run = "--dry-run" in sys.argv[1:]

    stack = latest_stack(graph_json()["stacks"])
    describe(stack)

    flags = selection_flags(stack)
    if not flags:
        # Bare `stakk submit` means the TUI, or exit 1 with no tty.
        sys.exit("no PR boundaries found; nothing to submit")

    submit(flags, dry_run=True)
    if not dry_run:
        submit(flags, dry_run=False)


if __name__ == "__main__":
    main()
```

## The same thing in shell

When every segment is already bookmarked and the repository has one stack:

```console
stakk submit $(stakk graph --format=json \
  | jq -r '.stacks[0].segments[]
           | select(.bookmarks | length > 0)
           | "--keep=\(.bookmarks[0].name)"')
```

This takes whichever stack is currently newest and silently leaves an unbookmarked tip unsubmitted —
the two shortcuts the Python version avoids.
