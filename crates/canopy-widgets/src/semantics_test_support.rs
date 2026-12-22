//! What a frame publishes of a widget, and items whose key is not their label,
//! for tests of the semantics of widgets.

use canopy::{
    error::{Error, Result},
    runtime::WidgetSemantics,
    testing::harness::Harness,
};

use crate::ItemLabel;

/// An item with a key of its own.
pub struct Place {
    /// What the host calls the place.
    pub id: u32,
    /// Label.
    pub label: &'static str,
}

impl ItemLabel for Place {
    fn label(&self) -> &str {
        self.label
    }

    fn key(&self) -> String {
        self.id.to_string()
    }
}

/// Return a place for each id and label in `places`.
pub fn places(places: &[(u32, &'static str)]) -> Vec<Place> {
    places
        .iter()
        .map(|&(id, label)| Place { id, label })
        .collect()
}

/// Render, and return what the frame publishes for the one widget with `role`.
/// No such widget, and more than one, is an error.
pub fn published(harness: &mut Harness, role: &str) -> Result<WidgetSemantics> {
    harness.render()?;
    let frame = harness.canopy.snapshot().expect("a published frame");
    let found: Vec<_> = frame
        .nodes
        .iter()
        .map(|node| &node.semantics)
        .filter(|semantics| semantics.role.as_deref() == Some(role))
        .collect();
    match found[..] {
        [semantics] => Ok(semantics.clone()),
        _ => Err(Error::NotFound(format!(
            "{} widgets with the role {role}",
            found.len()
        ))),
    }
}
