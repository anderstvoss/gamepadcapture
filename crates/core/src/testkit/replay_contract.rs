use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use crate::{
    AdmitVirtual, AxisRange, Candidate, Evidence, Exclude, NativeEvent, NativeFrame, Policy,
    Provenance, Snapshot, Stability,
    replay::{Action, Device, Replay, Step},
};

use super::*;

const KEY: u16 = 304;
const AXIS: u16 = 2;

fn device(label: &str, provenance: Provenance, held: i32) -> Device {
    Device {
        candidate: Candidate {
            endpoint: PathBuf::from(label),
            evidence: Arc::new(Evidence {
                bus: 3,
                vendor: 1,
                product: 2,
                version: 3,
                name: format!("Synthetic {label}"),
                unique: None,
                phys: None,
                sysfs_path: Some(PathBuf::from(label)),
                driver: Some("test".into()),
                provenance,
                event_types: vec![1, 3],
                keys: vec![KEY],
                axes: BTreeMap::from([(
                    AXIS,
                    AxisRange {
                        minimum: 0,
                        maximum: 1023,
                        fuzz: 0,
                        flat: 0,
                        resolution: 0,
                    },
                )]),
            }),
        },
        baseline: snapshot(false, held),
        open_error: None,
        queued_at_open: Vec::new(),
    }
}

fn snapshot(pressed: bool, axis: i32) -> Snapshot {
    Snapshot {
        keys: BTreeMap::from([(KEY, pressed)]),
        axes: BTreeMap::from([(AXIS, axis)]),
    }
}

fn frame(ty: u16, code: u16, value: i32, seconds: i64) -> NativeFrame {
    let kernel_time = Timestamp {
        seconds,
        nanoseconds: 0,
    };
    NativeFrame {
        kernel_time,
        events: vec![NativeEvent {
            event_type: ty,
            code,
            value,
            kernel_time,
        }],
    }
}

fn step(seconds: u64, action: Action) -> Step {
    Step {
        at: Duration::from_secs(seconds),
        action,
    }
}

fn advance(session: &mut Session<Replay>) -> Vec<Event> {
    assert!(session.wait(None).unwrap());
    session.drain().unwrap()
}

#[test]
fn refuses_busy_grab_and_rejects_incomplete_baseline() {
    let mut busy = device("busy", Provenance::Physical, 0);
    busy.open_error = Some(Error::ExclusiveGrab {
        busy: true,
        detail: "held".into(),
    });
    let mut broken = device("incomplete", Provenance::Physical, 0);
    broken.baseline.keys.clear();
    let mut session = Session::new(Replay::new(vec![busy, broken], vec![]), Policy::default());
    let events = session.drain().unwrap();
    grab_busy(&events[..1]);
    assert!(matches!(
        &events[1],
        Event::SourceFailed {
            error: Error::InvalidSnapshot,
            ..
        }
    ));
}

#[test]
fn admission_is_exact_and_exclusions_apply_to_physical_sources() {
    let devices = || {
        vec![
            device("actual", Provenance::Physical, 731),
            device("allowed", Provenance::Virtual, 731),
            device("allowed-extra", Provenance::Virtual, 731),
        ]
    };
    let mut session = Session::new(Replay::new(devices(), vec![]), Policy::default());
    let events = session.drain().unwrap();
    assert_eq!(events.len(), 1);
    let (source, _) = attached(&session, &events, Access::Exclusive, AXIS, 731);

    session.set_policy(Policy {
        admit_virtual: AdmitVirtual::Only(vec!["allowed".into()]),
        exclude: vec![Exclude::Source(source)],
        ..Policy::default()
    });
    let events = session.drain().unwrap();
    assert!(matches!(&events[..], [
        Event::Detached { reason: DetachReason::Excluded, .. },
        Event::Attached { evidence, .. },
    ] if evidence.sysfs_path == Some("allowed".into())));
    assert_eq!(session.state(source), None);
    assert!(session.drain().unwrap().is_empty());
    let mut by_path = Session::new(
        Replay::new(devices(), vec![]),
        Policy {
            exclude: vec![Exclude::Sysfs("actual".into())],
            ..Policy::default()
        },
    );
    assert!(by_path.drain().unwrap().is_empty());
}

