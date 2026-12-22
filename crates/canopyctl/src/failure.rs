//! Why a script failed, for the reports of `smoke`, `replay`, and `gallery`.

use std::io::{self, Write};

use canopy::script::ScriptCheckSeverity;
use canopy_mcp::EvalReport;

/// Describe a report: its error, its diagnostics, its failed assertions, and
/// its logs, each from a new line. A script that succeeds has no error, but
/// can have the rest.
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
    error
        .into_iter()
        .chain(diagnostics)
        .chain(assertions)
        .chain(logs)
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
