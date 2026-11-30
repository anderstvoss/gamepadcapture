//! Linux evdev ioctls for borrowed event-device descriptors.
//!
//! Rustix supplies the target's ioctl encoding and borrowed descriptor API,
//! matching the Linux backend. The kernel structures use libc's UAPI types.

#![cfg(target_os = "linux")]

use std::{
    ffi::CStr,
    fmt,
    mem::{offset_of, size_of},
    os::fd::BorrowedFd,
};

use libc::{c_int, c_ulong, input_absinfo, input_id};
use rustix::{
    io::{Errno, Result as KernelResult},
    ioctl::{self, IntegerSetter, Ioctl, IoctlOutput, Opcode, Setter, opcode},
};

const GROUP: u8 = b'E';
const VERSION: u8 = 0x01;
const ID: u8 = 0x02;
const NAME: u8 = 0x06;
const PHYS: u8 = 0x07;
const UNIQ: u8 = 0x08;
const PROP: u8 = 0x09;
const KEY: u8 = 0x18;
const BIT: u8 = 0x20;
const ABS: u8 = 0x40;
const GRAB: Opcode = opcode::write::<c_int>(GROUP, 0x90);
const CLOCK_ID: Opcode = opcode::write::<c_int>(GROUP, 0xa0);

// linux/input.h defines input_id as four __u16s and input_absinfo as six __s32s.
const _: () = {
    assert!(size_of::<input_id>() == size_of::<[u16; 4]>());
    assert!(offset_of!(input_id, version) == size_of::<[u16; 3]>());
    assert!(size_of::<input_absinfo>() == size_of::<[i32; 6]>());
    assert!(offset_of!(input_absinfo, resolution) == size_of::<[i32; 5]>());
    assert!(size_of::<libc::clockid_t>() == size_of::<c_int>());
};

const MAX_EVENT_TYPE: u8 = 0x1f;
const MAX_ABS_CODE: u8 = 0x3f;
const KEY_COUNT: usize = 0x300; // KEY_CNT in linux/input-event-codes.h.
const WORD_BITS: usize = c_ulong::BITS as usize;
const BITMAP_WORDS: usize = KEY_COUNT.div_ceil(WORD_BITS);
const STRING_BYTES: usize = 1024;

type BitmapWords = [c_ulong; BITMAP_WORDS];

/// Failure to query or configure an evdev descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum IoctlError {
    /// Kernel failure with its original errno and the request that failed.
    Kernel { request: &'static str, errno: Errno },
    /// Event type lies outside the evdev request-number range.
    InvalidEventType(u16),
    /// Axis code lies outside the evdev request-number range.
    InvalidAxis(u16),
    /// The string did not fit with its NUL terminator.
    UnterminatedString { request: &'static str },
}

impl IoctlError {
    /// The original errno for an ioctl failure.
    #[must_use]
    pub const fn errno(self) -> Option<Errno> {
        match self {
            Self::Kernel { errno, .. } => Some(errno),
            _ => None,
        }
    }
}

impl fmt::Display for IoctlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Kernel { request, errno } => write!(f, "{request}: {errno}"),
            Self::InvalidEventType(code) => write!(f, "invalid evdev event type {code}"),
            Self::InvalidAxis(code) => write!(f, "invalid evdev axis code {code}"),
            Self::UnterminatedString { request } => write!(f, "{request}: missing NUL terminator"),
        }
    }
}

impl std::error::Error for IoctlError {}

fn kernel_result<T>(request: &'static str, result: KernelResult<T>) -> Result<T, IoctlError> {
    result.map_err(|errno| IoctlError::Kernel { request, errno })
}

/// Native evdev bits indexed by their kernel event, key, or property code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap(BitmapWords);

impl Bitmap {
    /// Whether the kernel set this bit. Codes outside the bitmap are clear.
    #[must_use]
    pub fn contains(&self, code: u16) -> bool {
        let code = usize::from(code);
        self.0
            .get(code / WORD_BITS)
            .is_some_and(|word| word & (1 << (code % WORD_BITS)) != 0)
    }
}

