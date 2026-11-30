#![cfg(all(target_os = "linux", feature = "live"))]

use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    os::fd::{AsFd, OwnedFd},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use gamepad_capture_sys as evdev;
use rustix::{
    fs::{Mode, OFlags, open},
    io::Errno,
};
use serde::Deserialize;

const WAIT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const BTN_SOUTH: u16 = 304;
const ABS_Z: u16 = 2;

// Native evdev key codes advertised by the pinned Xbox Series realization.
// The D-pad is two hat axes and Share is KEY_RECORD.
const BUTTONS: [u16; 12] = [304, 305, 307, 308, 310, 311, 314, 315, 316, 167, 317, 318];
const STICKS: [u16; 4] = [0, 1, 3, 4];
const TRIGGERS: [u16; 2] = [ABS_Z, 5];
const HATS: [u16; 2] = [16, 17];

#[derive(Deserialize)]
struct Node {
    event_node: PathBuf,
    sysfs_path: PathBuf,
}

impl Node {
    fn open(&self) -> OwnedFd {
        let name = self.event_node.file_name().expect("announced event name");
        let deadline = Instant::now() + WAIT;
        loop {
            let current = Path::new("/sys/class/input").join(name).canonicalize();
            assert_eq!(
                current.ok().as_deref(),
                Some(self.sysfs_path.as_path()),
                "announced event node must belong to the launched pad"
            );
            match open(
                &self.event_node,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            ) {
                Ok(fd) => return fd,
                Err(Errno::ACCESS) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
                Err(error) => panic!("could not open the virtual pad for reading: {error}"),
            }
        }
    }

    fn assert_removed(&self) {
        let deadline = Instant::now() + WAIT;
        while self.sysfs_path.exists() && Instant::now() < deadline {
            thread::sleep(POLL_INTERVAL);
        }
        assert!(!self.sysfs_path.exists(), "test pad remained in sysfs");
    }
}

struct Driver(Child);

impl Driver {
    fn start() -> (Self, Node) {
        let binary = env::var_os("GC_VG_DRIVER")
            .filter(|path| !path.is_empty())
            .expect("set GC_VG_DRIVER to the built tools/vg-driver binary");
        let child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the vg-driver executable");
        let mut driver = Self(child);
        let stdout = driver.0.stdout.take().expect("vg-driver stdout pipe");
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut line = String::new();
            let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
            let _ = sender.send(result);
        });
        let line = receiver
            .recv_timeout(WAIT)
            .expect("vg-driver must announce its event node within the startup timeout")
            .expect("read the vg-driver announcement");
        if line.is_empty() {
            let (status, stderr) = driver.finish();
            panic!("vg-driver exited before announcing a pad ({status}): {stderr}");
        }
        let node: Node = serde_json::from_str(&line).expect("valid vg-driver announcement");
        assert_eq!(node.event_node.parent(), Some(Path::new("/dev/input")));
        assert!(node.sysfs_path.starts_with("/sys/devices/virtual/input"));
        (driver, node)
    }

    fn send(&mut self, script: &str) {
        let input = self.0.stdin.as_mut().expect("vg-driver stdin pipe");
        writeln!(input, "{script}").expect("send the vg-driver script");
        input.flush().expect("flush the vg-driver script");
    }

    fn finish(mut self) -> (ExitStatus, String) {
        drop(self.0.stdin.take());
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = self.0.try_wait().expect("wait for vg-driver") {
                break status;
            }
            assert!(Instant::now() < deadline, "vg-driver did not exit in time");
            thread::sleep(POLL_INTERVAL);
        };
        let mut stderr = String::new();
        self.0
            .stderr
            .take()
            .expect("vg-driver stderr pipe")
            .read_to_string(&mut stderr)
            .expect("read vg-driver stderr");
        (status, stderr)
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn expect_optional_string(evidence: &Result<String, evdev::IoctlError>) {
    if let Err(error) = evidence {
        assert_eq!(error.errno(), Some(Errno::NOENT));
    }
}

