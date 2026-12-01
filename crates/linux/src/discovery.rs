use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fmt, fs, io,
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
};

use gamepad_capture::{AxisRange, Provenance};
use gamepad_capture_sys::{self as sys, IoctlError};
use rustix::{
    fs::{FileType, fstat, major, minor},
    io::Errno,
};

use crate::{
    EV_ABS, EV_KEY,
    reader::{MAX_AXIS, open_node},
};

pub(crate) const INPUT: &str = "/dev/input";
const SYSFS: &str = "/sys";
const BUS_VIRTUAL: u16 = 0x06;
const MAX_EVENT_TYPE: u16 = 0x1f;
const MAX_KEY: u16 = 0x2ff;

/// Evidence read from one Linux event endpoint.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Device {
    pub event_node: PathBuf,
    pub sysfs_path: PathBuf,
    pub bus_type: u16,
    pub vendor_id: u16,
    pub product_id: u16,
    pub version: u16,
    pub name: String,
    pub unique_id: Option<String>,
    pub physical_path: Option<String>,
    pub driver: Option<String>,
    pub provenance: Provenance,
    pub event_types: Vec<u16>,
    pub keys: Vec<u16>,
    pub axes: Vec<u16>,
    pub axis_ranges: BTreeMap<u16, AxisRange>,
}

/// Inventory and per-endpoint issues from one scan.
#[derive(Debug, Default)]
pub struct Discovery {
    pub devices: Vec<Device>,
    pub issues: Vec<DiscoveryIssue>,
}

/// A single endpoint could not be described.
#[derive(Debug)]
pub struct DiscoveryIssue {
    pub event_node: PathBuf,
    pub error: DiscoveryError,
}

/// An endpoint could not be resolved or queried.
#[derive(Debug)]
pub enum DiscoveryError {
    Sysfs(io::Error),
    Node(Errno),
    Ioctl(IoctlError),
    NodeChanged,
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sysfs(error) => write!(f, "read evdev sysfs evidence: {error}"),
            Self::Node(error) => write!(f, "inspect event node: {error}"),
            Self::Ioctl(error) => error.fmt(f),
            Self::NodeChanged => f.write_str("event node changed during discovery"),
        }
    }
}

impl std::error::Error for DiscoveryError {}

/// Scan Linux event endpoints. Physical, virtual and unknown sources are
/// all reported, with failures isolated to the endpoint that produced them.
///
/// # Errors
/// Returns an I/O error if the sysfs event class cannot be enumerated.
pub fn discover() -> io::Result<Discovery> {
    let sysfs = Path::new(SYSFS);
    let mut result = Discovery::default();
    for name in event_names(sysfs)? {
        let event_node = Path::new(INPUT).join(name);
        match probe(&event_node) {
            Ok(device) => result.devices.push(device),
            Err(error) => result.issues.push(DiscoveryIssue { event_node, error }),
        }
    }
    Ok(result)
}

pub(crate) fn is_event_name(name: &OsStr) -> bool {
    name.as_bytes()
        .strip_prefix(b"event")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.iter().all(u8::is_ascii_digit))
}

fn event_names(sysfs: &Path) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(sysfs.join("class/input"))? {
        let name = entry?.file_name();
        if is_event_name(&name) {
            names.push(name);
        }
    }
    names.sort_unstable();
    Ok(names)
}

struct SysfsEvidence {
    path: PathBuf,
    dev_number: (u32, u32),
    driver: Option<String>,
    has_bus: bool,
}

impl SysfsEvidence {
    fn read(sysfs: &Path, name: &OsStr) -> io::Result<Self> {
        let path = sysfs.join("class/input").join(name).canonicalize()?;
        let numbers = fs::read_to_string(path.join("dev"))?;
        let dev_number = numbers
            .trim()
            .split_once(':')
            .and_then(|(major, minor)| Some((major.parse().ok()?, minor.parse().ok()?)))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid evdev major/minor")
            })?;

        let devices = sysfs.join("devices");
        let parents = path
            .ancestors()
            .take_while(|ancestor| ancestor.starts_with(&devices));
        let driver = parents
            .clone()
            .find_map(|ancestor| ancestor.join("driver").canonicalize().ok())
            .and_then(|driver| {
                driver
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            });
        let bus = sysfs.join("bus");
        let has_bus = parents
            .filter_map(|ancestor| ancestor.join("subsystem").canonicalize().ok())
            .any(|subsystem| subsystem.starts_with(&bus));
        Ok(Self {
            path,
            dev_number,
            driver,
            has_bus,
        })
    }
}

fn provenance(sysfs: &Path, canonical: &Path, bus_type: u16, has_bus: bool) -> Provenance {
    if bus_type == BUS_VIRTUAL || canonical.starts_with(sysfs.join("devices/virtual")) {
        Provenance::Virtual
    } else if has_bus {
        Provenance::Physical
    } else {
        Provenance::Unknown
    }
}