// The type of the initialized output buffer determines the encoded size.
struct ReadRequest<'a, T> {
    number: u8,
    buffer: &'a mut T,
}

// SAFETY: Only read_output constructs this request with an evdev output
// number and the corresponding initialized output type. The borrow keeps
// the entire destination writable and aligned until the syscall returns.
unsafe impl<T> Ioctl for ReadRequest<'_, T> {
    type Output = usize;
    const IS_MUTATING: bool = true;

    fn opcode(&self) -> Opcode {
        opcode::read::<T>(GROUP, self.number)
    }

    fn as_ptr(&mut self) -> *mut libc::c_void {
        std::ptr::from_mut(self.buffer).cast()
    }

    unsafe fn output_from_ptr(output: IoctlOutput, _: *mut libc::c_void) -> KernelResult<usize> {
        usize::try_from(output).map_err(|_| Errno::IO)
    }
}

/// # Safety
/// The number and buffer type must match an evdev read request. The kernel's
/// writes must preserve that type's validity and fit in the buffer.
unsafe fn read_output<T>(
    fd: BorrowedFd<'_>,
    number: u8,
    request: &'static str,
    buffer: &mut T,
) -> Result<usize, IoctlError> {
    // SAFETY: The caller supplies the buffer type required by the evdev
    // request. ReadRequest derives its encoded length from that type.
    kernel_result(request, unsafe {
        ioctl::ioctl(fd, ReadRequest { number, buffer })
    })
}

/// Read the evdev protocol version with `EVIOCGVERSION` (read, C `int`).
///
/// # Errors
/// Returns the kernel errno if the descriptor cannot answer the request.
pub fn version(fd: BorrowedFd<'_>) -> Result<i32, IoctlError> {
    let mut value: c_int = 0;
    // SAFETY: EVIOCGVERSION writes a single C int.
    unsafe { read_output(fd, VERSION, "EVIOCGVERSION", &mut value) }?;
    Ok(value)
}

/// Read the bus, vendor, product and device version with `EVIOCGID`
/// (read, `struct input_id`).
///
/// # Errors
/// Returns the kernel errno if the descriptor cannot answer the request.
pub fn id(fd: BorrowedFd<'_>) -> Result<input_id, IoctlError> {
    let mut value = input_id {
        bustype: 0,
        vendor: 0,
        product: 0,
        version: 0,
    };
    // SAFETY: EVIOCGID writes the integer fields of a libc input_id.
    unsafe { read_output(fd, ID, "EVIOCGID", &mut value) }?;
    Ok(value)
}

fn decode_string(request: &'static str, bytes: &[u8]) -> Result<String, IoctlError> {
    let value = CStr::from_bytes_until_nul(bytes)
        .map_err(|_| IoctlError::UnterminatedString { request })?;
    Ok(value.to_string_lossy().into_owned())
}

fn read_string(
    fd: BorrowedFd<'_>,
    number: u8,
    request: &'static str,
) -> Result<String, IoctlError> {
    let mut bytes = [0_u8; STRING_BYTES];
    // SAFETY: The three evdev string requests write up to the encoded
    // buffer length and report the number of bytes copied.
    let written = unsafe { read_output(fd, number, request, &mut bytes) }?;
    decode_string(request, &bytes[..written.min(bytes.len())])
}

/// Read the input name with `EVIOCGNAME` (read, 1024 bytes). Invalid UTF-8 is
/// replaced with U+FFFD.
///
/// # Errors
/// Returns the kernel errno or an error if no NUL terminator was returned.
pub fn name(fd: BorrowedFd<'_>) -> Result<String, IoctlError> {
    read_string(fd, NAME, "EVIOCGNAME")
}

