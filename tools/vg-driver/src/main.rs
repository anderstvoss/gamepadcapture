use std::{
    collections::BTreeSet,
    error::Error,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use virtualgamepad::{
    CreationOptions, RealizationId, XboxSeriesButton as Button, XboxSeriesController,
    XboxSeriesInputs, XboxSeriesOptions, create_xbox_series,
};

const INPUT: &str = "/dev/input";
const INPUT_CLASS: &str = "/sys/class/input";
const VIRTUAL_INPUT: &str = "/sys/devices/virtual/input";
const WAIT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

const BUTTONS: [(&str, Button); 16] = [
    ("a", Button::A),
    ("b", Button::B),
    ("x", Button::X),
    ("y", Button::Y),
    ("left_shoulder", Button::LeftShoulder),
    ("right_shoulder", Button::RightShoulder),
    ("view", Button::View),
    ("menu", Button::Menu),
    ("guide", Button::Guide),
    ("share", Button::Share),
    ("left_stick_press", Button::LeftStickPress),
    ("right_stick_press", Button::RightStickPress),
    ("dpad_up", Button::DpadUp),
    ("dpad_down", Button::DpadDown),
    ("dpad_left", Button::DpadLeft),
    ("dpad_right", Button::DpadRight),
];

#[derive(Serialize)]
struct Node {
    event_node: PathBuf,
    sysfs_path: PathBuf,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    Frame {
        #[serde(default)]
        buttons: Vec<String>,
        #[serde(default)]
        sticks: [[i16; 2]; 2],
        #[serde(default)]
        triggers: [u16; 2],
    },
    Sleep {
        ms: u64,
    },
    Unplug,
}

fn event_names() -> io::Result<BTreeSet<String>> {
    let entries = match fs::read_dir(INPUT) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        if let Ok(name) = entry?.file_name().into_string() {
            if name.strip_prefix("event").is_some_and(|tail| {
                !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
            }) {
                names.insert(name);
            }
        }
    }
    Ok(names)
}

fn find_node(pad: &XboxSeriesController, before: &BTreeSet<String>) -> io::Result<Node> {
    let observed = pad
        .association()
        .components()
        .first()
        .and_then(virtualgamepad::ComponentAssociation::observed_host_path)
        .map(|path| Path::new(path).canonicalize())
        .transpose()?;
    let deadline = Instant::now() + WAIT;
    loop {
        let names = event_names()?;
        let candidates = names
            .iter()
            .filter(|name| observed.is_some() || !before.contains(*name));
        let mut matching = candidates.filter_map(|name| {
            let sysfs_path = Path::new(INPUT_CLASS).join(name).canonicalize().ok()?;
            (sysfs_path.starts_with(VIRTUAL_INPUT)
                && observed
                    .as_ref()
                    .is_none_or(|parent| sysfs_path.starts_with(parent)))
            .then(|| Node {
                event_node: Path::new(INPUT).join(name),
                sysfs_path,
            })
        });
        if let Some(node) = matching.next() {
            if matching.next().is_some() {
                return Err(io::Error::other("multiple new virtual evdev nodes match"));
            }
            return Ok(node);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "virtual controller evdev node did not appear",
            ));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn apply_frame(
    pad: &mut XboxSeriesController,
    buttons: &[String],
    sticks: [[i16; 2]; 2],
    triggers: [u16; 2],
) -> Result<(), Box<dyn Error>> {
    let mut inputs = XboxSeriesInputs::default();
    inputs.sticks = sticks;
    inputs.set_triggers(triggers[0], triggers[1])?;
    for name in buttons {
        let (_, button) = BUTTONS
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .ok_or("unknown Xbox Series button")?;
        inputs.set_button(*button, true);
    }
    pad.set_inputs(inputs)?;
    pad.commit()?;
    Ok(())
}

fn drive(pad: &mut XboxSeriesController, before: &BTreeSet<String>) -> Result<(), Box<dyn Error>> {
    let node = find_node(pad, before)?;
    {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, &node)?;
        writeln!(stdout)?;
        stdout.flush()?;
    }

    let stdin = io::stdin().lock();
    let scripts =
        serde_json::Deserializer::from_reader(io::BufReader::new(stdin)).into_iter::<Vec<Step>>();
    for script in scripts {
        for step in script? {
            match step {
                Step::Frame {
                    buttons,
                    sticks,
                    triggers,
                } => {
                    apply_frame(pad, &buttons, sticks, triggers)?;
                }
                Step::Sleep { ms } => thread::sleep(Duration::from_millis(ms)),
                Step::Unplug => return Ok(()),
            }
        }
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn Error>> {
    let before = event_names()?;
    let mut pad = create_xbox_series(
        CreationOptions::new(RealizationId::LINUX_UINPUT),
        XboxSeriesOptions::default(),
    )?;
    let result = drive(&mut pad, &before);
    pad.close();
    result
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "vg-driver: {}",
                error.to_string().replace(['\r', '\n'], " ")
            );
            ExitCode::FAILURE
        }
    }
}
