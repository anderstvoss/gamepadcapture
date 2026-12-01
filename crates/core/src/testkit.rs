//! Shared assertions for backends driven by equivalent input scripts.

use crate::{
    Access, Backend, DetachReason, Error, Event, Levels, PhysicalKey, Session, SourceId, Timestamp,
};

/// Check the first attachment, including its access and baseline trigger.
///
/// # Panics
/// Panics when the contract is violated.
pub fn attached<B: Backend>(
    session: &Session<B>,
    events: &[Event],
    access: Access,
    trigger: u16,
    value: i32,
) -> (SourceId, PhysicalKey) {
    let Some(Event::Attached {
        source,
        physical_key,
        access: obtained,
        baseline,
        ..
    }) = events.first()
    else {
        panic!("expected a baseline before frames: {events:?}")
    };
    assert_eq!(*obtained, access);
    assert_eq!(baseline.seq, 0);
    assert_eq!(baseline.snapshot.axes.get(&trigger), Some(&value));
    if events.len() == 1 {
        assert_eq!(session.state(*source), Some(baseline));
    }
    (*source, physical_key.clone())
}

/// Check key edges in distinct frames, their order and timestamp domain.
///
/// # Panics
/// Panics when the contract is violated.
pub fn key_edges(events: &[Event], source: SourceId, code: u16, expected: &[i32]) {
    let mut found = Vec::new();
    let mut previous = None;
    for event in events {
        let Event::Frame {
            source: owner,
            seq,
            events,
            kernel_time,
            delivered_at,
        } = event
        else {
            continue;
        };
        if *owner != source {
            continue;
        }
        assert!(previous.is_none_or(
            |(prior_seq, prior_clock): (u64, Timestamp)| *seq > prior_seq
                && *kernel_time >= prior_clock
        ));
        assert!(*delivered_at >= *kernel_time);
        previous = Some((*seq, *kernel_time));
        let mut matching = events
            .iter()
            .filter(|event| event.event_type == 1 && event.code == code);
        if let Some(event) = matching.next() {
            assert!(event.kernel_time <= *kernel_time);
            found.push(event.value);
            assert!(matching.next().is_none(), "key edges merged into one frame");
        }
    }
    assert_eq!(found, expected);
}

/// Check refusal of exclusive access with a typed busy error.
///
/// # Panics
/// Panics when the contract is violated.
pub fn grab_busy(events: &[Event]) {
    assert!(matches!(
        events,
        [Event::SourceFailed {
            error: Error::ExclusiveGrab { busy: true, .. },
            ..
        }]
    ));
}

/// Check lifecycle removal and the absence of retained levels.
///
/// # Panics
/// Panics when the contract is violated.
pub fn detached<B: Backend>(session: &Session<B>, events: &[Event], source: SourceId) {
    assert!(events.iter().any(|event| matches!(event, Event::Detached { source: id, reason: DetachReason::Removed } if *id == source)));
    assert_eq!(session.state(source), None);
}

/// Check a full replacement snapshot and its monotonically advanced sequence.
///
/// # Panics
/// Panics when the contract is violated.
pub fn resynced(events: &[Event], source: SourceId, expected: &Levels, discarded: u64) {
    assert!(matches!(events.first(), Some(Event::Resynced {
        source: id, seq, snapshot, discarded: count,
    }) if *id == source && *seq == expected.seq && snapshot == expected && *count == discarded));
}

#[cfg(test)]
mod replay_contract;
