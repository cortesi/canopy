use std::{
    fs, io,
    path::{Component, Path, PathBuf, absolute},
};

use canopy::layout::FrameMode;

use crate::{
    AppFactory, Error, Result,
    script::{EvalReport, ScriptEvalRequest},
};

/// Configuration for a smoke-suite run.
#[derive(Debug, Clone, PartialEq)]
pub struct SuiteConfig {
    /// Root directory to scan for `.luau` scripts when no explicit script list
    /// is provided.
    pub suite_dir: PathBuf,
    /// Optional subset of scripts to run. Relative paths are resolved against
    /// `suite_dir`.
    pub scripts: Vec<PathBuf>,
    /// Optional per-script timeout in milliseconds.
    pub timeout_ms: Option<u64>,
    /// Frame layout for each headless script.
    pub frame_mode: Option<FrameMode>,
    /// Stop after the first failed script.
    pub fail_fast: bool,
}

impl SuiteConfig {
    /// Construct a config using a suite directory and default options.
    pub fn new(suite_dir: impl Into<PathBuf>) -> Self {
        Self {
            suite_dir: suite_dir.into(),
            scripts: Vec::new(),
            timeout_ms: None,
            frame_mode: None,
            fail_fast: false,
        }
    }
}

/// Result of running one smoke script.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptOutcome {
    /// Script path on disk.
    pub path: PathBuf,
    /// Fixture derived for this script, if any.
    pub fixture: Option<String>,
    /// Structured script outcome, carrying success, timing, and error details.
    pub outcome: EvalReport,
}

/// Aggregated result for a smoke suite.
#[derive(Debug, Clone, PartialEq)]
pub struct SuiteOutcome {
    /// Per-script results in execution order.
    pub scripts: Vec<ScriptOutcome>,
}

impl SuiteOutcome {
    /// Return true when all smoke scripts passed.
    pub fn success(&self) -> bool {
        self.scripts.iter().all(|script| script.outcome.success())
    }
}

/// One planned smoke script with its resolved fixture and evaluation request.
#[derive(Debug, Clone, PartialEq)]
pub struct SuiteScript {
    /// Script path on disk.
    pub path: PathBuf,
    /// Evaluation request carrying the script source, its derived fixture,
    /// and suite options.
    pub request: ScriptEvalRequest,
}

/// Resolve the ordered smoke scripts for a suite run into evaluation requests.
///
/// Reading the source and deriving the fixture happen here so `run_suite` and
/// external runners share one plan.
pub fn plan_suite(config: &SuiteConfig) -> Result<Vec<SuiteScript>> {
    discover_scripts(config)?
        .into_iter()
        .map(|path| {
            let fixture = fixture_for_script(&config.suite_dir, &path);
            let source = fs::read_to_string(&path).map_err(|error| Error::file(&path, &error))?;
            Ok(SuiteScript {
                path,
                request: ScriptEvalRequest {
                    fixture,
                    timeout_ms: config.timeout_ms,
                    frame_mode: config.frame_mode,
                    ..ScriptEvalRequest::new(source)
                },
            })
        })
        .collect()
}

/// Run a smoke suite against fresh headless app instances.
pub fn run_suite(factory: &AppFactory, config: &SuiteConfig) -> Result<SuiteOutcome> {
    let mut results = Vec::new();
    for script in plan_suite(config)? {
        let outcome = factory.evaluate(&script.request);
        let failed = !outcome.success();
        results.push(ScriptOutcome {
            path: script.path,
            fixture: script.request.fixture,
            outcome,
        });
        if config.fail_fast && failed {
            break;
        }
    }
    Ok(SuiteOutcome { scripts: results })
}

/// Derive a fixture name from the first path component under the suite root.
///
/// A relative path is relative to the current directory, so either path can be
/// absolute. Only a normal component names a fixture; a root, prefix, or `..`
/// component does not.
pub fn fixture_for_script(suite_dir: &Path, script: &Path) -> Option<String> {
    let script = absolute(script).ok()?;
    let relative = script.strip_prefix(absolute(suite_dir).ok()?).ok()?;
    let mut components = relative.components();
    let first = components.next()?;
    components.next()?;
    match first {
        Component::Normal(name) => Some(name.to_string_lossy().to_string()),
        _ => None,
    }
}

/// Resolve the ordered list of smoke scripts for a suite run.
///
/// An explicit script list keeps its given order, because that order decides
/// which script a fail-fast run stops on. Discovered files are sorted so a
/// directory walk is reproducible.
pub fn discover_scripts(config: &SuiteConfig) -> Result<Vec<PathBuf>> {
    let scripts = if config.scripts.is_empty() {
        let mut discovered = Vec::new();
        collect_luau_scripts(&config.suite_dir, &mut discovered)?;
        discovered.sort();
        discovered
    } else {
        config
            .scripts
            .iter()
            .map(|path| {
                if path.is_absolute() {
                    path.clone()
                } else {
                    config.suite_dir.join(path)
                }
            })
            .collect()
    };
    if scripts.is_empty() {
        return Err(Error::NoScripts(config.suite_dir.clone()));
    }
    Ok(scripts)
}

