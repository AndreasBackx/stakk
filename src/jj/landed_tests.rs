use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use tokio::sync::Notify;

use super::*;

struct Runner {
    outputs: Mutex<VecDeque<Result<String, JjError>>>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl JjRunner for Runner {
    async fn run_jj(&self, args: &[&str]) -> Result<String, JjError> {
        self.calls
            .lock()
            .unwrap()
            .push(args.iter().map(|s| (*s).to_string()).collect());
        self.outputs
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected jj command")
    }
}

fn runner(outputs: Vec<Result<&str, JjError>>) -> Runner {
    Runner {
        outputs: Mutex::new(outputs.into_iter().map(|s| s.map(str::to_string)).collect()),
        calls: Mutex::new(Vec::new()),
    }
}

fn plan() -> LandedPlan {
    LandedPlan {
        local: vec!["local1".into(), "local2".into()],
        change_ids: vec!["change1".into(), "change2".into()],
        trunk: "trunk".into(),
        remaining_root: Some("remaining".into()),
        bookmark_removals: vec![],
        operation: "operation".into(),
    }
}

#[tokio::test]
async fn reconciliation_rebases_before_abandoning_explicit_commit_ids() {
    let jj = Jj::new(runner(vec![Ok("operation"), Ok(""), Ok(""), Ok("")]));
    jj.apply_landed(&plan()).await.unwrap();
    let calls = jj.runner.calls.lock().unwrap();
    assert_eq!(
        calls[1],
        ["rebase", "--source", "remaining", "--destination", "trunk"]
    );
    assert_eq!(calls[3], ["abandon", "local1", "local2"]);
}

#[tokio::test]
async fn changed_repository_is_not_mutated() {
    let jj = Jj::new(runner(vec![Ok("new-operation")]));
    assert!(
        jj.apply_landed(&plan())
            .await
            .unwrap_err()
            .to_string()
            .contains("repository changed")
    );
    assert_eq!(jj.runner.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn failed_rebase_retains_local_copies() {
    let jj = Jj::new(runner(vec![
        Ok("operation"),
        Err(JjError::CommandFailed {
            command: "rebase".into(),
            stderr: "failed".into(),
        }),
    ]));
    assert!(jj.apply_landed(&plan()).await.is_err());
    assert_eq!(jj.runner.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn conflicting_rebase_retains_local_copies() {
    let jj = Jj::new(runner(vec![Ok("operation"), Ok(""), Ok("\"conflict\"\n")]));
    assert!(
        jj.apply_landed(&plan())
            .await
            .unwrap_err()
            .to_string()
            .contains("rebase produced conflicts")
    );
    assert_eq!(jj.runner.calls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn already_reconciled_history_is_a_noop() {
    let jj = Jj::new(runner(vec![Ok("operation"), Ok("\"trunk\"\n"), Ok("")]));
    assert!(jj.plan_landed(&[]).await.unwrap().is_none());
    assert!(
        jj.runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|c| matches!(c[0].as_str(), "log" | "op"))
    );
}

struct ComparisonRunner {
    active: AtomicUsize,
    peak: AtomicUsize,
    calls: Mutex<Vec<Vec<String>>>,
    finished: Mutex<Vec<String>>,
    reverse_errors: bool,
    release_slow: Notify,
}

impl ComparisonRunner {
    fn new(reverse_errors: bool) -> Self {
        Self {
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            calls: Mutex::new(Vec::new()),
            finished: Mutex::new(Vec::new()),
            reverse_errors,
            release_slow: Notify::new(),
        }
    }
}

impl JjRunner for ComparisonRunner {
    async fn run_jj(&self, args: &[&str]) -> Result<String, JjError> {
        assert_eq!(&args[..4], ["--at-op", "operation", "interdiff", "--from"]);
        assert_eq!(args[5], "--to");
        assert_eq!(args[7], "--summary");
        self.calls
            .lock()
            .unwrap()
            .push(args.iter().map(|arg| (*arg).to_string()).collect());
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        let from = args[4];
        if self.reverse_errors && from == "error-slow" {
            self.release_slow.notified().await;
        } else {
            tokio::task::yield_now().await;
        }
        self.finished.lock().unwrap().push(from.to_string());
        self.active.fetch_sub(1, Ordering::SeqCst);
        if self.reverse_errors && from == "last" {
            self.release_slow.notify_one();
        }
        match from {
            "error-slow" | "error-fast" => Err(JjError::CommandFailed {
                command: "interdiff".into(),
                stderr: from.into(),
            }),
            "different" => Ok("M file\n".into()),
            _ => Ok(String::new()),
        }
    }
}

#[tokio::test]
async fn comparisons_are_bounded_parallel_and_read_only() {
    let jj = Jj::new(ComparisonRunner::new(false));
    let pairs = [
        ("a", "A"),
        ("b", "B"),
        ("different", "C"),
        ("d", "D"),
        ("e", "E"),
        ("f", "F"),
    ];
    let results = jj
        .identical_patches_with_limit("operation", &pairs, 2)
        .await;
    assert_eq!(jj.runner.peak.load(Ordering::SeqCst), 2);
    assert_eq!(jj.runner.active.load(Ordering::SeqCst), 0);
    assert_eq!(jj.runner.finished.lock().unwrap().len(), pairs.len());
    assert_eq!(
        results.into_iter().collect::<Result<Vec<_>, _>>().unwrap(),
        [true, true, false, true, true, true]
    );
}

#[tokio::test]
async fn comparison_errors_keep_input_order_and_drain_every_job() {
    let jj = Jj::new(ComparisonRunner::new(true));
    let pairs = [("error-slow", "A"), ("error-fast", "B"), ("last", "C")];
    let results = jj
        .identical_patches_with_limit("operation", &pairs, 2)
        .await;
    let finished = jj.runner.finished.lock().unwrap();
    assert_eq!(*finished, ["error-fast", "last", "error-slow"]);
    assert!(
        results[0]
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("error-slow")
    );
    assert!(
        results[1]
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("error-fast")
    );
    assert!(*results[2].as_ref().unwrap());
    assert_eq!(jj.runner.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn comparison_default_uses_available_parallelism_and_empty_batches_do_not_run_jj() {
    let jj = Jj::new(ComparisonRunner::new(false));
    assert!(jj.identical_patches("operation", &[]).await.is_empty());
    assert!(jj.runner.calls.lock().unwrap().is_empty());
    let pairs = [("same", "A"), ("different", "B")];
    let results = jj.identical_patches("operation", &pairs).await;
    let limit = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    assert_eq!(
        jj.runner.peak.load(Ordering::SeqCst),
        limit.min(pairs.len())
    );
    assert_eq!(
        results.into_iter().collect::<Result<Vec<_>, _>>().unwrap(),
        [true, false]
    );
}