/// Read the physical location with `EVIOCGPHYS` (read, 1024 bytes). Invalid
/// UTF-8 is replaced with U+FFFD.
///
/// # Errors
/// Returns the kernel errno, including `ENOENT` for absent evidence, or an
/// error if no NUL terminator was returned.
pub fn physical_location(fd: BorrowedFd<'_>) -> Result<String, IoctlError> {
    read_string(fd, PHYS, "EVIOCGPHYS")
}

/// Read the unique identifier with `EVIOCGUNIQ` (read, 1024 bytes). Invalid
/// UTF-8 is replaced with U+FFFD.
///
/// # Errors
/// Returns the kernel errno, including `ENOENT` for absent evidence, or an
/// error if no NUL terminator was returned.
pub fn unique_id(fd: BorrowedFd<'_>) -> Result<String, IoctlError> {
    read_string(fd, UNIQ, "EVIOCGUNIQ")
}

fn read_bitmap(
    fd: BorrowedFd<'_>,
    number: u8,
    request: &'static str,
) -> Result<Bitmap, IoctlError> {
    let mut words: BitmapWords = [0; BITMAP_WORDS];
    // SAFETY: All these evdev requests copy at most the encoded byte count
    // into the native-word buffer. Every bit pattern is valid for a word.
    unsafe { read_output(fd, number, request, &mut words) }?;
    Ok(Bitmap(words))
}

/// Read input properties with `EVIOCGPROP` (read, a native-word buffer
/// sized for `KEY_CNT` bits).
///
/// # Errors
/// Returns the kernel errno if the descriptor cannot answer the request.
pub fn properties(fd: BorrowedFd<'_>) -> Result<Bitmap, IoctlError> {
    read_bitmap(fd, PROP, "EVIOCGPROP")
}

/// Read capabilities with `EVIOCGBIT` (read, a native-word buffer sized
/// for `KEY_CNT` bits). Event type zero returns the supported event types.
///
/// # Errors
/// Returns an error for an out-of-range event type or the kernel errno if
/// the request fails.
pub fn event_bits(fd: BorrowedFd<'_>, event_type: u16) -> Result<Bitmap, IoctlError> {
    let event_type = u8::try_from(event_type)
        .ok()
        .filter(|code| *code <= MAX_EVENT_TYPE)
        .ok_or(IoctlError::InvalidEventType(event_type))?;
    read_bitmap(fd, BIT + event_type, "EVIOCGBIT")
}

/// Read current pressed keys with `EVIOCGKEY` (read, a native-word buffer
/// sized for `KEY_CNT` bits).
///
/// # Errors
/// Returns the kernel errno if the descriptor cannot answer the request.
pub fn key_state(fd: BorrowedFd<'_>) -> Result<Bitmap, IoctlError> {
    read_bitmap(fd, KEY, "EVIOCGKEY")
}

/// Read an absolute axis value and range with `EVIOCGABS`
/// (read, `struct input_absinfo`).
///
/// # Errors
/// Returns an error for an out-of-range axis code or the kernel errno if
/// the request fails.
pub fn absolute_info(fd: BorrowedFd<'_>, code: u16) -> Result<input_absinfo, IoctlError> {
    let axis = u8::try_from(code)
        .ok()
        .filter(|axis| *axis <= MAX_ABS_CODE)
        .ok_or(IoctlError::InvalidAxis(code))?;
    let mut value = input_absinfo {
        value: 0,
        minimum: 0,
        maximum: 0,
        fuzz: 0,
        flat: 0,
        resolution: 0,
    };
    // SAFETY: The validated axis code selects EVIOCGABS, which writes
    // the integer fields of a libc input_absinfo.
    unsafe { read_output(fd, ABS + axis, "EVIOCGABS", &mut value) }?;
    Ok(value)
}