fn optional_string(value: Result<String, IoctlError>) -> Result<Option<String>, IoctlError> {
    match value {
        Ok(value) => Ok((!value.trim().is_empty()).then_some(value)),
        Err(error) if error.errno() == Some(Errno::NOENT) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn probe(event_node: &Path) -> Result<Device, DiscoveryError> {
    let name = event_node.file_name().ok_or(DiscoveryError::NodeChanged)?;
    let sysfs = Path::new(SYSFS);
    let evidence = SysfsEvidence::read(sysfs, name).map_err(DiscoveryError::Sysfs)?;
    let fd = open_node(event_node).map_err(DiscoveryError::Node)?;
    let stat = fstat(&fd).map_err(DiscoveryError::Node)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::CharacterDevice
        || (major(stat.st_rdev), minor(stat.st_rdev)) != evidence.dev_number
        || sysfs
            .join("class/input")
            .join(name)
            .canonicalize()
            .ok()
            .as_ref()
            != Some(&evidence.path)
    {
        return Err(DiscoveryError::NodeChanged);
    }
    describe(event_node, evidence, fd.as_fd()).map_err(DiscoveryError::Ioctl)
}

fn describe(
    event_node: &Path,
    evidence: SysfsEvidence,
    fd: std::os::fd::BorrowedFd<'_>,
) -> Result<Device, IoctlError> {
    let id = sys::id(fd)?;
    let types = sys::event_bits(fd, 0)?;
    let controls = |kind, last| -> Result<Vec<u16>, IoctlError> {
        if !types.contains(kind) {
            return Ok(Vec::new());
        }
        let bits = sys::event_bits(fd, kind)?;
        Ok((0..=last).filter(|&code| bits.contains(code)).collect())
    };
    let origin = provenance(
        Path::new(SYSFS),
        &evidence.path,
        id.bustype,
        evidence.has_bus,
    );
    let axes = controls(EV_ABS, MAX_AXIS)?;
    let mut axis_ranges = BTreeMap::new();
    for &code in &axes {
        let info = sys::absolute_info(fd, code)?;
        axis_ranges.insert(
            code,
            AxisRange {
                minimum: info.minimum,
                maximum: info.maximum,
                fuzz: info.fuzz,
                flat: info.flat,
                resolution: info.resolution,
            },
        );
    }
    Ok(Device {
        event_node: event_node.to_path_buf(),
        sysfs_path: evidence.path,
        bus_type: id.bustype,
        vendor_id: id.vendor,
        product_id: id.product,
        version: id.version,
        name: sys::name(fd)?,
        unique_id: optional_string(sys::unique_id(fd))?,
        physical_path: optional_string(sys::physical_location(fd))?,
        driver: evidence.driver,
        provenance: origin,
        event_types: (0..=MAX_EVENT_TYPE)
            .filter(|&code| types.contains(code))
            .collect(),
        keys: controls(EV_KEY, MAX_KEY)?,
        axes,
        axis_ranges,
    })
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::symlink,
        sync::atomic::{AtomicU32, Ordering},
    };

    use super::*;

    #[test]
    fn provenance_requires_topology_or_virtual_bus_evidence() {
        let sysfs = Path::new("/synthetic/sys");
        let virtual_path = sysfs.join("devices/virtual/input/input-test/event0");
        let physical_path = sysfs.join("devices/platform/test/input/input-test/event0");
        let unrelated = sysfs.join("devices/virtual-looking/input-test/event0");
        assert_eq!(
            provenance(sysfs, &virtual_path, 3, true),
            Provenance::Virtual
        );
        assert_eq!(
            provenance(sysfs, &physical_path, BUS_VIRTUAL, true),
            Provenance::Virtual
        );
        assert_eq!(
            provenance(sysfs, &physical_path, 3, true),
            Provenance::Physical
        );
        assert_eq!(provenance(sysfs, &unrelated, 3, false), Provenance::Unknown);
    }

    struct Tree(PathBuf);

    impl Tree {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
            fs::create_dir_all(&target).unwrap();
            loop {
                let path = target.join(format!(
                    "gamepad-capture-fake-sysfs-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path.canonicalize().unwrap()),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("create temporary sysfs tree: {error}"),
                }
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn discovery_parses_event_links_device_numbers_and_ancestor_driver() {
        let root = Tree::new();
        let sysfs = &root.0;
        let class = sysfs.join("class/input");
        let parent = sysfs.join("devices/platform/synthetic");
        let endpoint = parent.join("input/input-test/event0");
        let bus = sysfs.join("bus/platform");
        let driver = bus.join("drivers/synthetic-driver");
        for directory in [&class, &endpoint, &driver] {
            fs::create_dir_all(directory).unwrap();
        }
        symlink(&endpoint, class.join("event0")).unwrap();
        symlink(&endpoint, class.join("js0")).unwrap();
        symlink(&bus, parent.join("subsystem")).unwrap();
        symlink(&driver, parent.join("driver")).unwrap();
        fs::write(endpoint.join("dev"), "13:64\n").unwrap();

        assert_eq!(event_names(sysfs).unwrap(), [OsStr::new("event0")]);
        let evidence = SysfsEvidence::read(sysfs, OsStr::new("event0")).unwrap();
        assert_eq!(evidence.path, endpoint);
        assert_eq!(evidence.dev_number, (13, 64));
        assert_eq!(evidence.driver.as_deref(), Some("synthetic-driver"));
        assert!(evidence.has_bus);
        fs::write(endpoint.join("dev"), "incomplete").unwrap();
        assert!(matches!(
            SysfsEvidence::read(sysfs, OsStr::new("event0")),
            Err(error) if error.kind() == io::ErrorKind::InvalidData
        ));
    }
}
