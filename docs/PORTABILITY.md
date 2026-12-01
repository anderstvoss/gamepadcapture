# Portability

## libc input-event binding

`crates/sys` pins `libc = "=1.0.0-alpha.5"`, renamed `libc-event`, only for
`input_event`. libc 0.2 uses either `time: timeval` or
`input_event_sec` and `input_event_usec`, selected by an internal 64-bit-time
configuration. The alpha exposes those two field names uniformly. Other
bindings continue to use libc 0.2 and Rustix.

When libc 1.0 ships stable, migrate to it, remove the rename and exact alpha
pin, and rerun the replay suite in CI on arm64 and x86-64.
