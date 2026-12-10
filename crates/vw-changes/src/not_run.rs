//! A test that needs a platform this machine is not says so where the gates read it.
//!
//! A passing test hides everything it prints through `println!`/`eprintln!`: libtest captures those, and the public
//! gate runs `cargo test` without output flags, so a test that returned early read as a plain `ok` and nothing
//! counted the missing coverage. `report` writes straight to stderr, which libtest does not capture, in the exact
//! shape the gate script tallies (`capture_rust_not_run`): a line `NOT RUN: <test>: <reason> (not a
//! pass)`. A skip is missing platform coverage, never a pass; the run that has the platform is the one that counts.

use std::io::Write;

/// The line a skipped test prints. One line, so the gate's line match keeps it whole.
pub(crate) fn line(test: &str, reason: &str) -> String {
    assert!(
        !test.contains('\n') && !reason.contains('\n'),
        "a NOT RUN line is one line: {test}: {reason}"
    );
    format!("NOT RUN: {test}: {reason} (not a pass)\n")
}

/// Prints the skip on stderr outside the harness's output capture.
pub(crate) fn report(test: &str, reason: &str) {
    let _ = std::io::stderr()
        .lock()
        .write_all(line(test, reason).as_bytes());
}

/// The path of the test function this is written in, such as `vw_changes::review_alias_tests::some_test`.
macro_rules! test_name {
    () => {{
        fn here() {}
        let path = ::std::any::type_name_of_val(&here);
        path.strip_suffix("::here").unwrap_or(path)
    }};
}

/// Reports that the enclosing test cannot run here, with what it needs. Use it before an early `return`.
macro_rules! not_run {
    ($reason:expr) => {
        $crate::not_run::report($crate::not_run::test_name!(), $reason)
    };
}

pub(crate) use not_run;
pub(crate) use test_name;

#[cfg(test)]
mod tests {
    #[test]
    fn the_line_has_the_shape_the_gate_tallies() {
        let line = super::line("vw_changes::a::b", "needs a case-sensitive disk");
        assert_eq!(
            line,
            "NOT RUN: vw_changes::a::b: needs a case-sensitive disk (not a pass)\n"
        );
        assert_eq!(line.lines().count(), 1);
    }

    #[test]
    fn a_reason_with_a_line_break_is_refused() {
        let refused = std::panic::catch_unwind(|| super::line("t", "two\nlines"));
        assert!(refused.is_err());
    }

    #[test]
    fn the_macro_names_the_test_that_calls_it() {
        let name = super::test_name!();
        assert!(
            name.ends_with("not_run::tests::the_macro_names_the_test_that_calls_it"),
            "{name}"
        );
    }
}
