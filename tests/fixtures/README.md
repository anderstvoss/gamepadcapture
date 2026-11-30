# Regression fixtures

Use fixture-local indexes or opaque tokens in place of host paths, physical
topology, unique identifiers, serials and Bluetooth addresses. Keep private
captures and personal observations out of the repository. Keep native codes,
values and ranges. Mark synthetic inputs explicitly.

- `xbox-series-usb-observed-input.json` is a retained version-1 observation
  from a USB capture. Timestamps were removed. Step 5 will use it as converter
  input. The retained observation does not establish hardware validation.
- The synthetic HID descriptor and report fixture lives under
  [the HID crate’s tests](../../crates/hid/tests/fixtures). It retains the
  version-1 format and is replayed by the parked parser tests.
- The [rebuild plan](../../docs/REBUILD_PLAN.md) defines the future version-2
  fixture and its replay contract. Follow the
  [physical validation process](../../docs/HARDWARE_VALIDATION.md) for new
  hardware evidence.
