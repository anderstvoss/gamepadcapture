use std::{
    io,
    mem::{self, MaybeUninit},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use gamepad_capture::{
    Access, Backend, Candidate, Change, Error, Evidence, NativeFrame, Opened, ReadBatch, ReadEnd,
    Snapshot, Timestamp,
};
use gamepad_capture_sys::IoctlError;
use rustix::{
    event::{Timespec, epoll},
    io::Errno,
    time::{ClockId, clock_gettime},
};

use crate::{
    Access as ReaderAccess, Device, Hotplug, HotplugEvent, OpenError, ReadOutcome, Reader,
    StreamItem, discover,
    reader::{count, open_node},
};

/// Linux controller discovery and one pollable descriptor for input readiness.
pub struct LinuxBackend {
    readiness: OwnedFd,
    hotplug: Hotplug,
}

/// An open source and its in-progress recovery count.
pub struct LinuxSource {
    reader: Reader,
    keys: Vec<u16>,
    discarded: u64,
}

impl LinuxBackend {
    /// Start watching before the session's initial discovery.
    ///
    /// # Errors
    /// Returns a kernel error if the watch or readiness descriptor cannot be created.
    pub fn open() -> io::Result<Self> {
        let hotplug = Hotplug::new()?;
        let readiness = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        register(&readiness, &hotplug)?;
        Ok(Self { readiness, hotplug })
    }
}

impl AsFd for LinuxBackend {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.readiness.as_fd()
    }
}

fn register(epoll: &OwnedFd, fd: &impl AsFd) -> Result<(), Errno> {
    epoll::add(
        epoll,
        fd,
        epoll::EventData::new_u64(0),
        epoll::EventFlags::IN,
    )
}

fn error(detail: impl std::fmt::Display) -> Error {
    Error::Backend(detail.to_string())
}

fn open_error(failure: OpenError) -> Error {
    match failure {
        OpenError::Grab(detail) => Error::ExclusiveGrab {
            busy: detail.errno() == Some(Errno::BUSY),
            detail: detail.to_string(),
        },
        other => error(other),
    }
}

fn candidate(device: Device) -> Option<Candidate> {
    // Legacy controller discovery requires an absolute axis and a joystick
    // or gamepad button. Leave unrelated evdev interfaces to their owners.
    if device.axes.is_empty() || !device.keys.iter().any(|key| (0x120..=0x13f).contains(key)) {
        return None;
    }
    Some(Candidate {
        endpoint: device.event_node,
        evidence: Arc::new(Evidence {
            bus: device.bus_type,
            vendor: device.vendor_id,
            product: device.product_id,
            version: device.version,
            name: device.name,
            unique: device.unique_id,
            phys: device.physical_path,
            sysfs_path: Some(device.sysfs_path),
            driver: device.driver,
            provenance: device.provenance,
            event_types: device.event_types,
            keys: device.keys,
            axes: device.axis_ranges,
        }),
    })
}

fn frame_records(frame: &NativeFrame) -> u64 {
    count(frame.events.len()).saturating_add(1)
}

impl LinuxSource {
    fn snapshot(&self) -> Result<Snapshot, IoctlError> {
        let state = self.reader.snapshot()?;
        Ok(Snapshot {
            keys: self
                .keys
                .iter()
                .map(|&key| (key, state.pressed_keys.contains(key)))
                .collect(),
            axes: state.axes,
        })
    }

    fn recover(&mut self, frames: &[NativeFrame]) -> ReadBatch {
        let discarded = frames.iter().map(frame_records).fold(
            mem::take(&mut self.discarded).saturating_add(self.reader.discard_pending()),
            u64::saturating_add,
        );
        match self.snapshot() {
            Ok(snapshot) => ReadBatch::Resync {
                snapshot,
                discarded,
            },
            Err(failure) => {
                let end = if failure.errno() == Some(Errno::NODEV) {
                    ReadEnd::Removed
                } else {
                    ReadEnd::Failed(error(failure))
                };
                ReadBatch::Frames(Vec::new(), end)
            }
        }
    }
}

impl Backend for LinuxBackend {
    type Handle = LinuxSource;

    fn enumerate(&mut self) -> Result<Vec<Candidate>, Error> {
        Ok(discover()
            .map_err(error)?
            .devices
            .into_iter()
            .filter_map(candidate)
            .collect())
    }

