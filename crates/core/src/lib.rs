//! Portable native controller capture values.

use serde::{Deserialize, Serialize};

/// A kernel monotonic timestamp, relative to the host's monotonic clock.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Timestamp {
    /// Whole seconds.
    pub seconds: i64,
    /// Fractional nanoseconds, from 0 through 999,999,999.
    pub nanoseconds: u32,
}

/// One native input record with its original event code and value.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NativeEvent {
    /// Native event type.
    pub event_type: u16,
    /// Code within the event type.
    pub code: u16,
    /// Native signed value.
    pub value: i32,
    /// Kernel timestamp in the monotonic clock domain.
    pub kernel_time: Timestamp,
}

/// Origin supported by the source's platform evidence.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// The source has a physical bus ancestor.
    Physical,
    /// The source has virtual topology or reports a virtual bus.
    Virtual,
    /// Available evidence does not establish the origin.
    Unknown,
}

pub mod replay;
mod session;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;

pub use session::*;
