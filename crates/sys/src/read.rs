use std::{fmt, mem::MaybeUninit, os::fd::BorrowedFd, slice};

use libc_event::input_event;
use rustix::io::{self, Errno};

const CAPACITY: usize = 64;

/// A decoded Linux input record with an explicitly sized timestamp.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputRecord {
    pub seconds: i64,
    pub nanoseconds: u32,
    pub event_type: u16,
    pub code: u16,
    pub value: i32,
}

/// Failure to read or interpret a whole native input record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventReadError {
    Kernel(Errno),
    PartialEvent,
    InvalidTimestamp,
}

impl fmt::Display for EventReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Kernel(errno) => write!(f, "evdev read: {errno}"),
            Self::PartialEvent => f.write_str("evdev read ended inside an input_event"),
            Self::InvalidTimestamp => f.write_str("invalid input_event timestamp"),
        }
    }
}

impl std::error::Error for EventReadError {}

/// Read one bounded batch of native evdev records. An empty batch means EOF.
///
/// # Errors
/// Returns the kernel errno, including `EAGAIN` when a nonblocking descriptor
/// has no data, or an error if the byte count splits a native record. Individual
/// records may report an invalid fractional timestamp.
pub fn read_input_events(
    fd: BorrowedFd<'_>,
) -> Result<impl Iterator<Item = Result<InputRecord, EventReadError>> + use<>, EventReadError> {
    let mut records = [MaybeUninit::<input_event>::uninit(); CAPACITY];
    // SAFETY: The array owns this entire writable range. Using MaybeUninit
    // bytes permits the syscall to initialize it and leaves padding opaque.
    let bytes = unsafe {
        slice::from_raw_parts_mut(
            records.as_mut_ptr().cast::<MaybeUninit<u8>>(),
            size_of_val(&records),
        )
    };
    let (initialized, _) = io::read(fd, bytes).map_err(EventReadError::Kernel)?;
    let count = event_count(initialized.len())?;
    Ok(records.into_iter().take(count).map(|record| {
        // SAFETY: Only complete, initialized input_event records are visited.
        // Its fields are integers and its padding requires no validation.
        decode(unsafe { record.assume_init() })
    }))
}

fn event_count(bytes: usize) -> Result<usize, EventReadError> {
    let size = size_of::<input_event>();
    if bytes % size == 0 {
        Ok(bytes / size)
    } else {
        Err(EventReadError::PartialEvent)
    }
}

fn decode(record: input_event) -> Result<InputRecord, EventReadError> {
    let microseconds = u32::try_from(record.input_event_usec)
        .ok()
        .filter(|value| *value < 1_000_000)
        .ok_or(EventReadError::InvalidTimestamp)?;
    // The binding uses a signed or unsigned integer of at most 64 bits.
    // Use Into so widening 32-bit fields and retaining 64-bit fields agree.
    Ok(InputRecord {
        seconds: widen_seconds(record.input_event_sec),
        nanoseconds: microseconds * 1_000,
        event_type: record.type_,
        code: record.code,
        value: record.value,
    })
}

fn widen_seconds(value: impl Into<i64>) -> i64 {
    value.into()
}

#[cfg(test)]
mod tests {
    use std::{io::Write, os::fd::AsFd, os::unix::net::UnixStream};

    use super::*;

    #[test]
    fn short_read_fails_without_decoding_a_partial_event() {
        let (mut writer, reader) = UnixStream::pair().unwrap();
        writer.write_all(&[0]).unwrap();
        assert!(matches!(
            read_input_events(reader.as_fd()),
            Err(EventReadError::PartialEvent)
        ));
        assert_eq!(event_count(2 * size_of::<input_event>()), Ok(2));
    }

    #[test]
    fn native_event_timestamp_is_converted_without_changing_codes() {
        // SAFETY: input_event fields are integers and allow a zero value.
        let mut record: input_event = unsafe { std::mem::zeroed() };
        record.input_event_sec = 42;
        record.input_event_usec = 123_456;
        record.type_ = 4;
        record.code = 5;
        record.value = -12;
        assert_eq!(
            decode(record),
            Ok(InputRecord {
                seconds: 42,
                nanoseconds: 123_456_000,
                event_type: 4,
                code: 5,
                value: -12,
            })
        );
        record.input_event_usec = 1_000_000;
        assert_eq!(decode(record), Err(EventReadError::InvalidTimestamp));
    }
}
