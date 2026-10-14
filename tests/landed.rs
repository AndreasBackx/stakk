//! Regression coverage for a fetched, rebased copy of a landed change.
use std::fs;
use std::path::Path;
use std::process::Command;

fn jj(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("jj")
        .current_dir(dir)
        .env("JJ_CONFIG", dir.join("jj.toml"))
        .args(["--config", "ui.paginate=never"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn fixture(edited: bool) -> tempfile::TempDir {
    fixture_count(edited, 1)
}

fn fixture_count(edited: bool, count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("jj.toml"),
        "[user]\nname = 'Test'\nemail = 'test@example.com'\n[revset-aliases]\n\"trunk()\" = \
         'main'\n\"immutable_heads()\" = 'present(main)'\n[git]\nabandon-unreachable-commits = \
         false\n",
    )
    .unwrap();
    jj(dir.path(), &["git", "init"]);
    jj(dir.path(), &["describe", "-m", "base"]);
    let base = jj(
        dir.path(),
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    jj(dir.path(), &["new", "-m", "landed"]);
    fs::write(dir.path().join("feature"), "landed\n").unwrap();
    let root = jj(
        dir.path(),
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    for index in 1..count {
        jj(dir.path(), &["new", "-m", &format!("landed {index}")]);
        fs::write(dir.path().join(format!("feature-{index}")), "landed\n").unwrap();
    }
    let landed = jj(
        dir.path(),
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    let change = jj(
        dir.path(),
        &["log", "--no-graph", "-r", "@", "-T", "change_id"],
    );
    jj(dir.path(), &["new", &base, "-m", "different base"]);
    fs::write(dir.path().join("unrelated"), "base difference\n").unwrap();
    let other = jj(
        dir.path(),
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    jj(dir.path(), &["rebase", "--source", &root, "-d", &other]);
    let merged = jj(
        dir.path(),
        &["log", "--no-graph", "-r", &change, "-T", "commit_id"],
    );
    jj(dir.path(), &["edit", &landed]);
    if edited {
        fs::write(dir.path().join("feature"), "local-only edit\n").unwrap();
    }
    jj(dir.path(), &["new", "-m", "remaining"]);
    fs::write(dir.path().join("remaining"), "remaining\n").unwrap();
    jj(dir.path(), &["new"]);
    jj(dir.path(), &["bookmark", "create", "main", "-r", &merged]);
    let remote = tempfile::tempdir().unwrap();
    jj(remote.path(), &["git", "init", "--no-colocate"]);
    jj(
        dir.path(),
        &[
            "git",
            "remote",
            "add",
            "origin",
            remote.path().join(".jj/repo/store/git").to_str().unwrap(),
        ],
    );
    jj(
        dir.path(),
        &["git", "push", "--remote", "origin", "--bookmark", "main"],
    );
    jj(
        dir.path(),
        &[
            "git",
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/test.git",
        ],
    );
    fs::write(dir.path().join("stakk.toml"), "inherit = false\n").unwrap();
    dir
}

fn submit(dir: &Path, dry_run: bool) -> std::process::Output {
    submit_at(dir, dry_run, "@-")
}

fn submit_at(dir: &Path, dry_run: bool, revision: &str) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_stakk"));
    for (name, _) in std::env::vars() {
        if name.starts_with("STAKK_")
            || name.starts_with("GH_")
            || name.starts_with("GITHUB_")
            || name == "FORGEJO_TOKEN"
        {
            cmd.env_remove(name);
        }
    }
    cmd.current_dir(dir)
        .env("JJ_CONFIG", dir.join("jj.toml"))
        .env("STAKK_CONFIG", dir.join("stakk.toml"))
        .env("GH_TOKEN", "test-token")
        .args([
            "--forge",
            "github",
            "submit",
            "--sync-landed",
            "--new",
            revision,
        ]);
    if dry_run {
        cmd.arg("--dry-run");
    }
    cmd.output().unwrap()
}

#[test]
fn landed_prefix_dry_run_is_mutation_free() {
    let dir = fixture(false);
    let before = jj(
        dir.path(),
        &["op", "log", "--no-graph", "--limit", "1", "-T", "id"],
    );
    let output = submit(dir.path(), true);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 change(s) already landed"));
    assert_eq!(
        before,
        jj(
            dir.path(),
            &["op", "log", "--no-graph", "--limit", "1", "-T", "id"]
        )
    );
}

#[test]
fn landed_prefix_preserves_local_only_edits() {
    let dir = fixture(true);
    let output = submit(dir.path(), true);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("different patch"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(jj(dir.path(), &["file", "show", "-r", "@-", "feature"]).contains("local-only edit"));
}

#[test]
fn reconciliation_keeps_trunk_and_rebases_unselected_descendants() {
    let dir = fixture(false);
    jj(dir.path(), &["bookmark", "create", "remaining", "-r", "@-"]);
    let trunk = jj(
        dir.path(),
        &["log", "--no-graph", "-r", "main", "-T", "commit_id"],
    );
    let output = submit_at(dir.path(), false, "@--");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("All selected changes already landed")
    );
    assert_eq!(
        trunk,
        jj(
            dir.path(),
            &["log", "--no-graph", "-r", "main", "-T", "commit_id"]
        )
    );
    assert!(
        jj(
            dir.path(),
            &["log", "--no-graph", "-r", "divergent()", "-T", "commit_id"]
        )
        .is_empty()
    );
    assert_eq!(
        jj(
            dir.path(),
            &["log", "--no-graph", "-r", "remaining-", "-T", "commit_id"]
        ),
        trunk
    );
    assert_eq!(
        jj(
            dir.path(),
            &["file", "show", "-r", "remaining", "remaining"]
        ),
        "remaining"
    );
    assert_eq!(
        jj(
            dir.path(),
            &["file", "show", "-r", "remaining", "unrelated"]
        ),
        "base difference"
    );
}

#[test]
fn reconciliation_refuses_referenced_local_copies() {
    let dir = fixture(false);
    jj(
        dir.path(),
        &["bookmark", "create", "keep-local", "-r", "@--"],
    );
    let output = submit(dir.path(), true);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("still have bookmarks"));
}

#[test]
fn reconciliation_refuses_other_branches() {
    let dir = fixture(false);
    jj(dir.path(), &["bookmark", "create", "remaining", "-r", "@-"]);
    jj(dir.path(), &["new", "@--", "-m", "another branch"]);
    fs::write(dir.path().join("sibling"), "sibling\n").unwrap();
    jj(dir.path(), &["bookmark", "create", "sibling"]);
    let output = submit_at(dir.path(), true, "remaining");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("another branch"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn reconciliation_handles_sixteen_landed_changes() {
    let dir = fixture_count(false, 16);
    let output = submit_at(dir.path(), false, "@--");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("16 change(s) already landed"));
    assert!(
        jj(
            dir.path(),
            &["log", "--no-graph", "-r", "divergent()", "-T", "commit_id"]
        )
        .is_empty()
    );
    assert_eq!(
        jj(dir.path(), &["file", "show", "-r", "@-", "remaining"]),
        "remaining"
    );
}

#[test]
fn reconciliation_refuses_other_workspaces() {
    let dir = fixture(false);
    let workspace = tempfile::tempdir().unwrap();
    jj(
        dir.path(),
        &[
            "workspace",
            "add",
            "--name",
            "another",
            "-r",
            "@",
            workspace.path().to_str().unwrap(),
        ],
    );
    let output = submit(dir.path(), true);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("another workspace"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn rewritten_fixture() -> (tempfile::TempDir, tempfile::TempDir, String) {
    let dir = fixture(false);
    let remote = tempfile::tempdir().unwrap();
    fs::write(
        remote.path().join("jj.toml"),
        fs::read(dir.path().join("jj.toml")).unwrap(),
    )
    .unwrap();
    jj(remote.path(), &["git", "init", "--no-colocate"]);
    jj(dir.path(), &["git", "remote", "remove", "origin"]);
    jj(
        dir.path(),
        &[
            "git",
            "remote",
            "add",
            "origin",
            remote.path().join(".jj/repo/store/git").to_str().unwrap(),
        ],
    );
    let old = jj(
        dir.path(),
        &["log", "-r", "@--", "--no-graph", "-T", "commit_id"],
    );
    jj(
        dir.path(),
        &["bookmark", "create", "landed-local", "-r", &old],
    );
    jj(dir.path(), &["bookmark", "create", "remaining", "-r", "@-"]);
    jj(
        dir.path(),
        &[
            "git",
            "push",
            "--remote",
            "origin",
            "--bookmark",
            "main",
            "--bookmark",
            "landed-local",
            "--bookmark",
            "remaining",
        ],
    );
    jj(remote.path(), &["git", "import"]);
    jj(remote.path(), &["new", "main", "-m", "remaining"]);
    fs::write(remote.path().join("remaining"), "remaining\n").unwrap();
    jj(
        remote.path(),
        &[
            "bookmark",
            "set",
            "remaining",
            "--allow-backwards",
            "-r",
            "@",
        ],
    );
    jj(remote.path(), &["bookmark", "delete", "landed-local"]);
    jj(remote.path(), &["git", "export"]);
    jj(dir.path(), &["git", "fetch", "--remote", "origin"]);
    jj(
        dir.path(),
        &[
            "git",
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/test.git",
        ],
    );
    (dir, remote, old)
}

#[test]
fn rewritten_bookmarks_reconcile_the_original_workspace() {
    let (dir, _remote, _old) = rewritten_fixture();
    let before = jj(
        dir.path(),
        &["op", "log", "--no-graph", "--limit", "1", "-T", "id"],
    );
    let output = submit_at(dir.path(), true, "remaining");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("original workspace stack"));
    assert_eq!(
        before,
        jj(
            dir.path(),
            &["op", "log", "--no-graph", "--limit", "1", "-T", "id"]
        )
    );
}

#[test]
fn rewritten_bookmarks_do_not_discard_local_only_edits() {
    let (dir, _remote, _old) = rewritten_fixture();
    jj(dir.path(), &["edit", "@-"]);
    fs::write(dir.path().join("remaining"), "local-only edit\n").unwrap();
    jj(dir.path(), &["new"]);
    let output = submit_at(dir.path(), true, "remaining");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("local-only"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        jj(dir.path(), &["file", "show", "-r", "@-", "remaining"]),
        "local-only edit"
    );
}
