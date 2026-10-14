use std::collections::VecDeque;
use std::sync::Mutex;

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
