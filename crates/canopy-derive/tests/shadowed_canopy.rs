//! A module named `canopy` beside the crate does not capture the generated
//! paths, which name the crate from the root.

use canopy_derive::derive_commands;

/// The module that a path without a leading `::` would name.
mod canopy {}

/// An app beside the module, at the crate root.
#[derive(Default)]
struct App {
    /// How often the command ran.
    updates: u32,
}

#[derive_commands]
impl App {
    #[command]
    fn update(&mut self) {
        self.updates += 1;
    }
}

#[cfg(test)]
mod tests {
    use ::canopy::commands::CommandNode;

    use super::App;

    #[test]
    fn a_module_named_canopy_does_not_capture_the_generated_paths() {
        assert_eq!(App::commands().len(), 1);
        let mut app = App::default();
        app.update();
        assert_eq!(app.updates, 1);
    }
}
