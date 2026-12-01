#![cfg(all(target_os = "linux", feature = "live"))]

use std::{os::fd::AsFd, thread, time::Instant};

use gamepad_capture::{Provenance, Timestamp};
use gamepad_capture_linux::{
    Access, Hotplug, HotplugEvent, OpenError, ReadOutcome, Reader, StreamItem, discover,
};
use rustix::{
    io::Errno,
    time::{ClockId, clock_gettime},
};

#[path = "../../../tests/support/vg_driver.rs"]
mod vg_driver;
use vg_driver::{Driver, POLL_INTERVAL, WAIT};

const EV_KEY: u16 = 1;
const BTN_SOUTH: u16 = 304;
const ABS_LEFT_TRIGGER: u16 = 2;

fn until<T>(mut ready: impl FnMut() -> Option<T>, reason: &str) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "{reason}");
        thread::sleep(POLL_INTERVAL);
    }
}

fn assert_press_and_release(reader: &mut Reader) {
    let mut edges = Vec::new();
    until(
        || {
            let items = match reader.read().expect("read evdev frames") {
                ReadOutcome::Items(items) => items,
                ReadOutcome::Idle => return None,
                ReadOutcome::End => panic!("pad disappeared while playing inputs"),
            };
            let now = clock_gettime(ClockId::Monotonic);
            let upper = Timestamp {
                seconds: now.tv_sec,
                nanoseconds: u32::try_from(now.tv_nsec).unwrap(),
            };
            for item in items {
                if let StreamItem::Frame(frame) = item {
                    assert!(frame.kernel_time <= upper);
                    let mut events = frame
                        .events
                        .iter()
                        .filter(|event| event.event_type == EV_KEY && event.code == BTN_SOUTH);
                    if let Some(event) = events.next() {
                        assert!(
                            events.next().is_none(),
                            "press and release must occupy separate frames"
                        );
                        assert!(event.kernel_time <= frame.kernel_time);
                        edges.push((event.value, frame.kernel_time));
                    }
                }
            }
            (edges.len() >= 2).then_some(())
        },
        "timed out waiting for two native frames",
    );
    assert_eq!(
        edges.iter().map(|entry| entry.0).collect::<Vec<_>>(),
        [1, 0]
    );
    assert!(edges[0].1 <= edges[1].1, "kernel timestamps went backwards");
}

#[test]
#[ignore = "requires GC_VG_DRIVER and access to virtual input devices"]
fn discovers_grabs_reads_frames_and_observes_unplug() {
    let mut hotplug = Hotplug::new().expect("watch the evdev node directory");
    let _watch_fd = hotplug.as_fd();
    let (mut driver, node) = Driver::start();
    let discovered = until(
        || {
            hotplug
                .drain()
                .expect("read hotplug notifications")
                .into_iter()
                .find_map(|event| match event {
                    HotplugEvent::Created(device) if device.event_node == node.event_node => {
                        Some(device)
                    }
                    HotplugEvent::ProbeFailed(issue) if issue.event_node == node.event_node => {
                        panic!("failed to probe synthetic pad: {}", issue.error);
                    }
                    _ => None,
                })
        },
        "inotify did not report a ready virtual pad",
    );
    assert_eq!(discovered.sysfs_path, node.sysfs_path);
    assert_eq!(discovered.provenance, Provenance::Virtual);
    // Model identifiers from the pinned vg synthetic Xbox Series realization.
    assert_eq!(
        (discovered.vendor_id, discovered.product_id),
        (0x045e, 0x0b12)
    );
    let scan = discover().expect("scan sysfs");
    let current = scan
        .devices
        .iter()
        .find(|device| device.sysfs_path == node.sysfs_path)
        .expect("full scan contains the virtual pad");
    assert_eq!(current, &discovered);
    assert!(current.keys.contains(&BTN_SOUTH));
    assert!(current.axes.contains(&ABS_LEFT_TRIGGER));

    let mut reader = Reader::open(&current.event_node, Access::Exclusive).expect("acquire grab");
    assert_eq!(reader.access(), Access::Exclusive);
    assert!(matches!(
        Reader::open(&current.event_node, Access::Exclusive),
        Err(OpenError::Grab(error)) if error.errno() == Some(Errno::BUSY)
    ));
    drop(reader);
    reader = Reader::open(&current.event_node, Access::Exclusive).expect("reacquire after drop");
    driver.send(r#"[{"type":"frame","buttons":["a"]},{"type":"frame"}]"#);
    assert_press_and_release(&mut reader);

    driver.send(r#"[{"type":"unplug"}]"#);
    let (status, stderr) = driver.finish();
    assert!(status.success(), "{stderr}");
    until(
        || (reader.read().expect("observe end") == ReadOutcome::End).then_some(()),
        "unplug did not end the source",
    );
    until(
        || {
            hotplug
                .drain()
                .expect("read delete notification")
                .into_iter()
                .find_map(|event| match event {
                    HotplugEvent::Removed(path) if path == node.event_node => Some(()),
                    _ => None,
                })
        },
        "inotify did not report deletion",
    );
    node.assert_removed();
}

#[test]
#[ignore = "requires GC_VG_DRIVER and access to virtual input devices"]
fn snapshot_samples_held_trigger_before_the_first_read() {
    let (mut driver, node) = Driver::start();
    driver.send(r#"[{"type":"frame","triggers":[731,0]}]"#);
    let reader = until(
        || match Reader::open(&node.event_node, Access::Shared) {
            Ok(reader) => Some(reader),
            Err(OpenError::Io(Errno::ACCESS)) => None,
            Err(error) => panic!("open test pad: {error}"),
        },
        "virtual pad did not become readable",
    );
    assert_eq!(reader.access(), Access::Shared);
    until(
        || {
            let state = reader.snapshot().expect("sample state without reading");
            assert_eq!(state.axes.len(), 8);
            (state.axes.get(&ABS_LEFT_TRIGGER) == Some(&731)).then_some(())
        },
        "held trigger never appeared in the snapshot",
    );
    let (status, stderr) = driver.finish();
    assert!(status.success(), "{stderr}");
    node.assert_removed();
}
