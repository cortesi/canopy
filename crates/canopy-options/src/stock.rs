//! Options for Canopy's own enums, which the derive cannot reach because
//! they are declared in other crates.

use canopy::render::Glyphs;
use canopy_widgets::editor::LineNumbers;

crate::choice_leaf!(Glyphs);
crate::choice_leaf!(LineNumbers);

#[cfg(test)]
mod tests {
    use std::fs;

    use canopy::{
        commands::{ScriptEnum, Variant},
        render::Glyphs,
    };
    use canopy_widgets::editor::LineNumbers;

    use crate::{
        Kind, LeafValue, OptionFiles, OptionGroup, Schema, Store, Value, default_document,
    };

    /// A group with a field of each enum, shaped as fh declares them.
    #[derive(OptionGroup, Clone, Debug, PartialEq)]
    struct Shown {
        /// The characters that pictures draw with.
        glyphs: Glyphs,
        /// The line numbers beside text.
        line_numbers: LineNumbers,
    }

    #[test]
    fn the_enums_declare_their_variants_in_order() {
        let names = |variants: &[Variant]| {
            variants
                .iter()
                .map(|variant| (variant.name, variant.label))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(Glyphs::VARIANTS),
            [("full", "full"), ("blocks", "blocks")]
        );
        assert_eq!(
            names(LineNumbers::VARIANTS),
            [("none", "none"), ("absolute", "absolute")]
        );
        assert_eq!(
            LineNumbers::from_name("Absolute"),
            Some(LineNumbers::Absolute)
        );
    }

    #[test]
    fn the_enums_are_choices_with_their_defaults() {
        let schema = Schema::of::<Shown>();
        for path in ["glyphs", "line_numbers"] {
            let leaf = schema.leaf(path).unwrap();
            assert!(matches!(leaf.kind, Kind::Choice(_)), "{path}");
        }
        let shown = Shown::default();
        assert_eq!(shown.glyphs, Glyphs::Full);
        assert_eq!(shown.line_numbers, LineNumbers::None);
        for glyphs in Glyphs::ALL {
            assert_eq!(Glyphs::from_value(&glyphs.to_value()), Ok(*glyphs));
        }
        assert!(Glyphs::from_value(&Value::Choice("braille".into())).is_err());
    }

    #[test]
    fn a_file_sets_the_enums_by_name() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("options.toml");
        fs::write(&file, "glyphs = \"blocks\"\nline_numbers = \"absolute\"\n").unwrap();
        let files = OptionFiles {
            global: Some(file),
            ..OptionFiles::default()
        };
        let shown = Store::<Shown>::load(&files).current();
        assert_eq!(shown.glyphs, Glyphs::Blocks);
        assert_eq!(shown.line_numbers, LineNumbers::Absolute);
        let document = default_document::<Shown>();
        assert!(document.contains("glyphs = \"full\""), "{document}");
        assert!(document.contains("line_numbers = \"none\""), "{document}");
    }
}
