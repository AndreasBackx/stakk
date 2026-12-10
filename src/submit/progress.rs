//! Permanent submission output, separate from the transient spinner.

use std::future::Future;
use std::io;
use std::io::Write;

use indicatif::ProgressBar;
use indicatif::ProgressStyle;

pub(super) trait ProgressOutput {
    fn print_line(&self, message: impl AsRef<str>);
    fn phase(&self, number: u8, message: &str, total: Option<usize>);
    fn phase_done(&self);
}

impl ProgressOutput for ProgressBar {
    fn print_line(&self, message: impl AsRef<str>) {
        let _ = print_line_to(self, &mut io::stderr(), message.as_ref());
    }

    fn phase(&self, number: u8, message: &str, total: Option<usize>) {
        self.set_prefix(format!("[{number}/5]"));
        self.set_position(0);
        self.set_length(total.unwrap_or(0) as u64);
        let template = if total.is_some() {
            "{spinner} {prefix} {msg} {pos}/{len} finished"
        } else {
            "{spinner} {prefix} {msg}"
        };
        self.set_style(ProgressStyle::with_template(template).expect("static progress template"));
        self.set_message(message.to_string());
        self.print_line(format!("[{number}/5] {message}"));
    }

    fn phase_done(&self) {
        if self.is_hidden() {
            let total = self.length().unwrap_or(0);
            if total > 0 {
                self.print_line(format!(
                    "{} Finished ({}/{total})",
                    self.prefix(),
                    self.position()
                ));
            } else {
                self.print_line(format!("{} Finished", self.prefix()));
            }
        }
    }
}

fn print_line_to(bar: &ProgressBar, writer: &mut impl Write, message: &str) -> io::Result<()> {
    bar.suspend(|| writeln!(writer, "{message}"))
}

/// Count a request/workflow only once it has returned, including failures.
pub(super) async fn completed<F: Future>(bar: &ProgressBar, future: F) -> F::Output {
    let result = future.await;
    bar.inc(1);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_output_has_real_newlines_without_terminal_padding() {
        let bar = ProgressBar::hidden();
        let mut output = Vec::new();
        print_line_to(
            &bar,
            &mut output,
            "  Existing PR #12: https://example.com/pull/12",
        )
        .unwrap();
        print_line_to(&bar, &mut output, "  Submitted 2 bookmarks.").unwrap();
        assert_eq!(
            output,
            b"  Existing PR #12: https://example.com/pull/12\n  Submitted 2 bookmarks.\n"
        );
    }

    #[tokio::test]
    async fn progress_counts_finished_requests_including_errors() {
        let bar = ProgressBar::hidden();
        let future = completed(&bar, async { Err::<(), _>("failed") });
        assert_eq!(bar.position(), 0);
        assert_eq!(future.await, Err("failed"));
        assert_eq!(bar.position(), 1);
    }
}
