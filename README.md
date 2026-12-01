# gamepad-capture

Rust workspace for capturing native Linux controller input for the
[GamepadManager passthrough proof of concept](https://github.com/anderstvoss/gamepadcapture/issues/28).
The first target is an Xbox Series controller over USB using the kernel’s
`xpad` driver. GamepadManager owns mapping and routing. Virtualgamepad
provides the virtual controller.

| Crate | Purpose |
| --- | --- |
| `gamepad-capture` | Portable capture model, session and replay |
| `gamepad-capture-linux` | Linux discovery, hotplug and native event frames |
| `gamepad-capture-sys` | Linux input ioctl wrappers |
| `capture-lab` | Controller inspection, recording and latency reporting |
| `gamepad-capture-hid` | Experimental HID descriptor and report parser |

The Linux crate discovers event nodes, reads native frames and monitors
hotplug. The sys crate provides the ioctl and record-reading boundary.
The core provides portable event values, admission, source identity,
session levels and deterministic replay. Linux sessions expose an epoll
readiness descriptor. capture-lab is a skeleton. The parked HID parser has its own
synthetic fixture tests. The previous implementation and fixtures are
preserved in the [`legacy-0.1` tag](https://github.com/anderstvoss/gamepadcapture/tree/legacy-0.1).

Linux sessions can require an exclusive grab on evdev. Joystick nodes,
hidraw and SDL HIDAPI can still expose the physical controller. For the
passthrough proof of concept, the test game can set `SDL_JOYSTICK_HIDAPI=0`
to use SDL's evdev path.

Use the pinned Rust 1.95.0 toolchain. The workspace minimum supported Rust
version is 1.85.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

See the [dev setup](docs/DEV_SETUP.md) for the HID fuzz job and virtual-kernel
checks, the [architecture](ARCHITECTURE.md) for the capture contract, and the
[rebuild plan](docs/REBUILD_PLAN.md) for the implementation gates.

See [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), and
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) before contributing or reporting a
security concern. Licensed under [AGPL-3.0-only](LICENSE).
