# Capture architecture

The workspace has per-node Linux discovery, native frame reading, and hotplug.
This document describes the target for the
[Xbox Series passthrough proof of concept](https://github.com/anderstvoss/gamepadcapture/issues/28).
The [rebuild plan](docs/REBUILD_PLAN.md) tracks implementation.

### Workspace

| Crate | Path | Holds | `unsafe` |
| --- | --- | --- | --- |
| `gamepad-capture` | `crates/core` | Model types, per-source state machine, `Session` over a `Backend` trait, replay backend, fixture format v2, `testkit` feature with the shared contract suite | `forbid` |
| `gamepad-capture-linux` | `crates/linux` | Sysfs discovery and provenance, `inotify` hotplug on `/dev/input`, evdev reader and frame assembly, one session `epoll` fd | `forbid` |
| `gamepad-capture-sys` | `crates/sys` | One wrapper per ioctl | allowed, `#![deny(unsafe_op_in_unsafe_fn)]`, every `unsafe` block has a `// SAFETY:` comment |
| `capture-lab` | `crates/capture-lab` | Inspect, record, sanitize to fixture, latency report | `forbid` |
| `gamepad-capture-hid` | `crates/hid` | Parked HID parser, unchanged | `forbid` |
| `vg-driver` | `tools/vg-driver` (separate workspace) | Creates a vg Xbox Series uinput pad and plays a fixture script into it | per vg |

Core has no OS dependencies (only `serde`, `serde_json`). The Linux crate uses `rustix` for
`read`, `epoll`, `inotify` and fds. The sys crate may use `rustix::ioctl` or `nix` ioctl
macros; pick one and say why in its crate docs.

### ioctls in `gamepad-capture-sys`

Steps 2 to 4: `EVIOCGVERSION`, `EVIOCGID`, `EVIOCGNAME`, `EVIOCGPHYS`, `EVIOCGUNIQ`,
`EVIOCGPROP`, `EVIOCGBIT` (per event type), `EVIOCGKEY`, `EVIOCGABS`, `EVIOCGRAB`,
`EVIOCSCLOCKID`. Step 9 adds `EVIOCSFF`, `EVIOCRMFF` and `EV_FF` play writes.

For each wrapper: state the request number's direction and size, check the size against
the kernel's `struct input_absinfo` / `struct input_id` with a `const` assert, and map
errno to a typed error. See "Architecture-agnostic rules" below for how sizes and layouts are
handled.

### Core API (shape; names may change, semantics may not)

```rust
let policy = Policy {
    access: Access::Exclusive,           // grab or refuse; Access::Shared exists for inspection tools
    admit_virtual: AdmitVirtual::Never,  // or AdmitVirtual::Only(vec![sysfs_path]) for tests
    exclude: vec![],                     // caller exclusion by SourceId or sysfs path
};
let mut session = Session::new(LinuxBackend::open()?, policy);
session.wait(Some(Duration::from_millis(5)))?; // or poll session.backend().as_fd() in your own epoll
for event in session.drain()? {
    match event {
        Event::Attached { source, evidence, access, baseline, .. } => {}
        Event::Frame { source, seq, events, kernel_time, delivered_at } => {}
        Event::Resynced { source, seq, snapshot, .. } => {}
        Event::Detached { source, reason } => {}
        Event::SourceFailed { source, error } => {}
    }
}
let levels: &Levels = session.state(source).unwrap();
```

Rules the design must hold (each maps to an issue 28 spec):

1. **Exclusive or refuse (S1).** `Access::Exclusive` grabs with `EVIOCGRAB`; on failure the
   source is not attached and the caller gets a typed grab error. No shared fallback.
   `Attached` reports the access obtained. Docs state that `EVIOCGRAB` hides only the
   evdev node (`js*`, `hidraw*` and SDL HIDAPI can still see the pad).
2. **Never capture a virtual device by default (S2).** Provenance comes from sysfs
   (`/sys/devices/virtual/...`) and `BUS_VIRTUAL`. Virtual sources are skipped unless
   admitted by exact sysfs path. The exclusion list is a second guard because uinput can
   claim `BUS_USB`.
3. **Native frames, no loss, no coalescing (S3).** One `Frame` per `SYN_REPORT`, events in
   kernel order, native codes and values. `seq` is monotonic per source. On `SYN_DROPPED`:
   discard the partial frame, drain to the next `SYN_REPORT`, re-read keys and every
   advertised axis, and emit `Resynced` with the full snapshot.
   **Snapshot boundary (decided 2026-12-01).** Attach and overrun recovery use one
   procedure: (a) discard every event already read into userspace but not yet delivered,
   whole frames included, and count them; (b) read every advertised axis with
   `EVIOCGABS`; (c) read keys with `EVIOCGKEY` last; (d) emit `Attached`/`Resynced` with
   those levels; (e) resume folding with the next `read()`. Why: `EVIOCGKEY` copies the
   key bitmap and flushes queued `EV_KEY` events in one locked step (evdev.c
   `evdev_handle_get_val` -> `__evdev_flush_queue`), so the bitmap already reflects
   everything queued or buffered before it; applying buffered events afterwards can
   leave a released key held. `EVIOCGABS` does not flush, so frames after the boundary
   may repeat axis values older than the snapshot; folding them normally converges,
   because every later change is queued behind them. Frames after the boundary may lack
   key events the flush removed (and the kernel drops groups left empty); that is
   expected. Never synthesize frames or deltas from a snapshot.
4. **Levels are first-class (S4).** `Attached` carries a kernel-read baseline (key bitmap,
   every advertised axis value) before any frame. A snapshot is separately sampled
   current levels (keys exact, each axis read on its own), not one kernel frame.
   `session.state(source)` returns every advertised key and axis with its native value and the `seq` it reflects.
5. **Monotonic time (S5).** Set `CLOCK_MONOTONIC` with `EVIOCSCLOCKID` before reading.
   Each frame carries the kernel timestamp of its `SYN_REPORT` and a monotonic
   `delivered_at` taken when the frame is handed to the caller.
6. **One fd, no threads (S6).** The session owns one `epoll` fd covering every source and
   the hotplug watch. No internal thread or queue.
7. **Lifecycle (S7).** Unplug, including mid-frame, drops the partial frame and emits
   `Detached`. Reconnect emits `Attached` with a new `SourceId`. A read error on one source
   never affects another.
8. **Identity is evidence, not policy (S8).** `SourceId` is opaque and unique per open (it
   is the incarnation token). `PhysicalKey` plus a stability grade (hardware / topology /
   connection-only) lets the glue decide whether a reconnect is the same pad. `Evidence`
   holds VID, PID, version, name, `uniq`, phys, sysfs path and driver name.
9. **No policy here.** No mapping into vg types, no routing, remapping, deadzones or
   smoothing, no host permission changes, no device writes before step 9.

### Architecture-agnostic rules

The same source must build and behave the same on any 64-bit or 32-bit Linux target the
Rust toolchain supports. Nothing in the code names an architecture.

1. **No `cfg(target_arch)`** anywhere outside `crates/sys`, and inside it only if a kernel
   ABI difference forces it, with a comment naming the header that differs.
2. **Kernel structs come from `libc` (or `rustix`) definitions, never hand-written layouts
   or hard-coded sizes.** In particular, read `struct input_event` as `libc::input_event`,
   whose time fields differ between 64-bit targets, 32-bit targets and 32-bit targets with
   64-bit `time_t`. Convert to the crate's own timestamp type in one function.
3. **ioctl request numbers are computed from the struct type with the `_IOR`/`_IOW`
   helpers** (`size_of::<T>()`), never written as literal numbers.
4. **Read buffers are sized as a multiple of `size_of::<libc::input_event>()`**; a short or
   partial read is an error case with a test, not an assumption.
5. **Native endianness only at the kernel boundary.** Fixtures and every serialized format
   store decoded values (type, code, value, time) as JSON numbers, never raw bytes, so a
   fixture recorded on one host replays on any other.
6. **Bitmaps from `EVIOCGBIT`/`EVIOCGKEY` are arrays of `c_ulong` in native byte order.**
   Size the buffer in `c_ulong` words and test bit `n` as word `n / BITS`, bit `n % BITS`,
   with `BITS = 8 * size_of::<c_ulong>()`. That is correct for 32-bit, 64-bit, little- and
   big-endian targets; byte-wise decoding is only correct on little-endian.
7. **Integer widths are explicit.** Event values are `i32`, codes `u16`, types `u16`,
   timestamps a crate type built from seconds and nanoseconds; no `usize` or `c_long` leaks
   into the public API.
8. **String ioctls return bytes, not `c_char`.** `c_char` is unsigned on aarch64 and signed
   on x86-64. Read `EVIOCGNAME`, `EVIOCGPHYS` and `EVIOCGUNIQ` into a `[u8]` buffer and
   decode with `CStr::from_bytes_until_nul`, then lossy UTF-8. Never cast through `c_char`.
9. **Edge cases as they occur.** When CI on the other architecture, or a new host, shows a
   difference, fix the root cause in the shared code, add a test that pins the case (a unit
   test with a constructed `input_event`, or a fixture), and note it in
   `docs/PORTABILITY.md`. Do not add per-architecture code paths to make a test pass.

The input-event read wrapper in `crates/sys` pins libc 1.0.0-alpha.5 for
`input_event`. This binding gives the timestamp fields consistent names across
time32 and time64 layouts. The existing ioctl wrappers use libc 0.2. The
[upstream input-event binding](https://github.com/rust-lang/libc/blob/1.0.0-alpha.5/src/unix/linux_like/linux/mod.rs#L98)
defines the kernel layout.

### Fixture format v2

One JSON file per recording, versioned (`"format": "gamepad-capture/fixture@2"`):
sanitized evidence, advertised controls with `input_absinfo` ranges, a baseline, then a
timed script of steps: `frame` (events with relative time), `overrun` (a `SYN_DROPPED`
with the post-resync state), `unplug` (optionally mid-frame), `replug`. Replay and live
backends must produce identical `Event` sequences for the same script, ignoring wall-clock
fields. Sanitizing replaces `uniq`, phys and sysfs paths with stable placeholders.

controller-protocol-research pins gamepadcapture at `f36be41` for its `evdev_trace_json`
fixtures. Do not edit that repo. In step 6, write a short migration note in
`docs/FIXTURE_FORMAT.md` that Anders can use to open the corpus PR.

## Acceptance details from issue #28

Emit an explicit synchronization-loss indication on `SYN_DROPPED`, then emit
`Resynced` after reading the complete kernel snapshot. Preserve the timestamp on
each event as well as the frame boundary and delivery timestamps.
