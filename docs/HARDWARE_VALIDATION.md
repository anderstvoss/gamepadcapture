# Physical input validation

The first hardware smoke test uses an Xbox Series controller over USB with
Linux’s `xpad` driver. Run it after the replay and virtual-kernel tiers pass.
The [rebuild plan](REBUILD_PLAN.md) defines the smoke-test gate and
[issue #28](https://github.com/anderstvoss/gamepadcapture/issues/28) defines
the acceptance criteria. Step 1 makes no hardware support claim.

Record the distribution, kernel, transport, driver and controller firmware.
Use the planned `capture-lab` workflow to record:

1. The obtained exclusive grab and the kernel-read baseline, including a
   control held when capture starts.
2. Every button, both sticks and triggers through their travel, and D-pad
   directions and diagonals. Include a press and release in consecutive frames.
3. Unplug during activity and reconnect. Check the detach and the new
   connection identity.
4. Capture-segment latency on the test host. Report p50 and p99 against the
   targets in issue #28.

Record that the exclusive evdev grab applies to the opened evdev node.
Joystick nodes, hidraw, and SDL HIDAPI can still expose the controller.
Keep virtual-kernel results labeled separately because the virtual pad does
not use the physical controller’s driver or topology.

Remove serials, addresses, unique identifiers, host paths and personal
observations before sharing. Retain native control codes, ranges, event values
and timing in the sanitized artifact. Add the representative recording to
the regression suite and note deviations by firmware and driver before
marking any capability hardware-verified.

The initial hardware run is input-only. Rumble requires the capability-gated
workflow in step 9. Record kernel acceptance and physical observations as
distinct outcomes.
