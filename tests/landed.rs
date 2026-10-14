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

struct LifecycleApi {
    address: std::net::SocketAddr,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LifecycleApi {
    fn start(dir: &Path, old: &str, merged: bool, branch_exists: bool, reused: bool) -> Self {
        use std::io::Read;
        use std::io::Write;
        let main = jj(dir, &["log", "--no-graph", "-r", "main", "-T", "commit_id"]);
        let head = jj(
            dir,
            &["log", "--no-graph", "-r", "remaining", "-T", "commit_id"],
        );
        let old_pr = serde_json::json!({"number":1,"state":"closed","merged":merged,"merge_commit_sha":main,"head":{"ref":"landed-local","sha":old,"repo_id":1},"base":{"ref":"main","sha":main,"repo_id":1}});
        let open_pr = serde_json::json!({"number":2,"html_url":"http://example.test/pull/2","title":"remaining","body":null,"state":"open","merged":false,"merge_commit_sha":null,"head":{"ref":"remaining","sha":head,"repo_id":1},"base":{"ref":"main","sha":main,"repo_id":1}});
        let mut history = vec![old_pr.clone(), open_pr.clone()];
        if reused {
            history.push(old_pr);
        }
        let all = serde_json::to_string(&history).unwrap();
        let open = serde_json::to_string(&vec![open_pr]).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = stop.clone();
        let thread = std::thread::spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                            .unwrap();
                        let mut bytes = [0; 8192];
                        let count = stream.read(&mut bytes).unwrap();
                        let request = String::from_utf8_lossy(&bytes[..count]);
                        let route = request.split_whitespace().nth(1).unwrap_or("");
                        let (status, body) = if route.contains("/pulls?state=all") {
                            (200, all.as_str())
                        } else if route.contains("/pulls?state=open") {
                            (200, open.as_str())
                        } else if route.contains("/branches/") {
                            (if branch_exists { 200 } else { 404 }, "{}")
                        } else {
                            (500, "{}")
                        };
                        write!(
                            stream,
                            "HTTP/1.1 {status} Response\r\nContent-Type: \
                             application/json\r\nContent-Length: {}\r\nConnection: \
                             close\r\n\r\n{body}",
                            body.len()
                        )
                        .unwrap();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        Self {
            address,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for LifecycleApi {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn lifecycle_submit(dir: &Path, api: &LifecycleApi, dry_run: bool) -> std::process::Output {
    jj(
        dir,
        &[
            "git",
            "remote",
            "set-url",
            "origin",
            &format!("http://{}/example/test.git", api.address),
        ],
    );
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
        .env("FORGEJO_TOKEN", "test-token")
        .args([
            "--forge",
            "forgejo",
            "submit",
            "--sync-landed",
            "--keep",
            "remaining",
            "--stack-placement",
            "ignore",
        ]);
    if dry_run {
        cmd.arg("--dry-run");
    }
    cmd.output().unwrap()
}

#[test]
fn merged_deleted_bookmark_and_original_stack_are_retired_locally() {
    let (dir, _remote, old) = rewritten_fixture();
    jj(
        dir.path(),
        &["bookmark", "create", "landed-local", "-r", &old],
    );
    fs::write(dir.path().join("wip"), "keep working-copy edits\n").unwrap();
    let api = LifecycleApi::start(dir.path(), &old, true, false, false);
    let preview = lifecycle_submit(dir.path(), &api, true);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(
        String::from_utf8_lossy(&preview.stdout).contains("Forget local bookmark landed-local")
    );
    let output = lifecycle_submit(dir.path(), &api, false);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(jj(dir.path(), &["bookmark", "list", "landed-local"]).is_empty());
    assert!(
        jj(
            dir.path(),
            &["log", "-r", "divergent()", "--no-graph", "-T", "commit_id"]
        )
        .is_empty()
    );
    assert_eq!(
        jj(
            dir.path(),
            &["log", "-r", "@-", "--no-graph", "-T", "commit_id"]
        ),
        jj(
            dir.path(),
            &["log", "-r", "remaining", "--no-graph", "-T", "commit_id"]
        )
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("wip")).unwrap(),
        "keep working-copy edits\n"
    );
    let again = lifecycle_submit(dir.path(), &api, true);
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    assert!(String::from_utf8_lossy(&again.stdout).contains("No landed prefix"));
}

#[test]
fn closed_unmerged_reused_or_live_branches_keep_local_bookmarks() {
    for (merged, live, reused) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let (dir, _remote, old) = rewritten_fixture();
        jj(
            dir.path(),
            &["bookmark", "create", "landed-local", "-r", &old],
        );
        let api = LifecycleApi::start(dir.path(), &old, merged, live, reused);
        // Configure the URL before recording the operation to test no mutation.
        jj(
            dir.path(),
            &[
                "git",
                "remote",
                "set-url",
                "origin",
                &format!("http://{}/example/test.git", api.address),
            ],
        );
        let before = jj(
            dir.path(),
            &["op", "log", "--no-graph", "--limit", "1", "-T", "id"],
        );
        let output = lifecycle_submit(dir.path(), &api, true);
        assert!(!output.status.success());
        assert_eq!(
            before,
            jj(
                dir.path(),
                &["op", "log", "--no-graph", "--limit", "1", "-T", "id"]
            )
        );
        assert!(!jj(dir.path(), &["bookmark", "list", "landed-local"]).is_empty());
    }
}
