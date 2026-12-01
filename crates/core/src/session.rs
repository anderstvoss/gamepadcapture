use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use crate::{NativeEvent, Provenance, Timestamp};

/// Process-unique token for a single source incarnation.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Hash)]
pub struct SourceId(u64);

impl SourceId {
    fn next() -> Result<Self, Error> {
        static NEXT: Mutex<u64> = Mutex::new(1);
        let mut next = NEXT.lock().unwrap_or_else(PoisonError::into_inner);
        let id = Self(*next);
        *next = next.checked_add(1).ok_or(Error::Exhausted)?;
        Ok(id)
    }
}

/// Strength of the evidence behind a physical key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stability {
    Hardware,
    Topology,
    ConnectionOnly,
}

/// Evidence-derived identity. Equality does not establish device equivalence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PhysicalKey {
    Hardware {
        bus: u16,
        vendor: u16,
        product: u16,
        unique: String,
    },
    Topology {
        bus: u16,
        vendor: u16,
        product: u16,
        location: PathBuf,
    },
    Connection(SourceId),
}

impl PhysicalKey {
    #[must_use]
    pub const fn stability(&self) -> Stability {
        match self {
            Self::Hardware { .. } => Stability::Hardware,
            Self::Topology { .. } => Stability::Topology,
            Self::Connection(_) => Stability::ConnectionOnly,
        }
    }
}

/// Native absolute-axis parameters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AxisRange {
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

/// Kernel identity and advertised controls, independent of admission or routing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Evidence {
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
    pub name: String,
    pub unique: Option<String>,
    pub phys: Option<String>,
    pub sysfs_path: Option<PathBuf>,
    pub driver: Option<String>,
    pub provenance: Provenance,
    pub event_types: Vec<u16>,
    pub keys: Vec<u16>,
    pub axes: BTreeMap<u16, AxisRange>,
}

impl Evidence {
    fn physical_key(&self, source: SourceId) -> PhysicalKey {
        if let Some(unique) = self.unique.as_ref().filter(|text| !text.trim().is_empty()) {
            return PhysicalKey::Hardware {
                bus: self.bus,
                vendor: self.vendor,
                product: self.product,
                unique: unique.clone(),
            };
        }
        // A canonical event-node path may include incarnation-specific
        // input/event numbers. Keep it for admission and discovery evidence.
        let location = self
            .phys
            .as_ref()
            .filter(|text| !text.trim().is_empty())
            .map(PathBuf::from);
        location.map_or(PhysicalKey::Connection(source), |location| {
            PhysicalKey::Topology {
                bus: self.bus,
                vendor: self.vendor,
                product: self.product,
                location,
            }
        })
    }
}

/// Backend endpoint and its discovery evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub endpoint: PathBuf,
    pub evidence: Arc<Evidence>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Access {
    /// Requires an exclusive lease. On Linux the lease applies to evdev.
    #[default]
    Exclusive,
    /// Shared, read-only inspection.
    Shared,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum AdmitVirtual {
    #[default]
    Never,
    /// Admit virtual sources at exactly these canonical paths.
    Only(Vec<PathBuf>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Exclude {
    Source(SourceId),
    Sysfs(PathBuf),
}

/// Admission policy evaluated before opening an endpoint.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Policy {
    pub access: Access,
    pub admit_virtual: AdmitVirtual,
    pub exclude: Vec<Exclude>,
}

impl Policy {
    fn allows(&self, id: SourceId, evidence: &Evidence) -> bool {
        let path = evidence.sysfs_path.as_ref();
        let excluded = self.exclude.iter().any(|entry| match entry {
            Exclude::Source(source) => *source == id,
            Exclude::Sysfs(pathname) => path == Some(pathname),
        });
        let virtual_source = evidence.provenance == Provenance::Virtual;
        let admitted = matches!(&self.admit_virtual, AdmitVirtual::Only(paths)
            if path.is_some_and(|p| paths.contains(p)));
        !excluded && (!virtual_source || admitted)
    }
}

/// Separately sampled native levels. Each advertised key and axis must appear.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Snapshot {
    pub keys: BTreeMap<u16, bool>,
    pub axes: BTreeMap<u16, i32>,
}

/// Current levels and the sequence of the event that produced them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Levels {
    pub seq: u64,
    pub snapshot: Snapshot,
}

