use std::{
    collections::BTreeMap,
    fmt, mem,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::Path,
};

use gamepad_capture::{NativeEvent, Timestamp};
use gamepad_capture_sys::{self as sys, Bitmap, EventReadError, InputRecord, IoctlError};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{Mode, OFlags, open},
    io::Errno,
    time::ClockId,
};

use crate::EV_ABS;

const EV_SYN: u16 = 0;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
pub(crate) const MAX_AXIS: u16 = 0x3f;

/// Access requested and obtained by an open event reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    /// Read the node without taking the evdev grab.
    Shared,
    /// Require an evdev grab. Joystick, hidraw and SDL HIDAPI access are independent.
    Exclusive,
}

/// Failure to open or configure an event node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenError {
    Io(Errno),
    Clock(IoctlError),
    Grab(IoctlError),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Io(error) => write!(f, "open event node: {error}"),
            Self::Clock(error) | Self::Grab(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for OpenError {}

/// Native records terminated by a `SYN_REPORT`.
///
/// The delimiter's timestamp is in `kernel_time`. A delimiter with no
/// preceding records produces an empty frame. Other records retain their
/// original order and timestamps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pub events: Vec<NativeEvent>,
    pub kernel_time: Timestamp,
}

/// An ordered item produced by the evdev stream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StreamItem {
    Frame(Frame),
    /// The reader discarded records through the report boundary that ended
    /// the overrun. Query a fresh baseline with [`Reader::snapshot`].
    Overrun {
        discarded: u64,
    },
}

/// Result of one nonblocking reader pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReadOutcome {
    /// Items available in this pass. The vector can be empty.
    Items(Vec<StreamItem>),
    /// The source ended. Any partial frame has been discarded.
    End,
    /// The descriptor currently has no complete kernel records to read.
    Idle,
}

/// Current global key bitmap and every advertised absolute axis value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub pressed_keys: Bitmap,
    pub axes: BTreeMap<u16, i32>,
}

#[derive(Default)]
struct Assembly {
    pending: Vec<NativeEvent>,
    discarded: Option<u64>,
}

fn assemble(mut state: Assembly, input: &[NativeEvent]) -> (Assembly, Vec<StreamItem>) {
    let mut output = Vec::new();
    for &event in input {
        match (event.event_type, event.code) {
            (EV_SYN, SYN_DROPPED) => {
                let pending = count(state.pending.len());
                state.pending.clear();
                state.discarded = Some(
                    state
                        .discarded
                        .unwrap_or(0)
                        .saturating_add(pending)
                        .saturating_add(1),
                );
            }
            (EV_SYN, SYN_REPORT) if state.discarded.is_some() => {
                let discarded = state.discarded.take().unwrap_or(0).saturating_add(1);
                output.push(StreamItem::Overrun { discarded });
            }
            (EV_SYN, SYN_REPORT) => {
                output.push(StreamItem::Frame(Frame {
                    events: mem::take(&mut state.pending),
                    kernel_time: event.kernel_time,
                }));
            }
            _ => match state.discarded.as_mut() {
                Some(discarded) => *discarded = discarded.saturating_add(1),
                None => state.pending.push(event),
            },
        }
    }
    (state, output)
}

