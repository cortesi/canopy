//! How `smoke`, `replay`, and `gallery` print why a script failed.

use std::io::{self, Write};

use canopy_mcp::EvalReport;

/// Write the [`EvalReport::failure_text`] of a report below the line that names
/// its script.
pub fn write_failure(output: &mut impl Write, report: &EvalReport) -> io::Result<()> {
    write_indented(output, &report.failure_text())
}

/// Write each line of `text` with an indent, below the line that it explains.
pub fn write_indented(output: &mut impl Write, text: &str) -> io::Result<()> {
    text.lines()
        .try_for_each(|line| writeln!(output, "  {line}"))
}
