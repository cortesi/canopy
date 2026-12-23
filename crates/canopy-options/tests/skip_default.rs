//! A field that `#[option(skip)]` leaves out of the options.

#[cfg(test)]
mod tests {
    use canopy_options::OptionGroup;

    /// Options with state that is not an option.
    #[derive(OptionGroup, Clone, Debug, PartialEq)]
    struct Root {
        /// Show hidden files.
        hidden: bool,
        /// State that is not an option.
        #[option(skip, default = 7)]
        runtime: u32,
    }

    #[test]
    fn a_skipped_field_has_its_default_and_is_no_option() {
        assert_eq!(Root::default().runtime, 7);
        assert!(Root::items().iter().all(|item| item.name() != "runtime"));
        assert!(Root::items().iter().any(|item| item.name() == "hidden"));
    }
}
