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
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("jj.toml"),
        "[user]\nname = 'Test'\nemail = 'test@example.com'\n[revset-aliases]\n\"trunk()\" = \
         'main'\n\"immutable_heads()\" = 'present(main)'\n",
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
    jj(dir.path(), &["rebase", "-r", &landed, "-d", &other]);
    jj(dir.path(), &["edit", &change]);
    if edited {
        fs::write(dir.path().join("feature"), "local-only edit\n").unwrap();
    }
    jj(dir.path(), &["new", "-m", "remaining"]);
    fs::write(dir.path().join("remaining"), "remaining\n").unwrap();
    jj(dir.path(), &["new"]);
    jj(dir.path(), &["bookmark", "create", "main", "-r", &landed]);
    jj(
        dir.path(),
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/example/test.git",
        ],
    );
    fs::write(dir.path().join("stakk.toml"), "inherit = false\n").unwrap();
    dir
}

fn submit(dir: &Path, dry_run: bool) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_stakk"));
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
            "@-",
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
