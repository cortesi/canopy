//! Why a script failed, for the reports of `smoke`, `replay`, and `gallery`.

use std::io::{self, Write};

use canopy::script::ScriptCheckSeverity;
use canopy_mcp::EvalReport;

/// Describe a report: its error, its diagnostics, its failed assertions, its
/// logs, and the screen of a script that timed out, each from a new line. A
/// script that succeeds has no error, but can have the rest.
pub fn failure_text(report: &EvalReport) -> String {
    let error = report.error().map(|error| error.message.clone());
    let diagnostics = report.diagnostics.iter().map(|diagnostic| {
        let severity = match diagnostic.severity {
            ScriptCheckSeverity::Error => "error",
            ScriptCheckSeverity::Warning => "warning",
        };
        format!("{severity}: {diagnostic}")
    });
    let assertions = report
        .assertions
        .iter()
        .filter(|assertion| !assertion.passed)
        .map(|assertion| format!("assertion failed: {}", assertion.message));
    let logs = report.logs.iter().map(|log| format!("log: {log}"));
    let screen = report.error().and_then(|error| error.screen.as_deref());
    let screen = screen.map(|screen| {
        let rows: Vec<_> = screen.lines().map(str::trim_end).collect();
        format!("the screen:\n{}", rows.join("\n").trim_end())
    });
    error
        .into_iter()
        .chain(diagnostics)
        .chain(assertions)
        .chain(logs)
        .chain(screen)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Write the [`failure_text`] of a report below the line that names its
/// script.
pub fn write_failure(output: &mut impl Write, report: &EvalReport) -> io::Result<()> {
    write_indented(output, &failure_text(report))
}

/// Write each line of `text` with an indent, below the line that it explains.
pub fn write_indented(output: &mut impl Write, text: &str) -> io::Result<()> {
    text.lines()
        .try_for_each(|line| writeln!(output, "  {line}"))
}

#[cfg(test)]
mod tests {
    use canopy::error::ScriptErrorKind;
    use canopy_mcp::{ExecutionMetadata, ScriptErrorInfo, ScriptErrorType, ScriptTiming};

    use super::*;

    #[test]
    fn a_script_that_timed_out_shows_its_screen_below_the_rest() {
        let report = EvalReport {
            metadata: ExecutionMetadata::default(),
            outcome: Err(ScriptErrorInfo {
                error_type: ScriptErrorType::Timeout,
                kind: Some(ScriptErrorKind::Timeout),
                command: None,
                owner: None,
                message: "too slow".to_owned(),
                screen: Some("  menu   \n        \n one     \n         ".to_owned()),
            }),
            logs: vec!["step 1".to_owned()],
            assertions: Vec::new(),
            shots: Vec::new(),
            diagnostics: Vec::new(),
            timing: ScriptTiming::default(),
        };
        assert_eq!(
            failure_text(&report),
            "too slow\nlog: step 1\nthe screen:\n  menu\n\n one"
        );
    }
}
