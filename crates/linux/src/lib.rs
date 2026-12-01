//! Linux evdev discovery, per-node reading, and input hotplug.

#![cfg(target_os = "linux")]

mod backend;
mod discovery;
mod hotplug;
mod reader;

pub use backend::{LinuxBackend, LinuxSource};
pub use discovery::{Device, Discovery, DiscoveryError, DiscoveryIssue, discover};
pub use hotplug::{Hotplug, HotplugEvent};
pub use reader::{Access, Frame, OpenError, ReadOutcome, Reader, Snapshot, StreamItem};

const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
