# ADR 0001 · Rebuild for the passthrough proof of concept

**Status** Accepted. See [issue #28](https://github.com/anderstvoss/gamepadcapture/issues/28)
and the [execution plan](../REBUILD_PLAN.md).

| Decision | Rationale |
| --- | --- |
| D1. Start with Xbox Series over USB and virtualgamepad’s Xbox Series `linux.uinput` realization | Linux `xpad` exposes the native controls used by the virtual realization. This allows the first mirror to use an identity map. |
| D2. Deliver input first and defer rumble to stage B | The input path can be proved independently of the ordered host-output journal. |
| D3. Put mirror glue in GamepadManager | This keeps mapping and routing with the manager and keeps the capture and virtual-controller repositories independently testable. |
| D4. Use in-process virtualgamepad Direct mode | This keeps the first slice in one process and defers broker integration. |
| D5. Report latency without gating | The first gate establishes correctness. Representative hardware measurements can inform later budgets. |
| D6. Allow breaking changes and reset the workspace | The legacy crate has no consumers. The legacy tag preserves its source and fixtures for reference. |
| D7. Replace the `evdev` dependency with a small ioctl crate | The sys crate isolates the kernel ABI and the unsafe code needed to query and control it. |
| D8. Develop on either supported Linux host | CI checks x86-64 and arm64 from the same source. Architecture regressions get shared-code fixes and regression coverage. |
| D9. Use virtualgamepad uinput pads for the virtual-kernel tier | The virtual pad makes driver-independent evdev lifecycle tests repeatable. Physical hardware provides the final `xpad` evidence. |

The [architecture](../../ARCHITECTURE.md) records the capture contract and
portability rules.
