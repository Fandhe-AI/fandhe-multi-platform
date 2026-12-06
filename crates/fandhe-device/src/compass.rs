//! 方位の共有部品の旧パス。実体は [`crate::wait_tracker`] にあり、ここは互換のために再公開するだけ。
//!
//! 方位の契約（`Compass`・`Heading`・`Accuracy`・`CompassFailure`・`READ_INTERVAL`・`normalize_heading` など）は
//! `fandhe-cap-compass-heading` が持つ。

pub use crate::wait_tracker::{NO_READING_TIMEOUT_MS, WaitTracker};