impl Levels {
    fn sampled(seq: u64, snapshot: Snapshot, evidence: &Evidence) -> Result<Self, Error> {
        if snapshot.keys.len() != evidence.keys.len()
            || !evidence
                .keys
                .iter()
                .all(|code| snapshot.keys.contains_key(code))
            || !snapshot.axes.keys().eq(evidence.axes.keys())
        {
            return Err(Error::InvalidSnapshot);
        }
        Ok(Self { seq, snapshot })
    }

    fn fold(&mut self, frame: &NativeFrame) -> Result<u64, Error> {
        self.seq = self.seq.checked_add(1).ok_or(Error::Exhausted)?;
        for NativeEvent {
            event_type,
            code,
            value,
            ..
        } in &frame.events
        {
            match event_type {
                1 => {
                    if let Some(pressed) = self.snapshot.keys.get_mut(code) {
                        *pressed = *value != 0;
                    }
                }
                3 => {
                    if let Some(axis) = self.snapshot.axes.get_mut(code) {
                        *axis = *value;
                    }
                }
                _ => {}
            }
        }
        Ok(self.seq)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeFrame {
    pub events: Vec<NativeEvent>,
    pub kernel_time: Timestamp,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Error {
    ExclusiveGrab { busy: bool, detail: String },
    Backend(String),
    InvalidSnapshot,
    AccessMismatch,
    Exhausted,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExclusiveGrab { detail, .. } => write!(f, "exclusive grab failed: {detail}"),
            Self::Backend(detail) => f.write_str(detail),
            Self::InvalidSnapshot => f.write_str("snapshot does not cover the advertised controls"),
            Self::AccessMismatch => f.write_str("backend returned a different access mode"),
            Self::Exhausted => f.write_str("source ID or sequence space exhausted"),
        }
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DetachReason {
    Removed,
    Excluded,
    AccessChanged,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Attached {
        source: SourceId,
        evidence: Arc<Evidence>,
        physical_key: PhysicalKey,
        access: Access,
        baseline: Levels,
    },
    Frame {
        source: SourceId,
        seq: u64,
        events: Vec<NativeEvent>,
        kernel_time: Timestamp,
        delivered_at: Timestamp,
    },
    /// Explicit synchronization loss followed by a new, separately sampled baseline.
    Resynced {
        source: SourceId,
        seq: u64,
        snapshot: Levels,
        discarded: u64,
    },
    Detached {
        source: SourceId,
        reason: DetachReason,
    },
    SourceFailed {
        source: SourceId,
        error: Error,
    },
}

/// Changes observed by a backend since the previous call.
pub enum Change {
    Upsert(Candidate),
    Removed(PathBuf),
    Rescan(Vec<Candidate>),
}

pub struct Opened<H> {
    pub handle: H,
    pub access: Access,
    pub baseline: Snapshot,
}

pub enum ReadEnd {
    Idle,
    Removed,
    Failed(Error),
}

pub enum ReadBatch {
    /// Completed native frames followed by the source's status.
    Frames(Vec<NativeFrame>, ReadEnd),
    /// The backend dropped undelivered records, sampled axes then keys, and
    /// stopped reading at the snapshot. The next call starts a fresh read.
    Resync { snapshot: Snapshot, discarded: u64 },
}

/// Source operations and clock for a capture session.
pub trait Backend {
    type Handle;

    /// # Errors
    /// Returns an inventory-wide failure.
    fn enumerate(&mut self) -> Result<Vec<Candidate>, Error>;

    /// # Errors
    /// Returns an inventory-wide failure.
    fn changes(&mut self) -> Result<Vec<Change>, Error>;

    /// Open with the required access and sample the initial levels.
    ///
    /// # Errors
    /// Returns the endpoint's open, grab, or snapshot error.
    fn open(
        &mut self,
        candidate: &Candidate,
        access: Access,
    ) -> Result<Opened<Self::Handle>, Error>;

    /// Drain through idle, detach, failure, or the next snapshot boundary.
    fn read(&mut self, handle: &mut Self::Handle) -> ReadBatch;

    /// Wait for source or inventory readiness.
    ///
    /// # Errors
    /// Returns a wait failure.
    fn wait(&mut self, timeout: Option<Duration>) -> Result<bool, Error>;

    /// Time in the same monotonic domain as the event timestamps.
    fn now(&self) -> Timestamp;
}

struct Slot<H> {
    id: SourceId,
    candidate: Candidate,
    attempted: bool,
    active: Option<(H, Access, Levels)>,
}

/// Drives discovery, admission and native levels without background threads.
pub struct Session<B: Backend> {
    backend: B,
    policy: Policy,
    slots: BTreeMap<PathBuf, Slot<B::Handle>>,
    initial: bool,
    policy_changed: bool,
}

impl<B: Backend> Session<B> {
    pub fn new(backend: B, policy: Policy) -> Self {
        Self {
            backend,
            policy,
            slots: BTreeMap::new(),
            initial: true,
            policy_changed: false,
        }
    }

    /// Borrow the backend, for example to register its Linux readiness fd.
    pub const fn backend(&self) -> &B {
        &self.backend
    }

    /// Apply the replacement policy on the next drain.
    pub fn set_policy(&mut self, policy: Policy) {
        for slot in self.slots.values_mut() {
            if slot.active.is_none() && slot.attempted {
                // Keep the prior incarnation for source-ID exclusions.
                if !policy.exclude.contains(&Exclude::Source(slot.id)) {
                    slot.attempted = false;
                }
            }
        }
        self.policy = policy;
        self.policy_changed = true;
    }

    /// Wait for activity. The first drain is immediately ready for enumeration.
    ///
    /// # Errors
    /// Returns the backend's wait failure.
    pub fn wait(&mut self, timeout: Option<Duration>) -> Result<bool, Error> {
        if self.initial || self.policy_changed {
            Ok(true)
        } else {
            self.backend.wait(timeout)
        }
    }

    pub fn state(&self, source: SourceId) -> Option<&Levels> {
        self.slots
            .values()
            .find(|slot| slot.id == source)
            .and_then(|slot| slot.active.as_ref().map(|(_, _, state)| state))
    }

    /// Return available events and update source levels.
    ///
    /// # Errors
    /// Returns inventory or process-wide failures. Endpoint failures appear
    /// as typed events and close only their source.
    pub fn drain(&mut self) -> Result<Vec<Event>, Error> {
        let mut output = Vec::new();
        if self.initial {
            for candidate in self.backend.enumerate()? {
                self.upsert(candidate, &mut output)?;
            }
            self.initial = false;
        }
        for change in self.backend.changes()? {
            match change {
                Change::Upsert(candidate) => self.upsert(candidate, &mut output)?,
                Change::Removed(path) => self.remove(&path, &mut output),
                Change::Rescan(candidates) => {
                    let paths = candidates
                        .iter()
                        .map(|c| &c.endpoint)
                        .collect::<std::collections::BTreeSet<_>>();
                    let missing = self
                        .slots
                        .keys()
                        .filter(|path| !paths.contains(path))
                        .cloned()
                        .collect::<Vec<_>>();
                    for path in missing {
                        self.remove(&path, &mut output);
                    }
                    for candidate in candidates {
                        self.upsert(candidate, &mut output)?;
                    }
                }
            }
        }
        for slot in self.slots.values_mut() {
            if !self.policy.allows(slot.id, &slot.candidate.evidence) {
                if slot.active.take().is_some() {
                    output.push(Event::Detached {
                        source: slot.id,
                        reason: DetachReason::Excluded,
                    });
                }
                continue;
            }
            if slot
                .active
                .as_ref()
                .is_some_and(|(_, access, _)| *access != self.policy.access)
            {
                slot.active = None;
                output.push(Event::Detached {
                    source: slot.id,
                    reason: DetachReason::AccessChanged,
                });
                slot.attempted = false;
            }
            if !slot.attempted {
                slot.id = SourceId::next()?;
                slot.attempted = true;
                match attach(&mut self.backend, slot, self.policy.access) {
                    Ok(event) => output.push(event),
                    Err(error) => output.push(Event::SourceFailed {
                        source: slot.id,
                        error,
                    }),
                }
            }
            read_slot(&mut self.backend, slot, &mut output);
        }
        self.policy_changed = false;
        if output
            .iter()
            .any(|event| matches!(event, Event::Frame { .. }))
        {
            let now = self.backend.now();
            for event in &mut output {
                if let Event::Frame { delivered_at, .. } = event {
                    *delivered_at = now;
                }
            }
        }
        Ok(output)
    }

    fn upsert(&mut self, candidate: Candidate, output: &mut Vec<Event>) -> Result<(), Error> {
        if self
            .slots
            .get(&candidate.endpoint)
            .is_some_and(|slot| slot.candidate.evidence.sysfs_path != candidate.evidence.sysfs_path)
        {
            self.remove(&candidate.endpoint, output);
        }
        if let Some(slot) = self.slots.get_mut(&candidate.endpoint) {
            if slot.active.is_none() && !self.policy.exclude.contains(&Exclude::Source(slot.id)) {
                slot.candidate = candidate;
                slot.attempted = false;
            }
        } else {
            self.slots.insert(
                candidate.endpoint.clone(),
                Slot {
                    id: SourceId::next()?,
                    candidate,
                    attempted: false,
                    active: None,
                },
            );
        }
        Ok(())
    }

    fn remove(&mut self, path: &std::path::Path, output: &mut Vec<Event>) {
        if let Some(slot) = self.slots.remove(path) {
            if slot.active.is_some() {
                output.push(Event::Detached {
                    source: slot.id,
                    reason: DetachReason::Removed,
                });
            }
        }
    }
}

fn attach<B: Backend>(
    backend: &mut B,
    slot: &mut Slot<B::Handle>,
    required: Access,
) -> Result<Event, Error> {
    let Opened {
        handle,
        access,
        baseline,
    } = backend.open(&slot.candidate, required)?;
    if access != required {
        return Err(Error::AccessMismatch);
    }
    let evidence = slot.candidate.evidence.clone();
    let baseline = Levels::sampled(0, baseline, &evidence)?;
    slot.active = Some((handle, access, baseline.clone()));
    Ok(Event::Attached {
        source: slot.id,
        physical_key: evidence.physical_key(slot.id),
        evidence,
        access,
        baseline,
    })
}

fn read_slot<B: Backend>(backend: &mut B, slot: &mut Slot<B::Handle>, output: &mut Vec<Event>) {
    let Some((handle, _, state)) = slot.active.as_mut() else {
        return;
    };
    let source = slot.id;
    let result = loop {
        match backend.read(handle) {
            ReadBatch::Resync {
                snapshot,
                discarded,
            } => {
                let sampled = state
                    .seq
                    .checked_add(1)
                    .ok_or(Error::Exhausted)
                    .and_then(|seq| Levels::sampled(seq, snapshot, &slot.candidate.evidence));
                match sampled {
                    Ok(sampled) => {
                        *state = sampled;
                        output.push(Event::Resynced {
                            source,
                            seq: state.seq,
                            snapshot: state.clone(),
                            discarded,
                        });
                    }
                    Err(error) => break ReadEnd::Failed(error),
                }
            }
            ReadBatch::Frames(frames, end) => {
                for frame in frames {
                    let seq = match state.fold(&frame) {
                        Ok(seq) => seq,
                        Err(error) => {
                            slot.active = None;
                            output.push(Event::SourceFailed { source, error });
                            return;
                        }
                    };
                    output.push(Event::Frame {
                        source,
                        seq,
                        kernel_time: frame.kernel_time,
                        events: frame.events,
                        delivered_at: frame.kernel_time,
                    });
                }
                break end;
            }
        }
    };
    let event = match result {
        ReadEnd::Idle => return,
        ReadEnd::Removed => Event::Detached {
            source,
            reason: DetachReason::Removed,
        },
        ReadEnd::Failed(error) => Event::SourceFailed { source, error },
    };
    slot.active = None;
    output.push(event);
}
