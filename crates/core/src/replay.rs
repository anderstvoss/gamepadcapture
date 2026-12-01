//! Deterministic in-memory backend. Each wait advances a script clock.

use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    time::Duration,
};

use crate::{
    Access, Backend, Candidate, Change, Error, NativeEvent, NativeFrame, Opened, ReadBatch,
    ReadEnd, Snapshot, Timestamp,
};

#[derive(Clone, Debug)]
pub struct Device {
    pub candidate: Candidate,
    pub baseline: Snapshot,
    pub open_error: Option<Error>,
    /// Frames queued in the kernel during the opening snapshot.
    pub queued_at_open: Vec<NativeFrame>,
}

#[derive(Clone, Debug)]
pub struct Step {
    pub at: Duration,
    pub action: Action,
}

#[derive(Clone, Debug)]
pub enum Action {
    Frame {
        endpoint: PathBuf,
        frame: NativeFrame,
    },
    Overrun {
        endpoint: PathBuf,
        snapshot: Snapshot,
        /// Frames already copied into userspace, including read-ahead.
        userspace: Vec<NativeFrame>,
        /// Additional records already read and discarded while recovering.
        discarded: u64,
        /// Frames in the kernel at the time of the key query.
        queued: Vec<NativeFrame>,
    },
    Unplug {
        endpoint: PathBuf,
        partial: Vec<NativeEvent>,
    },
    Replug(Device),
    ReadError {
        endpoint: PathBuf,
        error: Error,
    },
}

enum Item {
    Frame(NativeFrame),
    Resync { snapshot: Snapshot, discarded: u64 },
    Failed(Error),
}

pub struct Replay {
    devices: BTreeMap<PathBuf, Device>,
    pending: BTreeMap<PathBuf, VecDeque<Item>>,
    changes: Vec<Change>,
    steps: VecDeque<Step>,
    time: Duration,
}

impl Replay {
    #[must_use]
    pub fn new(devices: Vec<Device>, mut steps: Vec<Step>) -> Self {
        steps.sort_by_key(|step| step.at);
        Self {
            devices: devices
                .into_iter()
                .map(|device| (device.candidate.endpoint.clone(), device))
                .collect(),
            pending: BTreeMap::new(),
            changes: Vec::new(),
            steps: steps.into(),
            time: Duration::ZERO,
        }
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::Frame { endpoint, frame } => {
                self.pending
                    .entry(endpoint)
                    .or_default()
                    .push_back(Item::Frame(frame));
            }
            Action::Overrun {
                endpoint,
                snapshot,
                userspace,
                discarded,
                queued,
            } => {
                let pending = self.pending.entry(endpoint).or_default();
                pending.extend(userspace.into_iter().map(Item::Frame));
                pending.push_back(Item::Resync {
                    snapshot,
                    discarded,
                });
                pending.extend(after_key_query(queued));
            }
            Action::Unplug {
                endpoint,
                partial: _,
            } => {
                self.devices.remove(&endpoint);
                self.pending.remove(&endpoint);
                self.changes.push(Change::Removed(endpoint));
            }
            Action::Replug(device) => {
                let candidate = device.candidate.clone();
                if self
                    .devices
                    .insert(candidate.endpoint.clone(), device)
                    .is_some()
                {
                    self.changes
                        .push(Change::Removed(candidate.endpoint.clone()));
                    self.pending.remove(&candidate.endpoint);
                }
                self.changes.push(Change::Upsert(candidate));
            }
            Action::ReadError { endpoint, error } => self
                .pending
                .entry(endpoint)
                .or_default()
                .push_back(Item::Failed(error)),
        }
    }
}

fn after_key_query(frames: Vec<NativeFrame>) -> impl Iterator<Item = Item> {
    // Evdev preserves a leading report even if flushing its key records
    // leaves it empty. Later empty groups disappear.
    frames
        .into_iter()
        .enumerate()
        .filter_map(|(index, mut frame)| {
            frame.events.retain(|event| event.event_type != 1);
            (index == 0 || !frame.events.is_empty()).then_some(Item::Frame(frame))
        })
}

impl Backend for Replay {
    type Handle = PathBuf;

    fn enumerate(&mut self) -> Result<Vec<Candidate>, Error> {
        Ok(self
            .devices
            .values()
            .map(|device| device.candidate.clone())
            .collect())
    }

    fn changes(&mut self) -> Result<Vec<Change>, Error> {
        Ok(std::mem::take(&mut self.changes))
    }

    fn open(&mut self, candidate: &Candidate, access: Access) -> Result<Opened<PathBuf>, Error> {
        let device = self
            .devices
            .get(&candidate.endpoint)
            .ok_or_else(|| Error::Backend("replay endpoint disappeared".into()))?;
        if let Some(error) = &device.open_error {
            return Err(error.clone());
        }
        let queue = self.pending.entry(candidate.endpoint.clone()).or_default();
        queue.clear();
        queue.extend(after_key_query(device.queued_at_open.clone()));
        Ok(Opened {
            handle: candidate.endpoint.clone(),
            access,
            baseline: device.baseline.clone(),
        })
    }

    fn read(&mut self, endpoint: &mut PathBuf) -> ReadBatch {
        let mut frames: Vec<NativeFrame> = Vec::new();
        if let Some(queue) = self.pending.get_mut(endpoint) {
            while let Some(item) = queue.pop_front() {
                match item {
                    Item::Frame(frame) => frames.push(frame),
                    Item::Resync {
                        snapshot,
                        discarded,
                    } => {
                        let records = frames
                            .iter()
                            .map(|frame| {
                                u64::try_from(frame.events.len())
                                    .unwrap_or(u64::MAX)
                                    .saturating_add(1)
                            })
                            .fold(discarded, u64::saturating_add);
                        return ReadBatch::Resync {
                            snapshot,
                            discarded: records,
                        };
                    }
                    Item::Failed(error) => {
                        return ReadBatch::Frames(frames, ReadEnd::Failed(error));
                    }
                }
            }
        }
        ReadBatch::Frames(frames, ReadEnd::Idle)
    }

    fn wait(&mut self, timeout: Option<Duration>) -> Result<bool, Error> {
        let deadline = timeout.map(|duration| self.time.saturating_add(duration));
        let Some(next) = self
            .steps
            .front()
            .map(|step| step.at)
            .filter(|next| deadline.is_none_or(|end| *next <= end))
        else {
            if let Some(deadline) = deadline {
                self.time = deadline;
            }
            return Ok(false);
        };
        self.time = self.time.max(next);
        while self.steps.front().is_some_and(|step| step.at <= self.time) {
            if let Some(step) = self.steps.pop_front() {
                self.apply(step.action);
            }
        }
        Ok(true)
    }

    fn now(&self) -> Timestamp {
        Timestamp {
            seconds: i64::try_from(self.time.as_secs()).unwrap_or(i64::MAX),
            nanoseconds: self.time.subsec_nanos(),
        }
    }
}