pub(crate) fn count(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

/// Owns a single read-only, nonblocking evdev descriptor and its frame assembler.
pub struct Reader {
    fd: OwnedFd,
    access: Access,
    assembly: Assembly,
    ended: bool,
}

pub(crate) fn open_node(path: &Path) -> Result<OwnedFd, Errno> {
    open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
}

impl Reader {
    /// Open an event node and set `CLOCK_MONOTONIC` before any read.
    ///
    /// # Errors
    /// Returns a typed open, clock setup, or grab failure. Exclusive access
    /// fails closed, including `EBUSY` when another reader holds the grab.
    pub fn open(path: &Path, access: Access) -> Result<Self, OpenError> {
        Self::from_fd(open_node(path).map_err(OpenError::Io)?, access)
    }

    pub(crate) fn from_fd(fd: OwnedFd, access: Access) -> Result<Self, OpenError> {
        sys::set_clock_id(fd.as_fd(), ClockId::Monotonic as i32).map_err(OpenError::Clock)?;
        if access == Access::Exclusive {
            sys::set_grab(fd.as_fd(), true).map_err(OpenError::Grab)?;
        }
        Ok(Self {
            fd,
            access,
            assembly: Assembly::default(),
            ended: false,
        })
    }

    /// Return the access obtained at open.
    #[must_use]
    pub const fn access(&self) -> Access {
        self.access
    }

    /// Read one bounded batch of complete records, without waiting for input.
    ///
    /// # Errors
    /// Reports polling, read, or native record decoding errors. Unplug and
    /// EOF produce [`ReadOutcome::End`].
    pub fn read(&mut self) -> Result<ReadOutcome, EventReadError> {
        if self.ended {
            return Ok(ReadOutcome::End);
        }
        let mut readiness = [PollFd::new(&self.fd, PollFlags::IN)];
        loop {
            match poll(
                &mut readiness,
                Some(&Timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                }),
            ) {
                Ok(_) => break,
                Err(Errno::INTR) => {}
                Err(error) => return Err(EventReadError::Kernel(error)),
            }
        }
        let flags = readiness[0].revents();
        if flags.intersects(PollFlags::ERR | PollFlags::HUP) {
            return Ok(self.end());
        }
        if flags.contains(PollFlags::NVAL) {
            return Err(EventReadError::Kernel(Errno::BADF));
        }
        if !flags.contains(PollFlags::IN) {
            return Ok(ReadOutcome::Idle);
        }

        let batch = loop {
            match sys::read_input_events(self.fd.as_fd()) {
                Ok(batch) => {
                    break batch
                        .map(|result| result.map(native_event))
                        .collect::<Result<Vec<_>, _>>()?;
                }
                Err(EventReadError::Kernel(Errno::NODEV)) => return Ok(self.end()),
                Err(EventReadError::Kernel(Errno::AGAIN)) => return Ok(ReadOutcome::Idle),
                Err(EventReadError::Kernel(Errno::INTR)) => {}
                Err(error) => return Err(error),
            }
        };
        if batch.is_empty() {
            return Ok(self.end());
        }

        let (assembly, items) = assemble(mem::take(&mut self.assembly), &batch);
        self.assembly = assembly;
        Ok(ReadOutcome::Items(items))
    }

    fn end(&mut self) -> ReadOutcome {
        self.ended = true;
        self.assembly = Assembly::default();
        ReadOutcome::End
    }

    pub(crate) const fn overrun_pending(&self) -> bool {
        self.assembly.discarded.is_some()
    }

    pub(crate) fn discard_pending(&mut self) -> u64 {
        let pending = mem::take(&mut self.assembly);
        count(pending.pending.len()).saturating_add(pending.discarded.unwrap_or(0))
    }

    /// Sample absolute axes separately, then sample keys. The key query also
    /// flushes queued key events from this descriptor. Discard any undelivered
    /// userspace records before using this as an attach or resync boundary.
    ///
    /// # Errors
    /// Returns a typed ioctl error if any state or capability query fails.
    pub fn snapshot(&self) -> Result<Snapshot, IoctlError> {
        let fd = self.as_fd();
        let events = sys::event_bits(fd, 0)?;
        let mut axes = BTreeMap::new();
        if events.contains(EV_ABS) {
            let available = sys::event_bits(fd, EV_ABS)?;
            for code in (0..=MAX_AXIS).filter(|&code| available.contains(code)) {
                axes.insert(code, sys::absolute_info(fd, code)?.value);
            }
        }
        let pressed_keys = sys::key_state(fd)?;
        Ok(Snapshot { pressed_keys, axes })
    }
}

fn native_event(record: InputRecord) -> NativeEvent {
    NativeEvent {
        event_type: record.event_type,
        code: record.code,
        value: record.value,
        kernel_time: Timestamp {
            seconds: record.seconds,
            nanoseconds: record.nanoseconds,
        },
    }
}

