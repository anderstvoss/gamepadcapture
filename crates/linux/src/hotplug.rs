use std::{
    ffi::{OsStr, OsString},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags},
    io::Errno,
};

use crate::{
    Device, Discovery, DiscoveryError, DiscoveryIssue, discover,
    discovery::{INPUT, is_event_name, probe},
};

const RETRY_LIMIT: Duration = Duration::from_millis(150);
const RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// A change to the evdev inventory.
#[derive(Debug)]
pub enum HotplugEvent {
    Created(Device),
    Changed(Device),
    Removed(PathBuf),
    ProbeFailed(DiscoveryIssue),
    /// A full replacement inventory following an inotify queue overflow.
    Rescan(Discovery),
}

/// Nonblocking inotify monitor for Linux event nodes.
/// Its borrowed fd can be registered with a caller's poll or epoll loop.
pub struct Hotplug(OwnedFd);

impl Hotplug {
    /// Begin watching evdev node creation, deletion, and attribute changes.
    ///
    /// # Errors
    /// Returns the kernel error if inotify setup fails.
    pub fn new() -> io::Result<Self> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        inotify::add_watch(
            &fd,
            INPUT,
            WatchFlags::CREATE
                | WatchFlags::DELETE
                | WatchFlags::ATTRIB
                | WatchFlags::DELETE_SELF
                | WatchFlags::MOVE_SELF
                | WatchFlags::ONLYDIR,
        )?;
        Ok(Self(fd))
    }

    /// Drain currently queued notifications. A newly created node's open
    /// retries permission failures every 10 ms for up to 150 ms while udev
    /// applies permissions. Overflow replaces queued changes with a full scan.
    ///
    /// # Errors
    /// Returns an error if the watch is lost, inotify fails, or enumeration
    /// after an overflow fails.
    pub fn drain(&mut self) -> io::Result<Vec<HotplugEvent>> {
        let mut bytes = [MaybeUninit::uninit(); 4096];
        let mut reader = inotify::Reader::new(&self.0, &mut bytes);
        let mut notifications = Vec::<(ReadFlags, OsString)>::new();
        let mut overflow = false;
        loop {
            let event = match reader.next() {
                Ok(event) => event,
                Err(Errno::AGAIN) => break,
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            };
            let flags = event.events();
            if flags.intersects(ReadFlags::IGNORED | ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF)
            {
                return Err(io::Error::other("evdev inotify watch was lost"));
            }
            if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                overflow = true;
                notifications.clear();
            }
            if !overflow {
                if let Some(name) = event
                    .file_name()
                    .map(|name| OsStr::from_bytes(name.to_bytes()))
                    .filter(|name| is_event_name(name))
                {
                    notifications.push((flags, name.to_os_string()));
                }
            }
        }
        if overflow {
            return Ok(vec![HotplugEvent::Rescan(discover()?)]);
        }
        Ok(notifications
            .into_iter()
            .map(|(flags, name)| {
                let path = Path::new(INPUT).join(name);
                if flags.contains(ReadFlags::DELETE) {
                    return HotplugEvent::Removed(path);
                }
                let created = flags.contains(ReadFlags::CREATE);
                let device = if created {
                    probe_created(&path)
                } else {
                    probe(&path)
                };
                match device {
                    Ok(device) if created => HotplugEvent::Created(device),
                    Ok(device) => HotplugEvent::Changed(device),
                    Err(error) => HotplugEvent::ProbeFailed(DiscoveryIssue {
                        event_node: path,
                        error,
                    }),
                }
            })
            .collect())
    }
}

fn probe_created(path: &Path) -> Result<Device, DiscoveryError> {
    let deadline = Instant::now() + RETRY_LIMIT;
    loop {
        match probe(path) {
            Err(DiscoveryError::Node(Errno::ACCESS)) if Instant::now() < deadline => {
                thread::sleep(
                    RETRY_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            result => return result,
        }
    }
}

impl AsFd for Hotplug {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
