#![cfg(all(target_os = "linux", feature = "live"))]

use std::{os::fd::AsFd, path::Path, thread, time::Instant};

use gamepad_capture::{Access, AdmitVirtual, Event, Exclude, Policy, Provenance, Session, testkit};
use gamepad_capture_linux::{Access as ReaderAccess, LinuxBackend, Reader, discover};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

#[path = "../../../tests/support/vg_driver.rs"]
mod vg_driver;
use vg_driver::{Driver, Node, POLL_INTERVAL, WAIT};

const KEY: u16 = 304;
const AXIS: u16 = 2;
type LiveSession = Session<LinuxBackend>;

fn policy(node: &Node, admit: bool) -> Policy {
    let exclude = discover()
        .unwrap()
        .devices
        .into_iter()
        .filter(|device| device.sysfs_path != node.sysfs_path)
        .map(|device| Exclude::Sysfs(device.sysfs_path))
        .collect();
    Policy {
        admit_virtual: if admit {
            AdmitVirtual::Only(vec![node.sysfs_path.clone()])
        } else {
            AdmitVirtual::Never
        },
        exclude,
        ..Policy::default()
    }
}

fn wait_for(session: &mut LiveSession, done: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + WAIT;
    let mut events = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "expected session events did not arrive"
        );
        assert!(session.wait(Some(remaining)).unwrap(), "session timed out");
        events.extend(session.drain().unwrap());
        if done(&events) {
            return events;
        }
    }
}

fn establish_held_trigger(driver: &mut Driver, node: &Node) {
    let deadline = Instant::now() + WAIT;
    let inspect = loop {
        match Reader::open(&node.event_node, ReaderAccess::Shared) {
            Ok(inspect) => break inspect,
            Err(gamepad_capture_linux::OpenError::Io(rustix::io::Errno::ACCESS))
                if Instant::now() < deadline =>
            {
                thread::sleep(POLL_INTERVAL);
            }
            Err(error) => panic!("open virtual pad for held-state confirmation: {error}"),
        }
    };
    driver.send(r#"[{"type":"frame","triggers":[731,0]}]"#);
    while inspect.snapshot().unwrap().axes.get(&AXIS) != Some(&731) {
        assert!(Instant::now() < deadline, "trigger did not become held");
        thread::sleep(POLL_INTERVAL);
    }
}

fn check_frames(session: &mut LiveSession, driver: &mut Driver, id: gamepad_capture::SourceId) {
    driver.send(r#"[{"type":"frame","buttons":["a"],"triggers":[731,0]},{"type":"frame","triggers":[731,0]}]"#);
    {
        // An outer reactor can wait on the backend fd independently.
        let mut fds = [PollFd::from_borrowed_fd(
            session.backend().as_fd(),
            PollFlags::IN,
        )];
        let timeout = Timespec {
            tv_sec: 10,
            tv_nsec: 0,
        };
        assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
        assert!(fds[0].revents().contains(PollFlags::IN));
    }
    let events = wait_for(session, |events| {
        events.iter().any(|event| {
            matches!(event,
        Event::Frame { events, .. } if events.iter().any(|native|
            native.event_type == 1 && native.code == KEY && native.value == 0))
        })
    });
    testkit::key_edges(&events, id, KEY, &[1, 0]);
    let state = session.state(id).unwrap();
    assert!(!state.snapshot.keys[&KEY]);
    assert_eq!(state.snapshot.axes[&AXIS], 731);
}

fn check_virtual_evidence(events: &[Event], path: &Path) {
    assert!(
        matches!(events.first(), Some(Event::Attached { evidence, .. })
        if evidence.sysfs_path.as_deref() == Some(path)
        && evidence.provenance == Provenance::Virtual
        && evidence.axes[&AXIS].maximum == 1023)
    );
}

#[test]
#[ignore = "requires GC_VG_DRIVER and virtual input access"]
fn session_contract_runs_through_the_linux_epoll_backend() {
    let (mut driver, node) = Driver::start();
    establish_held_trigger(&mut driver, &node);
    let mut session = Session::new(LinuxBackend::open().unwrap(), policy(&node, false));
    assert!(session.drain().unwrap().is_empty());

    session.set_policy(policy(&node, true));
    let first = session.drain().unwrap();
    check_virtual_evidence(&first, &node.sysfs_path);
    let (id, _) = testkit::attached(&session, &first, Access::Exclusive, AXIS, 731);

    let mut contender = Session::new(LinuxBackend::open().unwrap(), policy(&node, true));
    testkit::grab_busy(&contender.drain().unwrap());
    drop(contender);
    check_frames(&mut session, &mut driver, id);

    driver.send(r#"[{"type":"unplug"}]"#);
    let (status, stderr) = driver.finish();
    assert!(status.success(), "{stderr}");
    let events = wait_for(&mut session, |events| {
        events
            .iter()
            .any(|event| matches!(event, Event::Detached { source, .. } if *source == id))
    });
    testkit::detached(&session, &events, id);
    node.assert_removed();

    let (driver, replacement) = Driver::start();
    session.set_policy(policy(&replacement, true));
    let events = wait_for(&mut session, |events| {
        events
            .iter()
            .any(|event| matches!(event, Event::Attached { .. }))
    });
    check_virtual_evidence(&events, &replacement.sysfs_path);
    let (new_id, _) = testkit::attached(&session, &events, Access::Exclusive, AXIS, 0);
    assert_ne!(id, new_id);
    let (status, stderr) = driver.finish();
    assert!(status.success(), "{stderr}");
    replacement.assert_removed();
}
