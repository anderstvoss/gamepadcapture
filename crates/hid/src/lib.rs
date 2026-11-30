//! Parked HID descriptor, report, and fixture parser.

pub mod hid;

/// Transport evidence accepted by the legacy HID fixture adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Transport {
    Usb,
    Bluetooth,
    Virtual,
    Other(u16),
    Unknown,
}
