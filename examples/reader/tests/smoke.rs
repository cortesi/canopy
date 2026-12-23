//! End-to-end Luau smoke-suite test for the Reader example.

#[cfg(test)]
mod tests {
    use std::path::Path;

    use anyhow::Result;
    use canopy_mcp::{SuiteConfig, run_suite};

    #[test]
    fn luau_smoke_suite_passes() -> Result<()> {
        let example = Path::new(env!("CARGO_MANIFEST_DIR"));
        // The suite reads no configuration home, so it cannot depend on the
        // configuration of a developer.
        let factory = reader::factory(example.join("pages/index.md"), None);
        let result = run_suite(&factory, &SuiteConfig::new(example.join("smoke")))?;
        assert!(result.success(), "{result:#?}");
        assert_eq!(result.scripts.len(), 1, "every script of the suite ran");
        Ok(())
    }
}
