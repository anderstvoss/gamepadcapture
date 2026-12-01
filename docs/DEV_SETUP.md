# Linux development setup

Use the pinned Rust 1.95.0 toolchain and run the format, Clippy and test commands
in the [README](../README.md). CI also checks the workspace with Rust 1.85.
The workspace checks need no controller or input-device access.

## Environment check for live development

Run these read-only checks on the dev host. Before sharing results, remove
hostnames, local paths, account names, device identifiers and addresses.

```sh
uname -srvm
cat /etc/os-release
rustup show
rustup toolchain list
df -h --output=avail,size .
df -h /tmp
test -w /dev/uinput && echo 'uinput is writable'
test -d /sys/module/uinput && echo 'uinput is present in sysfs'
for node in /dev/input/event*; do
    if test -r "$node"; then
        echo 'an event node is readable'
        break
    fi
done
```

The virtual-kernel tier needs writable `/dev/uinput` and read access to the
gamepad’s evdev node. The host owner can load the kernel module if needed with
`sudo modprobe uinput`. On a dedicated test host where the owner approves
read access to all input devices, the owner can run
`sudo usermod -aG input "$USER"` and then sign out and back in. For narrower
access, the host owner can arrange a device-specific udev `uaccess` rule
limited to the test controller and the active local session. A group-based
uinput rule needs the account in the group named by the installed rule.
Agents document requirements and leave host configuration to the owner.

The [vg-driver instructions](../tools/vg-driver/README.md) build the separate
harness and run the opt-in ioctl and Linux-reader tests. The harness creates and closes its own
virtual pad. The hardware tier requires a real controller and follows
[hardware validation](HARDWARE_VALIDATION.md).

## HID fuzzing

With a nightly toolchain and a C++ compiler, run the same target as CI from
the repository root.

```sh
cargo +nightly install cargo-fuzz --version 0.13.2 --locked
cargo +nightly fuzz run hid_descriptor_report --fuzz-dir fuzz -- -max_total_time=60
```

Share only synthetic or sanitized inputs. Review any generated artifact before
sharing it.