#[test]
fn edges_fold_in_order_and_the_wait_clock_is_deterministic() {
    let a = device("a", Provenance::Physical, 731);
    let steps = [1_u16, 0]
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            let at = u64::try_from(index + 1).unwrap();
            step(
                at,
                Action::Frame {
                    endpoint: "a".into(),
                    frame: frame(1, KEY, i32::from(value), i64::try_from(at).unwrap()),
                },
            )
        })
        .collect();
    let mut session = Session::new(Replay::new(vec![a], steps), Policy::default());
    assert!(session.wait(Some(Duration::ZERO)).unwrap());
    let events = session.drain().unwrap();
    let (id, _) = attached(&session, &events, Access::Exclusive, AXIS, 731);
    assert!(!session.wait(Some(Duration::from_millis(500))).unwrap());
    let mut events = Vec::new();
    for (seq, pressed) in [(1, true), (2, false)] {
        let next = advance(&mut session);
        assert!(
            matches!(next.as_slice(), [Event::Frame { seq: frame_seq, kernel_time, delivered_at, .. }]
            if seq == *frame_seq && kernel_time == delivered_at)
        );
        assert_eq!(
            session.state(id),
            Some(&Levels {
                seq,
                snapshot: snapshot(pressed, 731)
            })
        );
        events.extend(next);
    }
    key_edges(&events, id, KEY, &[1, 0]);
}