/// Recursively collect `.luau` scripts under a directory.
fn collect_luau_scripts(root: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
    let failed = |error: io::Error| Error::file(root, &error);
    for entry in fs::read_dir(root).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let path = entry.path();
        if entry.file_type().map_err(failed)?.is_dir() {
            collect_luau_scripts(&path, output)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "luau")
        {
            output.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use canopy::testing::contracts;
    use tempfile::TempDir;

    use super::*;

    fn unique_dir() -> TempDir {
        tempfile::tempdir().expect("create test directory")
    }

    fn file_names(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .expect("file name")
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn discover_scripts_recurses_and_sorts() -> Result<()> {
        let dir = unique_dir();
        let root = dir.path();
        fs::create_dir_all(root.join("nested"))?;
        fs::write(root.join("b.luau"), "return true")?;
        fs::write(root.join("nested").join("a.luau"), "return true")?;
        let paths = discover_scripts(&SuiteConfig::new(root))?;
        assert_eq!(
            file_names(&paths),
            vec!["b.luau".to_string(), "a.luau".to_string()]
        );
        Ok(())
    }

    #[test]
    fn a_suite_or_a_script_that_is_not_there_is_named() {
        let dir = unique_dir();
        let suite = dir.path().join("absent");
        let script = dir.path().join("absent.luau");
        for (config, path) in [
            (SuiteConfig::new(&suite), &suite),
            (
                SuiteConfig {
                    scripts: vec![script.clone()],
                    ..SuiteConfig::new(dir.path())
                },
                &script,
            ),
        ] {
            let error = plan_suite(&config).expect_err("there is nothing to read");
            assert!(
                error.to_string().starts_with(&path.display().to_string()),
                "{error}"
            );
        }
    }

    #[test]
    fn explicit_scripts_keep_their_given_order() -> Result<()> {
        let dir = unique_dir();
        let root = dir.path();
        let mut config = SuiteConfig::new(root);
        config.scripts = vec![PathBuf::from("z.luau"), PathBuf::from("a.luau")];
        let paths = discover_scripts(&config)?;
        assert_eq!(
            file_names(&paths),
            vec!["z.luau".to_string(), "a.luau".to_string()]
        );
        assert_eq!(paths[0], root.join("z.luau"));
        Ok(())
    }

    #[test]
    fn fixture_is_the_first_normal_component() {
        let suite = Path::new("/tmp/smoke");
        assert_eq!(
            fixture_for_script(suite, Path::new("/tmp/smoke/with_items/navigation.luau")),
            Some("with_items".to_string())
        );
        assert_eq!(
            fixture_for_script(suite, Path::new("/tmp/smoke/bootstrap.luau")),
            None
        );
    }

    #[test]
    fn regression_either_path_of_a_fixture_can_be_absolute() -> Result<()> {
        let relative = Path::new("smoke");
        let absolute = env::current_dir()?.join(relative);
        for (suite, script) in [(relative, &*absolute), (&*absolute, relative)] {
            assert_eq!(
                fixture_for_script(suite, &script.join("with_items/navigation.luau")),
                Some("with_items".to_string())
            );
        }
        Ok(())
    }

    #[test]
    fn a_parent_component_does_not_name_a_fixture() {
        let suite = Path::new("smoke");
        assert_eq!(
            fixture_for_script(suite, Path::new("smoke/../outside/navigation.luau")),
            None
        );
    }

    #[test]
    fn suite_timeout_and_fail_fast_share_the_request_path() -> Result<()> {
        let dir = unique_dir();
        let first = dir.path().join("first.luau");
        let second = dir.path().join("second.luau");
        fs::write(&first, "while true do end")?;
        fs::write(&second, "return true")?;
        let factory = AppFactory::new(
            crate::AppMetadata {
                app: "smoke-test".into(),
                reset: crate::ResetPolicy::Isolated,
            },
            || Ok(contracts::app()?),
        );
        let mut config = SuiteConfig::new(dir.path());
        config.scripts = vec![first, second];
        config.timeout_ms = Some(1);
        config.fail_fast = true;

        let outcome = run_suite(&factory, &config)?;

        assert_eq!(outcome.scripts.len(), 1);
        assert_eq!(
            outcome.scripts[0].outcome.state(),
            crate::ScriptTaskState::TimedOut
        );
        Ok(())
    }
}
