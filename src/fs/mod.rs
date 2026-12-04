//! Filesystem inspection for secure-delete suitability.

pub mod blockdev;
pub mod classify;
pub mod detect;
pub mod mountinfo;

pub use classify::{DeleteAdvice, StorageClass};
pub use detect::{inspect_path, PathInspection};
