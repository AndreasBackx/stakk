//! Permanent submission output, separate from the transient spinner.

use std::io;
use std::io::Write;

use indicatif::ProgressBar;

pub(super) trait ProgressOutput {
    fn print_line(&self, message: impl AsRef<str>);
}

impl ProgressOutput for ProgressBar {
    fn print_line(&self, message: impl AsRef<str>) {
        let _ = print_line_to(self, &mut io::stderr(), message.as_ref());
    }
}

fn print_line_to(bar: &ProgressBar, writer: &mut impl Write, message: &str) -> io::Result<()> {
    bar.suspend(|| writeln!(writer, "{message}"))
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
}