#[test]
fn resync_discards_buffered_press_and_preserves_queued_axes_and_misc() {
    let mut old = frame(3, AXIS, 9, 2);
    old.events.extend(frame(1, KEY, 0, 2).events);
    let mut misc = frame(4, 4, 17, 2);
    misc.events.extend(frame(1, KEY, 0, 2).events);
    let mut session = Session::new(
        Replay::new(
            vec![device("a", Provenance::Physical, 0)],
            vec![
                step(
                    1,
                    Action::Frame {
                        endpoint: "a".into(),
                        frame: frame(3, AXIS, 8, 1),
                    },
                ),
                step(
                    2,
                    Action::Overrun {
                        endpoint: "a".into(),
                        snapshot: snapshot(false, 20),
                        userspace: vec![frame(1, KEY, 1, 2)],
                        discarded: 3,
                        queued: vec![old, misc, frame(1, KEY, 0, 2), frame(3, AXIS, 20, 2)],
                    },
                ),
            ],
        ),
        Policy::default(),
    );
    let events = session.drain().unwrap();
    let (id, _) = attached(&session, &events, Access::Exclusive, AXIS, 0);
    advance(&mut session);
    assert_eq!(
        session.state(id),
        Some(&Levels {
            seq: 1,
            snapshot: snapshot(false, 8)
        })
    );
    let events = advance(&mut session);
    resynced(
        &events,
        id,
        &Levels {
            seq: 2,
            snapshot: snapshot(false, 20),
        },
        5,
    );
    let updates = events[1..]
        .iter()
        .map(|event| match event {
            Event::Frame { seq, events, .. } => {
                assert_eq!(events.len(), 1);
                (*seq, events[0].event_type, events[0].value)
            }
            event => panic!("unexpected event {event:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(updates, [(3, 3, 9), (4, 4, 17), (5, 3, 20)]);
    assert_eq!(
        session.state(id),
        Some(&Levels {
            seq: 5,
            snapshot: snapshot(false, 20)
        })
    );
}

#[test]
fn unplug_drops_partial_replug_gets_new_identity_and_failure_is_isolated() {
    let mut pad = device("a", Provenance::Physical, 0);
    Arc::make_mut(&mut pad.candidate.evidence).unique = Some("synthetic-token".into());
    let mut other = device("b", Provenance::Physical, 0);
    Arc::make_mut(&mut other.candidate.evidence).phys = Some("synthetic-port".into());
    let mut session = Session::new(
        Replay::new(
            vec![pad.clone(), other],
            vec![
                step(
                    1,
                    Action::Unplug {
                        endpoint: "a".into(),
                        partial: frame(1, KEY, 1, 1).events,
                    },
                ),
                step(2, Action::Replug(pad.clone())),
                step(
                    3,
                    Action::ReadError {
                        endpoint: "a".into(),
                        error: Error::Backend("fixture read failed".into()),
                    },
                ),
                step(
                    3,
                    Action::Frame {
                        endpoint: "b".into(),
                        frame: frame(3, AXIS, 55, 3),
                    },
                ),
            ],
        ),
        Policy::default(),
    );
    let events = session.drain().unwrap();
    let (first, key) = attached(&session, &events[..1], Access::Exclusive, AXIS, 0);
    let (other, topology) = attached(&session, &events[1..], Access::Exclusive, AXIS, 0);
    assert_eq!(key.stability(), Stability::Hardware);
    assert_eq!(topology.stability(), Stability::Topology);
    let events = advance(&mut session);
    detached(&session, &events, first);
    assert_eq!(events.len(), 1);
    let events = advance(&mut session);
    let (second, same_key) = attached(&session, &events, Access::Exclusive, AXIS, 0);
    assert_ne!(first, second);
    assert_eq!(key, same_key);
    assert!(
        matches!(&events[0], Event::Attached { evidence, .. } if evidence == &pad.candidate.evidence)
    );
    let events = advance(&mut session);
    assert!(matches!(&events[0], Event::SourceFailed { source, .. } if *source == second));
    assert_eq!(session.state(second), None);
    assert_eq!(
        session.state(other),
        Some(&Levels {
            seq: 1,
            snapshot: snapshot(false, 55)
        })
    );
}

#[test]
fn opening_boundary_keeps_non_key_records_after_the_baseline() {
    let mut pad = device("open", Provenance::Physical, 44);
    let mut queued = frame(3, AXIS, 44, 0);
    queued.events.extend(frame(1, KEY, 1, 0).events);
    pad.queued_at_open.push(queued);
    let mut session = Session::new(Replay::new(vec![pad], vec![]), Policy::default());
    let events = session.drain().unwrap();
    let (id, _) = attached(&session, &events, Access::Exclusive, AXIS, 44);
    key_edges(&events, id, KEY, &[]);
    assert!(
        matches!(&events[1], Event::Frame { events, .. } if events.len() == 1 && events[0].event_type == 3)
    );
    assert_eq!(
        session.state(id),
        Some(&Levels {
            seq: 1,
            snapshot: snapshot(false, 44)
        })
    );
}

#[test]
fn anonymous_reconnect_does_not_promote_endpoint_path_to_topology() {
    let pad = device("anonymous", Provenance::Physical, 0);
    let mut session = Session::new(
        Replay::new(
            vec![pad.clone()],
            vec![
                step(
                    1,
                    Action::Unplug {
                        endpoint: "anonymous".into(),
                        partial: vec![],
                    },
                ),
                step(2, Action::Replug(pad)),
            ],
        ),
        Policy::default(),
    );
    let events = session.drain().unwrap();
    let (first, prior) = attached(&session, &events, Access::Exclusive, AXIS, 0);
    let events = advance(&mut session);
    detached(&session, &events, first);
    let events = advance(&mut session);
    let (next, key) = attached(&session, &events, Access::Exclusive, AXIS, 0);
    assert_ne!(next, first);
    assert_eq!(prior.stability(), Stability::ConnectionOnly);
    assert_eq!(key.stability(), Stability::ConnectionOnly);
    assert_ne!(prior, key);
}
