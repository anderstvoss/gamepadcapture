# gamepadcapture rebuild: execution plan

**Prepared:** 2026-11-29. **Baseline:** `anderstvoss/gamepadcapture` `main` at `f36be41`.
**Drives:** [gamepadcapture#28](https://github.com/anderstvoss/gamepadcapture/issues/28) (specs S1 to S10 for the virtualgamepad passthrough proof of concept).
**Related:** [virtualgamepad#450](https://github.com/anderstvoss/virtualgamepad/issues/450) (mirror tracking), vg ADR-0024 (host-output stream), vg ADR-0025 (input model), vg#344 (host-output journal).

This file is meant to be committed as `docs/REBUILD_PLAN.md` in the first PR. It is the
working plan for a coding agent on any supported Linux dev host (the arm64 VM or an
x86-64 machine). Each step below is one PR unless it says otherwise. Do the steps in order;
a later step may start when the earlier step's exit check passes on the host you are
working on and in CI.

## 1. Decisions already made (do not reopen)

| # | Decision | Source |
| --- | --- | --- |
| D1 | First family and transport: Xbox Series controller over USB (Linux `xpad`, `045e:0b12`), mirrored to vg's Xbox Series `linux.uinput` realization | Issue 28 |
| D2 | Input first. Rumble back to the pad is stage B (step 9) | Issue 28 |
| D3 | The mirror glue lives in GamepadManager (a separate repo). gamepadcapture never depends on vg; vg never depends on gamepadcapture | Issue 28 |
| D4 | In-process vg Direct mode | Issue 28 |
| D5 | Latency is measured and reported, not gated | Issue 28 |
| D6 | gamepadcapture has no consumers. Tear up and rebuild freely; breaking changes are fine | Anders, 2026-11-28 |
| D7 | Drop the `evdev` crate. Kernel calls go through a small in-repo ioctl crate | Anders, 2026-11-29 |
| D8 | Develop on either the arm64 VM or x86-64 Linux. The code is architecture-agnostic by design, so no step needs manual checks on both. Architecture-specific problems are fixed as they show up, with a regression test | Anders, 2026-11-29 |
| D9 | Use virtualgamepad uinput pads for automated live fixturing; real controllers when available | Anders |

## 2. Defaults pending Anders's answers

Proceed with these. If Anders answers differently, follow his answer.

| Question | Default |
| --- | --- |
| HID parser (`src/hid.rs`, its fuzz target) | Park it unchanged as its own crate `gamepad-capture-hid`, outside the PoC path |
| `gamepad-tester` GUI (`src/tester.rs`, `src/bin/gamepad-tester.rs`, `eframe`) | Delete. Recoverable from the `legacy-0.1` tag. Latency reporting moves into `capture-lab` |
| Toolchain | Pin `1.95.0` in `rust-toolchain.toml` to match vg; keep `rust-version = "1.85"` and add a CI job that checks the MSRV |
| Where the vg-driven live harness lives | For now, `tools/vg-driver/` in this repo as a **separate Cargo workspace** (not a member of the main workspace, never a dependency of any gamepadcapture crate). It can move to GamepadManager later |
| Self-hosted runner | Do not register one. Write the CI job for it disabled (`if: false`), like vg's `privileged-linux` job |
| Release tag for the PoC | `v0.2.0` |

## 3. Target design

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
session.wait(Some(Duration::from_millis(5)))?; // or poll session.as_fd() in your own epoll
for event in session.drain() {
    match event {
        Event::Attached { source, evidence, access, baseline } => {}
        Event::Frame { source, seq, events, kernel_time, delivered_at } => {}
        Event::Resynced { source, seq, snapshot } => {}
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

## 4. Test tiers

| Tier | What | Where it runs | How it is gated |
| --- | --- | --- | --- |
| Replay | Contract suite against the replay backend and fixtures | Your dev host and every PR in CI (CI also covers the other architecture automatically) | Default `cargo test` |
| Virtual-kernel | Same contract suite against the Linux backend, with `vg-driver` creating and driving a vg Xbox Series uinput pad | Whichever dev host you are on; later a self-hosted runner | `cargo test -p gamepad-capture-linux --features live -- --ignored`, needs `GC_VG_DRIVER=<path to built vg-driver>` |
| Hardware | Real Xbox Series pad on USB | Any host with the pad attached (VM via USB passthrough or bare metal) | Manual, `capture-lab` |

Label results by tier. A vg uinput pad is not bound by the `xpad` driver, so its driver
name, phys and sysfs topology (S8 evidence) differ from a real pad; tests must not assert
hardware values from a virtual pad. A virtual-kernel pass shows gamepadcapture handles an
`xpad`-shaped evdev node; it is not hardware evidence and must not be recorded as such.

## 5. Steps

### Step 0: environment check (no PR)

Record in your report on the tracking issue (see ground rules; no serials, paths or addresses):
`uname -a`, distro and version, `rustup show`, whether `/dev/uinput` exists and is
writable, whether `/dev/input/event*` is readable, and whether the `uinput` module is
loaded. If access is missing, stop and give Anders the exact commands (input group or a
udev `uaccess` rule, `modprobe uinput`). Do not change host configuration yourself.

### Step 1: reset (PR 1)

- First, before deleting anything: create and push the annotated tag `legacy-0.1` at
  `f36be41` (`git tag -a legacy-0.1 f36be41 -m "Last commit before the rebuild (#28)"`,
  then `git push origin legacy-0.1`). Anders approved this on 2026-11-30. If the tag
  already exists, check it points at `f36be41` and leave it. (The dependabot PRs were
  already closed on 2026-11-30.)
- Remove the old crate. Create the workspace with the crates above as empty skeletons
  that build. Move `src/hid.rs` to `crates/hid` unchanged and keep its fuzz target building.
- Add `docs/adr/ADR-0001-rebuild.md` (decisions D1 to D9 and why), `ARCHITECTURE.md`
  (section 3 above), this file as `docs/REBUILD_PLAN.md`, and `docs/DEV_SETUP.md` (step 0
  setup as dev-only steps). Rewrite `AGENTS.md` and `README.md` for the new layout; drop
  `ARCHITECTURE_SPEC.md`, `IMPLEMENTATION_PLAN.md` and `REVIEW_AND_ARCHITECTURE.md`.
  Keep `HARDWARE_VALIDATION.md` and the fixture sanitizing rules, updated.
- Toolchain: pin 1.95.0, `rust-version = "1.85"`, workspace lints (`clippy::all` and
  `pedantic` deny, `unsafe_code = "forbid"` everywhere except `crates/sys`).
- CI: fmt, clippy and tests on `ubuntu-latest`, plus the same build and replay tests on
  `ubuntu-24.04-arm` as an automatic safety net (nobody runs that by hand); an MSRV check on 1.85;
  keep `cargo deny` and `cargo audit`. Fix `fuzz.yml` (it fails because `cargo install
  cargo-fuzz` runs under the pinned toolchain instead of nightly; confirm, then use
  `cargo +nightly`).
- Keep CodeQL, gitleaks, Scorecard and SBOM workflows working.

**Exit:** all workflows green.

### Step 2: ioctl crate (PR 2)

- Implement the step 2 to 4 ioctls in `crates/sys` with typed errors and size asserts.
- Live tests (`--features live`, `#[ignore]`) open a uinput device created by `vg-driver`
  and check each call. Build `tools/vg-driver` in this step: it depends on vg pinned by
  commit, creates `create_xbox_series(CreationOptions::new(RealizationId::LINUX_UINPUT), ..)`,
  prints the new event node and sysfs path as one JSON line on stdout, reads a fixture v2
  script (or a minimal script until step 6) and applies frames with `set_inputs`/`commit`,
  and closes the pad on `unplug` or EOF. Find the node by diffing `/dev/input` before and
  after creation if vg does not report it.

**Exit:** replay CI green; live tests pass on your dev host (record which).

### Step 3: Linux reader and discovery (PR 3)

- Reader: non-blocking reads of `input_event`, frame assembly per `SYN_REPORT`,
  `SYN_DROPPED` handling as in rule 3, `CLOCK_MONOTONIC` set on open.
- Discovery: sysfs enumeration, provenance, evidence, driver name. Port the logic and
  tests from legacy `src/linux.rs` (`is_virtual_sysfs`, grab outcomes).
- Hotplug: `inotify` on `/dev/input`, short retry on `EACCES` while udev sets permissions.

**Exit:** live smoke test on your dev host: vg pad discovered as virtual, admitted by
path, grabbed, frames read with monotonic timestamps; unplug seen.

### Step 4: core state and session, S1 to S8 (PR 4, may split)

- State machine, `Session`, `Policy`, `Levels`, ids and evidence as in section 3.
- Port legacy `src/session.rs` tests (hotplug reconciliation, error isolation, grab
  contention) into `testkit` as backend-independent contract tests.
- Replay tests for every S1 to S8 bullet in issue 28, including: physical plus virtual pad
  with the same VID/PID opens only the physical one; trigger held at open shows in the
  baseline; press and release in consecutive frames arrive as two frames; overrun yields
  `Resynced` with correct state; mid-frame unplug drops the partial frame; reconnect gets a
  new `SourceId`.

**Exit:** all contract tests green on replay (CI) and live (your dev host).

### Step 5: Xbox Series fixture, S9 (PR 5)

- Fixture format v2, sanitizer, and a converter from legacy fixtures
  (`xbox-series-usb-observed-input.json`).
- Synthetic `xpad` `045e:0b12` fixture covering every button including Guide (`BTN_MODE`)
  and Share, both sticks at extremes, both triggers 0 to 1023, the D-pad as `xpad` reports
  it, a press and release in consecutive frames, an overrun with resync, and a mid-frame
  unplug.
- `vg-driver` plays the same fixture; the live run must produce the same events as replay.
- `docs/FIXTURE_FORMAT.md` with the corpus migration note.

**Exit:** the S9 fixture passes the contract suite on replay (CI) and live (your dev host).

### Step 6: capture-lab and live CI job (PR 6)

- `capture-lab`: `list`, `inspect <node>`, `record <node> --out <fixture>` (sanitized by
  default), `latency <node>` reporting p50/p99 of kernel time to `delivered_at`.
- Add a disabled `live` CI job for a future `[self-hosted, linux, uinput]` runner that
  builds `vg-driver` and runs the live tier.

**Exit:** `capture-lab` works against a vg pad on your dev host.

### Step 7: docs and release (PR 7)

- README, AGENTS.md, ARCHITECTURE.md and ADRs match the code. Add a migration note from
  issue 28's old type names to the new ones.
- Prepare the `v0.2.0` release notes. Ask Anders before pushing the tag.

**Exit:** issue 28's S1 to S9 and docs checkboxes can be ticked.

### Step 8: hardware smoke run, S10 (needs Anders and a real pad)

- Write `docs/HARDWARE_SMOKE.md`: a checklist Anders runs with `capture-lab` on whichever
  host has the pad attached: grab, baseline, every control, unplug and
  replug, latency. Record kernel, distro and controller firmware.
- When Anders supplies a recording, sanitize it, add it to the suite, and report latency
  against p50 < 0.5 ms and p99 < 2 ms per host (reported, not gated).

### Step 9: stage B, rumble (after vg#344 lands)

- `EVIOCSFF`/`EVIOCRMFF` and `EV_FF` play in `crates/sys`. A rumble handle borrowed from the
  exclusive lease; only when the device advertises `FF_RUMBLE`; never probed by default.
- Every write returns an outcome with a correlation token and kernel acceptance. Never claim
  the motor ran.
- Live test: vg pad's host-output journal as the source, gamepadcapture writing to a second
  vg pad standing in for the physical one; hardware confirmation by Anders.

## 6. Ground rules

- Read `AGENTS.md` (after step 1, the new one) before each step.
- One focused PR per step. Branch from current `main`. CI must be green before asking for
  review. Never merge your own PR.
- Develop on whichever host you are on. Do not run manual checks on a second architecture;
  CI covers it, and a failure there is fixed under architecture-agnostic rule 9.
- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`
  and `cargo test --workspace --all-features` before every push; run the live tier on the
  VM for steps 2 to 6.
- No host configuration changes, no `sudo`, no udev rules installed. Document them instead.
- No writes to any device except the step 9 rumble path. No feature reports, firmware or
  pairing commands.
- No real serials, Bluetooth addresses, phys paths or private captures in commits.
- Never mark a capability or profile hardware-verified without a sanitized hardware
  recording in the suite.
- If something in this plan is wrong or blocked, stop that step and report what you found
  and what you propose. Do not silently change scope.
- Run state must survive a switch between dev hosts. The record the next run reads is a
  report comment on the `Repo: rebuild progress (tracking)` issue (linking #28): step, PR,
  commit, checks run and on which host, and the next blocker. `.agents/project-memory.md`
  (gitignored) is local scratch only.
