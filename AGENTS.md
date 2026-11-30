# GamepadCapture agent guide

Read [README.md](README.md), [ARCHITECTURE.md](ARCHITECTURE.md), and
[docs/REBUILD_PLAN.md](docs/REBUILD_PLAN.md) before each rebuild step. Read
[docs/DEV_SETUP.md](docs/DEV_SETUP.md) before live work and
[docs/HARDWARE_VALIDATION.md](docs/HARDWARE_VALIDATION.md) and
[tests/fixtures/README.md](tests/fixtures/README.md) before changing fixtures or
recording hardware evidence.

- Work on one step per PR from current `main`. Use the exit checks in the
  rebuild plan and leave merging to the owner. Keep unrelated work intact.
- Use the checks in the README before each push. CI covers x86-64 and arm64.
  Run the virtual-kernel tier on the current dev host for steps 2 through 6.
- Preserve native values and frame order. GamepadManager owns identity policy,
  mapping and routing. Keep the virtualgamepad live driver in a separate
  workspace.
- Forbid unsafe Rust outside `crates/sys`. Follow the kernel ABI rules in the
  architecture, and document why each unsafe operation in `crates/sys` is sound.
- Keep host configuration read-only. Give setup commands to the owner. Device
  writes are limited to the capability-gated rumble path planned for step 9.
- Keep real serials, addresses, physical paths and private captures out of
  commits and progress reports. Hardware validation requires a sanitized
  physical recording and regression coverage.
- Record the host, step, PR, commit, checks and next blocker on the rebuild
  tracking issue linked from [#28](https://github.com/anderstvoss/gamepadcapture/issues/28).
  Record material milestones in the gitignored `.agents/project-memory.md`.
  Omit private identifiers and host paths from both records.