#[test]
#[ignore = "requires GC_VG_DRIVER and access to virtual input devices"]
fn queries_capabilities_and_enforces_exclusive_grabs() {
    let (mut driver, node) = Driver::start();
    let file = node.open();
    let fd = file.as_fd();
    let id = evdev::id(fd).expect("EVIOCGID");
    assert_ne!(id.bustype, 0);
    assert_ne!(id.vendor, 0);
    assert_ne!(id.product, 0);
    assert_ne!(id.version, 0);
    assert!(evdev::version(fd).expect("EVIOCGVERSION") > 0);
    assert!(!evdev::name(fd).expect("EVIOCGNAME").is_empty());
    expect_optional_string(&evdev::physical_location(fd));
    expect_optional_string(&evdev::unique_id(fd));
    let _properties = evdev::properties(fd).expect("EVIOCGPROP");

    let events = evdev::event_bits(fd, 0).expect("EVIOCGBIT event types");
    assert!(events.contains(EV_KEY));
    assert!(events.contains(EV_ABS));
    let buttons = evdev::event_bits(fd, EV_KEY).expect("EVIOCGBIT buttons");
    let axis_capabilities = evdev::event_bits(fd, EV_ABS).expect("EVIOCGBIT axes");
    let pressed = evdev::key_state(fd).expect("EVIOCGKEY");
    for code in BUTTONS {
        assert!(buttons.contains(code), "missing key capability {code}");
        assert!(!pressed.contains(code), "key {code} started pressed");
    }
    for (codes, range) in [
        (&STICKS[..], (i32::from(i16::MIN), i32::from(i16::MAX))),
        (&TRIGGERS[..], (0, 1023)),
        (&HATS[..], (-1, 1)),
    ] {
        for &code in codes {
            assert!(
                axis_capabilities.contains(code),
                "missing axis capability {code}"
            );
            let axis = evdev::absolute_info(fd, code).expect("EVIOCGABS");
            assert_eq!((axis.minimum, axis.maximum), range, "axis {code}");
        }
    }

    evdev::set_clock_id(fd, libc::CLOCK_MONOTONIC).expect("EVIOCSCLOCKID");
    evdev::set_grab(fd, true).expect("EVIOCGRAB acquire");
    let contender = node.open();
    let busy = evdev::set_grab(contender.as_fd(), true).unwrap_err();
    assert_eq!(busy.errno(), Some(Errno::BUSY));
    evdev::set_grab(fd, false).expect("EVIOCGRAB release");
    evdev::set_grab(contender.as_fd(), true).expect("contender acquires after release");
    evdev::set_grab(contender.as_fd(), false).expect("contender releases");

    driver.send(r#"[{"type":"sleep","ms":1},{"type":"unplug"}]"#);
    let (status, stderr) = driver.finish();
    assert!(status.success(), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    node.assert_removed();
}

#[test]
#[ignore = "requires GC_VG_DRIVER and access to virtual input devices"]
fn reads_held_levels_before_reading_events() {
    let (mut driver, node) = Driver::start();
    let file = node.open();
    let fd = file.as_fd();
    assert_eq!(evdev::absolute_info(fd, ABS_Z).unwrap().value, 0);
    assert!(!evdev::key_state(fd).unwrap().contains(BTN_SOUTH));

    driver.send(r#"[{"type":"frame","buttons":["a"],"triggers":[731,0]}]"#);
    let deadline = Instant::now() + WAIT;
    loop {
        let left_trigger = evdev::absolute_info(fd, ABS_Z).unwrap().value;
        let south_pressed = evdev::key_state(fd).unwrap().contains(BTN_SOUTH);
        if left_trigger == 731 && south_pressed {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "did not observe held levels: left trigger {left_trigger}, south button {south_pressed}"
        );
        thread::sleep(POLL_INTERVAL);
    }

    let (status, stderr) = driver.finish();
    assert!(status.success(), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    node.assert_removed();
}

#[test]
#[ignore = "requires GC_VG_DRIVER and access to virtual input devices"]
fn rejected_script_removes_its_pad() {
    let (mut driver, node) = Driver::start();
    driver.send(r#"[{"type":"frame","triggers":[1024,0]}]"#);
    let (status, stderr) = driver.finish();
    assert!(!status.success());
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("vg-driver: "), "{stderr}");
    node.assert_removed();
}
