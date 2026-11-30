# vg-driver

Linux helper for the virtual-kernel test tier. This separate Cargo workspace
pins virtualgamepad to commit [`2d1f74ab707a1f29e460fb4e19657aeac7354226`](https://github.com/anderstvoss/virtualgamepad/commit/2d1f74ab707a1f29e460fb4e19657aeac7354226).
Build and run the live suite from the repository root.

```sh
cargo build --locked --manifest-path tools/vg-driver/Cargo.toml
GC_VG_DRIVER="$PWD/tools/vg-driver/target/debug/vg-driver" \
  cargo test -p gamepad-capture-sys -p gamepad-capture-linux --features live -- --ignored
```

The driver creates one Xbox Series uinput pad in Direct mode and flushes a
single JSON line to stdout. The line has string fields `event_node` (the
device node) and `sysfs_path` (the canonical sysfs event endpoint). Treat
those values as local to the run. The driver uses virtualgamepad's observed
sysfs path to identify the event node when available. Otherwise it requires
a single newly appeared virtual event node.

Send a JSON array of steps on stdin. The driver accepts successive arrays
separated by whitespace, so a test can send a frame and inspect the pad
while keeping stdin open. This interim schema will be replaced by fixture
format v2.

```json
[
  {"type": "frame", "buttons": ["a"], "sticks": [[100, -100], [0, 0]], "triggers": [731, 0]},
  {"type": "sleep", "ms": 100},
  {"type": "frame"},
  {"type": "unplug"}
]
```

- `frame` replaces all input levels. Omitted fields are neutral. Buttons
  are the currently pressed button names. Sticks are left then right, each
  with signed 16-bit X and Y levels. Triggers are left then right, each
  from 0 to 1023. Each frame uses the inputs API and commits once.
- Button names are `a`, `b`, `x`, `y`, `left_shoulder`,
  `right_shoulder`, `view`, `menu`, `guide`, `share`,
  `left_stick_press`, `right_stick_press`, `dpad_up`, `dpad_down`,
  `dpad_left` and `dpad_right`.
- `sleep` waits for the specified milliseconds. `unplug` and EOF close the
  pad and exit zero. Errors close the pad and exit nonzero with a one-line
  stderr reason.