    fn changes(&mut self) -> Result<Vec<Change>, Error> {
        Ok(self
            .hotplug
            .drain()
            .map_err(error)?
            .into_iter()
            .filter_map(|change| match change {
                HotplugEvent::Created(device) | HotplugEvent::Changed(device) => {
                    candidate(device).map(Change::Upsert)
                }
                HotplugEvent::Removed(path) => Some(Change::Removed(path)),
                HotplugEvent::Rescan(scan) => Some(Change::Rescan(
                    scan.devices.into_iter().filter_map(candidate).collect(),
                )),
                HotplugEvent::ProbeFailed(_) => None,
            })
            .collect())
    }

    fn open(
        &mut self,
        candidate: &Candidate,
        access: Access,
    ) -> Result<Opened<LinuxSource>, Error> {
        let fd = open_node(&candidate.endpoint).map_err(error)?;
        let path = candidate
            .endpoint
            .file_name()
            .map(|name| Path::new("/sys/class/input").join(name))
            .and_then(|entry| entry.canonicalize().ok());
        if path.is_none() || path != candidate.evidence.sysfs_path {
            return Err(Error::Backend(
                "event endpoint changed since discovery".into(),
            ));
        }
        let requested = match access {
            Access::Exclusive => ReaderAccess::Exclusive,
            Access::Shared => ReaderAccess::Shared,
        };
        let reader = Reader::from_fd(fd, requested).map_err(open_error)?;
        let mut handle = LinuxSource {
            reader,
            keys: candidate.evidence.keys.clone(),
            discarded: 0,
        };
        // A fresh descriptor has no userspace read-ahead.
        handle.reader.discard_pending();
        let baseline = handle.snapshot().map_err(error)?;
        register(&self.readiness, &handle.reader).map_err(error)?;
        Ok(Opened {
            handle,
            baseline,
            access,
        })
    }

    fn read(&mut self, source: &mut LinuxSource) -> ReadBatch {
        let mut frames = Vec::new();
        let end = loop {
            match source.reader.read() {
                Ok(ReadOutcome::Items(items)) => {
                    let mut overrun = false;
                    for item in items {
                        match item {
                            StreamItem::Frame(frame) => frames.push(NativeFrame {
                                events: frame.events,
                                kernel_time: frame.kernel_time,
                            }),
                            StreamItem::Overrun { discarded } => {
                                overrun = true;
                                source.discarded = source.discarded.saturating_add(discarded);
                            }
                        }
                    }
                    if overrun {
                        return source.recover(&frames);
                    }
                }
                Ok(ReadOutcome::Idle) => {
                    if source.reader.overrun_pending() {
                        source.discarded = frames
                            .drain(..)
                            .map(|frame| frame_records(&frame))
                            .fold(source.discarded, u64::saturating_add);
                    }
                    break ReadEnd::Idle;
                }
                Ok(ReadOutcome::End) => break ReadEnd::Removed,
                Err(failure) => break ReadEnd::Failed(error(failure)),
            }
        };
        ReadBatch::Frames(frames, end)
    }

    fn wait(&mut self, timeout: Option<Duration>) -> Result<bool, Error> {
        let start = Instant::now();
        let mut storage = [MaybeUninit::uninit(); 1];
        loop {
            let remaining = timeout.map(|span| span.saturating_sub(start.elapsed()));
            let timespec = remaining.map(|span| Timespec {
                tv_sec: i64::try_from(span.as_secs()).unwrap_or(i64::MAX),
                tv_nsec: i64::from(span.subsec_nanos()),
            });
            match epoll::wait(&self.readiness, &mut storage[..], timespec.as_ref()) {
                Ok((ready, _)) => return Ok(!ready.is_empty()),
                Err(Errno::INTR) if remaining != Some(Duration::ZERO) => {}
                Err(Errno::INTR) => return Ok(false),
                Err(failure) => return Err(error(failure)),
            }
        }
    }

    fn now(&self) -> Timestamp {
        let now = clock_gettime(ClockId::Monotonic);
        Timestamp {
            seconds: now.tv_sec,
            nanoseconds: u32::try_from(now.tv_nsec).unwrap_or(0),
        }
    }
}