/// Acquire or release exclusive access with `EVIOCGRAB` (write, encodes
/// the size of a C `int`). The kernel takes 1 or 0 as the argument value.
///
/// # Errors
/// Returns the kernel errno, including `EBUSY` for contention and `EINVAL`
/// when the descriptor does not own the grab it was asked to release.
pub fn set_grab(fd: BorrowedFd<'_>, grab: bool) -> Result<(), IoctlError> {
    // SAFETY: Linux evdev interprets EVIOCGRAB's argument as an integer
    // value, even though the opcode is _IOW. It never dereferences it.
    kernel_result("EVIOCGRAB", unsafe {
        ioctl::ioctl(fd, IntegerSetter::<GRAB>::new_usize(usize::from(grab)))
    })
}

/// Set the timestamp clock with `EVIOCSCLOCKID` (write, C `int`).
///
/// # Errors
/// Returns the kernel errno, including `EINVAL` for an unsupported clock.
pub fn set_clock_id(fd: BorrowedFd<'_>, clock: libc::clockid_t) -> Result<(), IoctlError> {
    // SAFETY: EVIOCSCLOCKID reads a C int from the pointer supplied by
    // Setter. The value is initialized and the kernel does not modify it.
    kernel_result("EVIOCSCLOCKID", unsafe {
        ioctl::ioctl(fd, Setter::<CLOCK_ID, c_int>::new(clock))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::ioctl::Direction;

    #[test]
    fn requests_encode_direction_number_and_buffer_size() {
        let mut id = input_id {
            bustype: 0,
            vendor: 0,
            product: 0,
            version: 0,
        };
        let id_request = ReadRequest {
            number: ID,
            buffer: &mut id,
        };
        assert_eq!(
            id_request.opcode(),
            opcode::from_components(Direction::Read, b'E', 0x02, size_of::<[u16; 4]>(),)
        );

        let mut words: BitmapWords = [0; BITMAP_WORDS];
        let abs_bits = ReadRequest {
            number: BIT + 3,
            buffer: &mut words,
        };
        assert_eq!(
            abs_bits.opcode(),
            opcode::from_components(Direction::Read, b'E', 0x23, size_of::<BitmapWords>(),)
        );
        assert_eq!(
            GRAB,
            opcode::from_components(Direction::Write, b'E', 0x90, size_of::<c_int>(),)
        );
        assert_eq!(
            CLOCK_ID,
            opcode::from_components(Direction::Write, b'E', 0xa0, size_of::<c_int>(),)
        );
    }

    #[test]
    fn bitmap_crosses_a_native_word_boundary() {
        let mut words: BitmapWords = [0; BITMAP_WORDS];
        words[0] = 1 << (WORD_BITS - 1);
        words[1] = (1 << 7) | 1;
        let bitmap = Bitmap(words);
        let boundary = u16::try_from(WORD_BITS).unwrap();
        assert!(bitmap.contains(boundary - 1));
        assert!(bitmap.contains(boundary));
        assert!(bitmap.contains(boundary + 7));
        assert!(!bitmap.contains(boundary + 6));
        assert!(!bitmap.contains(u16::MAX));
    }

    #[test]
    fn string_decoding_requires_nul_and_preserves_valid_high_bytes() {
        assert_eq!(decode_string("test", b"a\0ignored").unwrap(), "a");
        assert_eq!(decode_string("test", b"\xc3\xa9\xff\0").unwrap(), "é�");
        assert_eq!(
            decode_string("test", b"abc"),
            Err(IoctlError::UnterminatedString { request: "test" })
        );
    }

    #[test]
    fn errno_mapping_keeps_request_and_errno() {
        let error = kernel_result::<()>("EVIOCGRAB", Err(Errno::BUSY)).unwrap_err();
        assert_eq!(error.errno(), Some(Errno::BUSY));
        assert!(error.to_string().starts_with("EVIOCGRAB: "));
        assert_eq!(kernel_result("EVIOCGVERSION", Ok(7)), Ok(7));
    }
}

mod read;
pub use read::{EventReadError, InputRecord, read_input_events};