impl AsFd for Reader {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if self.access == Access::Exclusive {
            let _ = sys::set_grab(self.fd.as_fd(), false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(event_type: u16, code: u16, seconds: i64) -> NativeEvent {
        NativeEvent {
            event_type,
            code,
            value: -1,
            kernel_time: Timestamp {
                seconds,
                nanoseconds: 0,
            },
        }
    }

    fn frame(events: &[NativeEvent], report: NativeEvent) -> StreamItem {
        StreamItem::Frame(Frame {
            events: events.to_vec(),
            kernel_time: report.kernel_time,
        })
    }

    #[test]
    fn single_frame_keeps_miscellaneous_and_sync_records_in_order() {
        let msc = event(4, 4, 1);
        let mt_report = event(0, 2, 2);
        let report = event(EV_SYN, SYN_REPORT, 3);
        let (_, output) = assemble(Assembly::default(), &[msc, mt_report, report]);
        assert_eq!(output, [frame(&[msc, mt_report], report)]);
    }

    #[test]
    fn two_frames_in_one_read_keep_separate_boundaries() {
        let key = event(1, 42, 1);
        let report = event(EV_SYN, SYN_REPORT, 2);
        let abs = event(EV_ABS, 0, 3);
        let next_report = event(EV_SYN, SYN_REPORT, 4);
        let (_, output) = assemble(Assembly::default(), &[key, report, abs, next_report]);
        assert_eq!(output, [frame(&[key], report), frame(&[abs], next_report)]);
    }

    #[test]
    fn partial_frame_survives_across_reads() {
        let key = event(1, 42, 1);
        let report = event(EV_SYN, SYN_REPORT, 2);
        let (state, output) = assemble(Assembly::default(), &[key]);
        assert!(output.is_empty());
        let (_, output) = assemble(state, &[report]);
        assert_eq!(output, [frame(&[key], report)]);
    }

    #[test]
    fn empty_report_preserves_the_frame_boundary() {
        let report = event(EV_SYN, SYN_REPORT, 1);
        let (_, output) = assemble(Assembly::default(), &[report]);
        assert_eq!(output, [frame(&[], report)]);
    }

    #[test]
    fn mid_frame_overrun_discards_pending_and_trailing_records_across_reads() {
        let pending = event(1, 42, 1);
        let dropped = event(EV_SYN, SYN_DROPPED, 2);
        let discarded = event(4, 4, 3);
        let boundary = event(EV_SYN, SYN_REPORT, 4);
        let fresh = event(EV_ABS, 0, 5);
        let report = event(EV_SYN, SYN_REPORT, 6);

        let (state, output) = assemble(Assembly::default(), &[pending, dropped, discarded]);
        assert!(output.is_empty());
        let (_, output) = assemble(state, &[discarded, boundary, fresh, report]);
        assert_eq!(
            output,
            [
                StreamItem::Overrun { discarded: 5 },
                frame(&[fresh], report)
            ]
        );
    }

    #[test]
    fn initial_overrun_reports_at_the_next_boundary() {
        let dropped = event(EV_SYN, SYN_DROPPED, 1);
        let boundary = event(EV_SYN, SYN_REPORT, 2);
        let (_, output) = assemble(Assembly::default(), &[dropped, boundary]);
        assert_eq!(output, [StreamItem::Overrun { discarded: 2 }]);
    }
    #[test]
    fn hangup_discards_partial_frame_and_stays_ended() {
        use std::os::unix::net::UnixStream;

        let (stream, peer) = UnixStream::pair().unwrap();
        let mut reader = Reader {
            fd: stream.into(),
            access: Access::Shared,
            assembly: Assembly {
                pending: vec![event(1, 42, 1)],
                discarded: None,
            },
            ended: false,
        };
        drop(peer);
        assert_eq!(reader.read().unwrap(), ReadOutcome::End);
        assert!(reader.assembly.pending.is_empty());
        assert_eq!(reader.read().unwrap(), ReadOutcome::End);
    }
}
