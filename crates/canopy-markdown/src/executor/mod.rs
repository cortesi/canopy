//! Bounded Markdown work shared by the host's readers.
//!
//! A host makes one [`MarkdownExecutor`], and gives it to each reader in
//! [`MarkdownOptions::executor`](crate::MarkdownOptions). The readers submit
//! their own work to it.

/// The queue, the workers, and the lane of each reader.
pub(crate) mod lane;

pub use lane::{ExecutorOptions, ExecutorStats, ManualExecutor, MarkdownExecutor};
