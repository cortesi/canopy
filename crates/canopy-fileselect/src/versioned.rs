//! A value and the generation that changes with it.
//!
//! A listing column redraws a listing only when its generation changes, so
//! a listing and its generation must never part. [`Versioned`] holds both:
//! the value reads through it, and the only way to change the value is
//! [`Versioned::replace`], which moves the generation on.

use std::ops::Deref;

/// A value that reads freely and changes only by replacement, with a
/// generation that every replacement moves on.
#[derive(Clone, Debug, Default)]
pub(crate) struct Versioned<T> {
    /// The value.
    value: T,
    /// The number of replacements, wrapping.
    generation: u64,
}

impl<T> Versioned<T> {
    /// Return the generation, which changes with each replacement.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Replace the value, and move the generation on.
    pub(crate) fn replace(&mut self, value: T) {
        self.value = value;
        self.generation = self.generation.wrapping_add(1);
    }
}

impl<T> Deref for Versioned<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

#[cfg(test)]
mod tests {
    use super::Versioned;

    #[test]
    fn a_replacement_moves_the_generation_on() {
        let mut value = Versioned::<Vec<u8>>::default();
        let first = value.generation();
        value.replace(vec![1]);
        assert_eq!(*value, [1]);
        assert_ne!(value.generation(), first);
        // A replacement with an equal value moves it on too.
        let second = value.generation();
        value.replace(vec![1]);
        assert_ne!(value.generation(), second);
    }
}
