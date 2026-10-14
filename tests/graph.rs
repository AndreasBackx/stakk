//! Graph discovery against real jj, without a forge or network access.
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn jj(root: &Path, workspace: &str, args: &[&str]) -> String {
    let output = Command::new("jj")
        .current_dir(root.join(workspace))
        .env("JJ_CONFIG", root.join("jj.toml"))
        .args(["--config", "ui.paginate=never"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("local")).unwrap();
    fs::create_dir(root.join("remote")).unwrap();
    fs::write(
        root.join("jj.toml"),
        "[user]\nname = 'Test'\nemail = 'test@example.com'\n[revset-aliases]\n\"trunk()\" = \
         'main@origin'\n\"immutable_heads()\" = 'present(main@origin)'\n",
    )
    .unwrap();
    fs::write(root.join("stakk.toml"), "inherit = false\n").unwrap();
    jj(root, "remote", &["git", "init", "--no-colocate"]);
    jj(root, "local", &["git", "init", "--no-colocate"]);
    fs::write(root.join("local/base.txt"), "base\n").unwrap();
    jj(root, "local", &["describe", "-m", "base"]);
    jj(root, "local", &["bookmark", "create", "main"]);
    jj(
        root,
        "local",
        &[
            "git",
            "remote",
            "add",
            "origin",
            root.join("remote/.jj/repo/store/git").to_str().unwrap(),
        ],
    );
    jj(
        root,
        "local",
        &["git", "push", "--remote", "origin", "--bookmark", "main"],
    );
    dir
}

fn graph(root: &Path) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stakk"));
    for (name, _) in std::env::vars() {
        if name.starts_with("STAKK_") {
            command.env_remove(name);
        }
    }
    let output = command
        .current_dir(root.join("local"))
        .env("JJ_CONFIG", root.join("jj.toml"))
        .env("STAKK_CONFIG", root.join("stakk.toml"))
        .args([
            "graph",
            "--format=json-full",
            "--bookmarks-revset",
            "none()",
            "--heads-revset",
            "heads(trunk()..)",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn graph_snapshots_edits_and_preserves_diff_file_lists() {
    let dir = fixture();
    let root = dir.path();
    jj(root, "local", &["new", "trunk()", "-m", "working copy"]);
    fs::rename(root.join("local/base.txt"), root.join("local/renamed.txt")).unwrap();
    fs::write(root.join("local/unrecorded.rs"), "new file\n").unwrap();
    // No jj invocation between the edits and graph discovery.
    let graph = graph(root);
    let commits = graph["stacks"][0]["segments"][0]["commits"]
        .as_array()
        .unwrap();
    assert_eq!(commits.len(), 1);
    let files = commits[0]["files"].as_array().unwrap();
    assert!(files.iter().any(|file| file == "unrecorded.rs"));
    let expected = jj(
        root,
        "local",
        &["--ignore-working-copy", "diff", "-r", "@", "--name-only"],
    );
    assert_eq!(
        files,
        &expected.lines().map(Value::from).collect::<Vec<_>>()
    );
}

#[test]
fn graph_pages_independent_branches_without_dropping_or_repeating_commits() {
    let dir = fixture();
    let root = dir.path();
    jj(root, "local", &["new", "trunk()", "-m", "left"]);
    for _ in 1..105 {
        jj(root, "local", &["new", "-m", "left"]);
    }
    jj(root, "local", &["new", "trunk()", "-m", "right"]);
    for _ in 0..3 {
        jj(root, "local", &["new", "-m", "right"]);
    }
    let graph = graph(root);
    let stacks = graph["stacks"].as_array().unwrap();
    assert_eq!(stacks.len(), 2);
    let mut counts: Vec<_> = stacks
        .iter()
        .map(|stack| {
            stack["segments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|segment| segment["commits"].as_array().unwrap().len())
                .sum::<usize>()
        })
        .collect();
    counts.sort_unstable();
    assert_eq!(counts, vec![4, 105]);
}
