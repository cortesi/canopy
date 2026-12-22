//! User configuration homes.
//!
//! A configuration home is a directory that may hold `init.luau`. Canopy mounts
//! the home only when that file exists, and the file then decides what runs. It
//! runs the defaults of the application with `canopy.default_config()`, and
//! puts its changes after that call. Without the file, the application runs the
//! defaults alone. Nothing here writes unless the application opts in.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use canopy::{CanopyBuilder, script::ScriptTrust};

/// Startup file a configuration home must hold to be mounted.
pub const INIT_SCRIPT: &str = "init.luau";

/// The [`INIT_SCRIPT`] of a first run, with [`PRINT_DEFAULTS`] in place of the
/// command that prints the defaults. It runs the defaults and changes nothing.
/// The changes are comments, because no key is bound in every application.
const STUB: &str = r#"-- Your configuration, which runs as the application starts.
-- canopy.default_config() binds the default keys. This command prints them:
--     PRINT_DEFAULTS

function setup()
    canopy.default_config()
    -- Put your changes after it. For example, move a key, give a key a second
    -- one, or change a key of the pickers:
    -- canopy.rebind("d", "x")
    -- canopy.rebind("q", { "q", "ctrl-q" })
    -- canopy.rebind("/", "f", { group = "picker" })
end
"#;

/// The text of [`STUB`] that the command replaces.
const PRINT_DEFAULTS: &str = "PRINT_DEFAULTS";

/// The startup script of a run without an [`INIT_SCRIPT`], which does what a
/// fresh [`STUB`] does.
const RUN_DEFAULTS: &str = "function setup()\n    canopy.default_config()\nend\n";

/// A resolved directory for a user's Luau configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigHome {
    /// Directory that may hold [`INIT_SCRIPT`].
    path: PathBuf,
}

impl ConfigHome {
    /// Use `path` as the configuration home.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Return the home directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return the path of the home's [`INIT_SCRIPT`], which may not exist.
    pub(crate) fn init_path(&self) -> PathBuf {
        self.path.join(INIT_SCRIPT)
    }

    /// Return whether the home holds [`INIT_SCRIPT`], and so is mounted.
    pub fn has_init(&self) -> bool {
        self.init_path().is_file()
    }

    /// Write a first [`INIT_SCRIPT`], which runs the defaults, unless one
    /// exists. Create the directory, and return whether it wrote.
    ///
    /// `print_defaults` is the command that prints the defaults, such as
    /// `fh --default-config`, which a comment of the file names. The file keeps
    /// the user on the defaults of each release, because it holds no copy of
    /// them. This is opt-in. An existing file, including one a concurrent first
    /// run just created, is never replaced. A failed write leaves no file.
    pub fn write_stub(&self, print_defaults: &str) -> io::Result<bool> {
        fs::create_dir_all(&self.path)?;
        let path = self.init_path();
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(error) => return Err(error),
        };
        let stub = STUB.replace(PRINT_DEFAULTS, print_defaults);
        file.write_all(stub.as_bytes()).inspect_err(|_| {
            // Part of the file would stop every later run.
            drop(fs::remove_file(&path));
        })?;
        Ok(true)
    }
}

/// Mount a user configuration on a [`CanopyBuilder`].
pub trait UserConfig {
    /// Register `defaults` as the default configuration, which scripts run as
    /// `canopy.default_config()`. Then mount `home` as the trusted `@user` root
    /// when it holds [`INIT_SCRIPT`], and otherwise run the defaults alone.
    ///
    /// `defaults` follows the startup-script contract: it defines `setup()`. An
    /// error in it fails the build, also when the user has a file.
    #[must_use]
    fn user_config(self, home: Option<&ConfigHome>, defaults: &'static str) -> Self;
}

impl UserConfig for CanopyBuilder {
    fn user_config(self, home: Option<&ConfigHome>, defaults: &'static str) -> Self {
        let builder = self.configure(move |setup| setup.register_default_config(defaults));
        match home.filter(|home| home.has_init()) {
            Some(home) => {
                builder.user_script_root(home.path().to_owned(), ScriptTrust::TrustedLocal)
            }
            None => {
                builder.configure(|setup| setup.register_startup_script("defaults", RUN_DEFAULTS))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use canopy::{Canopy, commands::ArgValue, runtime::TurnInput};
    use tempfile::tempdir;

    use super::*;
    use crate::Result;

    /// Defaults that bind two keys.
    const DEFAULTS: &str = r#"
        function setup()
            canopy.keymap({
                { key = "d", description = "Delete", action = function() end },
                { key = "q", description = "Quit", action = function() end },
            })
        end
    "#;

    /// Build an application over [`DEFAULTS`] with the configuration of `home`,
    /// and run its startup.
    fn started(home: Option<&ConfigHome>) -> Result<Canopy> {
        let mut canopy = CanopyBuilder::new().user_config(home, DEFAULTS).build()?;
        canopy.turn(TurnInput::Prepare)?;
        Ok(canopy)
    }

    /// Return every binding of `canopy`, as `canopy.bindings()` reports it.
    fn bindings(canopy: &mut Canopy) -> Result<ArgValue> {
        Ok(canopy.eval_script("return canopy.bindings()")?)
    }

    #[test]
    fn a_stub_is_written_once_and_names_the_command_that_prints_the_defaults() -> Result<()> {
        let directory = tempdir()?;
        let home = ConfigHome::new(directory.path().join("nested"));
        assert!(!home.has_init());
        assert!(home.write_stub("app --default-config")?);
        assert!(home.has_init());
        let stub = fs::read_to_string(home.init_path())?;
        assert!(stub.contains("\n--     app --default-config\n"), "{stub}");
        assert!(!stub.contains(PRINT_DEFAULTS), "{stub}");

        fs::write(home.init_path(), "-- edited\n")?;
        assert!(!home.write_stub("app --default-config")?);
        assert_eq!(fs::read_to_string(home.init_path())?, "-- edited\n");
        Ok(())
    }

    #[test]
    fn a_run_with_a_fresh_stub_acts_as_a_run_without_a_file() -> Result<()> {
        let directory = tempdir()?;
        let home = ConfigHome::new(directory.path());
        let without = bindings(&mut started(Some(&home))?)?;
        assert!(matches!(&without, ArgValue::Array(bindings) if bindings.len() == 2));
        assert_eq!(bindings(&mut started(None)?)?, without);

        assert!(home.write_stub("app --default-config")?);
        assert_eq!(bindings(&mut started(Some(&home))?)?, without);
        Ok(())
    }

    #[test]
    fn the_changes_of_the_user_layer_over_the_defaults() -> Result<()> {
        let directory = tempdir()?;
        let home = ConfigHome::new(directory.path());
        assert!(home.write_stub("app --default-config")?);
        // The first two examples of the stub, as the user uncomments them.
        let stub = fs::read_to_string(home.init_path())?;
        let changed = stub
            .replace("-- canopy.rebind(\"d\"", "canopy.rebind(\"d\"")
            .replace("-- canopy.rebind(\"q\"", "canopy.rebind(\"q\"");
        assert_ne!(changed, stub);
        fs::write(home.init_path(), changed)?;
        started(Some(&home))?.eval_script(
            r#"
            local keys = {}
            for _, binding in canopy.bindings() do
                table.insert(keys, `{binding.input} {binding.description}`)
            end
            table.sort(keys)
            local keys = table.concat(keys, ", ")
            canopy.assert(keys == "Ctrl+q Quit, q Quit, x Delete", keys)
            "#,
        )?;
        Ok(())
    }
}
