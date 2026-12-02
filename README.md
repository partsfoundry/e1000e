# e1000e_ethernet

[![check](https://github.com/partsfoundry/e1000e_ethernet/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/partsfoundry/e1000e_ethernet/actions/workflows/ci.yml?query=branch%3Amain)
[![proofs](https://github.com/partsfoundry/e1000e_ethernet/actions/workflows/proofs.yml/badge.svg?branch=main)](https://github.com/partsfoundry/e1000e_ethernet/actions/workflows/proofs.yml?query=branch%3Amain)
[![license](https://img.shields.io/badge/license-%28MIT%20OR%20Apache--2.0%29%20AND%20BSD--3--Clause%20AND%20BSD--2--Clause-blue.svg)](https://github.com/partsfoundry/e1000e_ethernet#license)
[![minimum Rust version](https://img.shields.io/badge/rust-1.88%2B-blue.svg)](https://github.com/partsfoundry/e1000e_ethernet/blob/main/Cargo.toml)

The logic of a driver for Intel's e1000e network controllers, the 82574L that QEMU's `-device
e1000e` presents and the Sunrise Point I219, with no register access of its own. It holds the
register offsets and bits, the descriptor formats and the direct memory access (DMA) region's
layout. It also holds the whole receive and transmit ring logic behind two small traits
(`DirectMemoryAccessRegion` and `Tails`), and the I219 bring-up sequences ported from FreeBSD's
Intel shared code and its `if_em.c` driver. You supply the volatile register accesses and the DMA
memory; everything computed from them is here, `no_std`, and tested on the host against a simulated
device.

## Getting started

`cargo build` and `cargo test` need no setup beyond a Rust toolchain at the minimum version below.
The Kani proofs under "What is proven" are the only part that needs extra tools.

## EXAMPLES

Claim a device, then judge each receive descriptor's status word before trusting its length.
This example is a doctest, so `cargo test` runs it.

```rust
use e1000e_ethernet::{
    RECEIVE_STATUS_DESCRIPTOR_DONE, RECEIVE_STATUS_END_OF_PACKET, ReceiveVerdict, VENDOR_INTEL,
    is_supported_device, model_name,
    receive_verdict,
};

assert!(is_supported_device(VENDOR_INTEL, 0x10d3));
assert_eq!(model_name(0x10d3), Some("82574L (QEMU's e1000e)"));

let word = |len: u64, status: u8| len | (status as u64) << 32;
let done = RECEIVE_STATUS_DESCRIPTOR_DONE | RECEIVE_STATUS_END_OF_PACKET;
assert_eq!(receive_verdict(word(60, done), 1518), ReceiveVerdict::Frame(60));
assert_eq!(receive_verdict(word(60, 0), 1518), ReceiveVerdict::NotYet);
assert_eq!(receive_verdict(word(0xffff, done), 1518), ReceiveVerdict::Drop);
```

For the rings, implement `DirectMemoryAccessRegion` over the DMA memory, and `Tails` and
`Hardware` over the registers. Hand both to `DataPlane::new`, which owns them, then drive it with
`start`, `receive` and `transmit`. `start` programs both rings' base, length, head and tail
registers from the region's own bus address, then enables receive and transmit. The device learns
where the rings are only from the region. `start` refuses a device whose receive or transmit is
already enabled. `DirectMemoryAccessRegion` is an `unsafe trait`, and its
implementation makes four promises. The bus address it reports is where the device sees the
memory, the memory is valid for the region's length, nothing else reaches it, and it stays mapped
while the value lives. That `unsafe impl` is the only `unsafe` a caller writes; every function in
the crate is safe to call. `DataPlane::stop`, or dropping the data plane, switches receive and
transmit off and waits for the device to stop mastering the bus before the region is released; a
device that never stops keeps its region, which is then leaked. Each trait's documentation states
the rest of the contract: every access volatile, and the barrier each architecture needs.
[`examples/host_ring.rs`](examples/host_ring.rs) drives both rings against a fake device
(`cargo run --example host_ring`), and [`docs/bring-up.md`](docs/bring-up.md) gives the register
order a driver performs before `start`. [`docs/qemu.md`](docs/qemu.md) runs the same data plane
against QEMU's emulated 82574L from a small bare-metal program, `tests/qemu-smoke/`, which sends a
frame and receives the reply.

## What is proven

These Kani harnesses cover the input a device or a caller controls.

- `proofs::a_delivered_frame_always_fits_the_buffer_and_the_room`: for every status word a device
  can write and every caller buffer size, a frame that `receive_verdict` delivers fits both the
  receive buffer and the caller's space.
- `proofs::a_written_descriptor_with_a_frame_error_is_dropped`: `receive_verdict` drops every
  descriptor the device has written with a receive frame error bit set, whatever its length.
- `proofs::a_written_descriptor_without_end_of_packet_is_dropped`: `receive_verdict` drops every
  descriptor the device has written without end of packet, so a frame split across descriptors
  never reaches the caller.
- `proofs::every_ring_offset_is_inside_the_region`: for any index, every descriptor and buffer
  offset lies inside its part of the DMA region.
- `platform_controller_hub::physical_layer_device::proofs::a_paged_access_selects_the_offsets_own_page_and_register`:
  every paged access to the physical (PHY) layer device names a PHY address that exists, the
  offset's own register and the offset's own page.
- `platform_controller_hub::physical_layer_device::proofs::a_paged_access_refuses_every_page_this_port_does_not_carry`:
  the access plan refuses every offset on page 1 through 767, on the host wakeup page 800 or on
  any page above 0x7ff.
- `receive_proofs::a_receive_reads_only_its_own_slot_and_no_more_than_the_caller_has_room_for`:
  the device rewrites every status word at each read and the caller's buffer is any size. One
  `receive` then reads frame bytes at most once. It reads only the buffer of the descriptor it
  consumed, only as many bytes as the frame it returns, and never more than the caller's room. It
  leaves the cursor on the descriptor after the last one consumed.
- `proofs::one_receive_examines_at_most_one_lap_of_the_ring`: whatever the device writes, one
  `receive` reads at most one status word per descriptor in the ring, so it always returns.
- `ring_proofs::the_transmit_ring_never_writes_what_the_device_holds`: against a device that
  completes descriptors in order, `transmit` never writes a descriptor or buffer the device holds,
  and it reports `Full` only when every other slot is the device's.
- `platform_controller_hub::non_volatile_memory::proofs::a_word_read_stays_in_range_for_every_strap`:
  for every strap value and every word, a read past the shadow RAM fails before it touches any
  register, and every other read lands inside the bank the signature chose.

The proofs need Kani, which `rustup` does not install. Run `cargo install --locked
kani-verifier --version 0.68.0`, then `cargo kani setup`. The setup step downloads a model
checker, so it needs network access. CI uses version 0.68.0, and another version may verify
differently. Setup also downloads the Kani release's pinned nightly Rust toolchain and a C Bounded
Model Checker (CBMC) bundle. A full `cargo kani` run takes about nine minutes on a desktop machine. It prints an
unstable-feature warning and an "unsupported constructs" note about code the proofs never reach, and
it still succeeds.

Rerun them with `cargo kani`, or one of them with `cargo kani --harness <name>`. Each harness has
a falsification record at `falsifications/<module.path>.<harness>.patch`. Applying it with
`patch -p1 < <file>` from the crate root makes that harness fail at its own assertion, which shows
the proof checks something; the patch header names the assertion. `patch -R -p1 < <file>` takes it
out again.

The simulated device tests the non-volatile memory (NVM) reads, the reset, the ultra-low-power (ULP)
and PHY workaround sequences, and transmit descriptor status. No model checker covers them.

## Sources

The offsets, bits, descriptor layouts and control words are OpenBSD's `sys/dev/pci/if_em_hw.h`
(rev 1.104), and the device ids are OpenBSD's `sys/dev/pci/pcidevs` (rev 1.2147); every value
agrees with them. FreeBSD's BSD-licensed `sys/dev/e1000/` is the cross-check:
`e1000_regs.h`, and the SPT (Sunrise Point) class of `e1000_api.c`, which OpenBSD's
`em_set_mac_type` (`if_em_hw.c`) matches as `em_pch_spt`. That class holds every I219 id the crate
claims and two Comet Lake ids (`0x0d53`, `0x0d55`) the crate does not claim. Intel's 8254x Software
Developer's Manual (317453, revision 4.0) describes the registers the 82574L shares with that family.

QEMU's `hw/net/e1000e_core.c` and `hw/net/e1000x_common.c` say what the emulated 82574L does with
them. QEMU uses legacy descriptors unless software sets `RFCTL.EXTEN`, and it receives only with
`RCTL.EN`, link up and bus mastering.

The receive interrupt moderation values (`INTERRUPT_THROTTLING_REGISTER_VALUE` and the two
receive delay timers) cite the defaults of OpenBSD's and FreeBSD's `if_em.h` as facts; the crate
copies the code of neither.

The author did not read Intel's own I219 datasheet. Where the I219 likely differs from the 82574L,
the item says so.

The I219 needs a port rather than a reading of registers. It is a media access control (MAC) block
inside the platform controller hub, talking to a separate PHY that it shares with the Management Engine,
and it carries workarounds that only field exposure finds. For `platform_controller_hub`, the author read
only FreeBSD's Intel shared code (BSD-3-Clause) and its `if_em.c` and `if_em.h` (BSD-2-Clause).
The author did not consult Linux's `e1000e`, which is GPL, for any of it. Each item in
`platform_controller_hub` names the FreeBSD function it follows.

The author read everything from `sys/dev/e1000/` on FreeBSD's `main`: `ultra_low_power`, `flush`
and `reset` on 2026-10-04, the rest on 2026-10-05. The last commit touching `e1000_ich8lan.c`
then was 46cf612d (2026-08-30). The author copied the notice of `if_em.c` and `if_em.h` from
`freebsd/freebsd-src@9da2c05a748f` and compared it against that source on 2026-11-04.

## BUGS

- One receive and one transmit queue. Only receive can wait on an interrupt
  (`enable_receive_interrupts`, `read_and_clear_interrupt_causes`); transmit completion and link status
  change stay polled, their causes masked. No checksum offload, segmentation offload or jumbo
  frames.
- That `ICR` latches each cause until read, and that the device holds its next message until
  then, is QEMU's 82574L as measured and the simulator as modeled. It is not yet read from an I219.
- The receive ring has 64 descriptors (`RECEIVE_ENTRIES`) and the transmit ring 16
  (`TRANSMIT_ENTRIES`), fixed by constants that shape the region's layout and the proofs. A later
  version may change that.
- The largest frame is 1518 bytes (`MAXIMUM_FRAME_BYTES`): 1500 bytes of payload, the Ethernet
  header and one virtual local area network (VLAN) tag. A frame with two tags is dropped on receive
  and refused on transmit.
- The test doubles are private to the crate's tests. `examples/host_ring.rs` is the fake to start
  from.
- The crate claims only the 82574L and the Sunrise Point I219 ids (`is_supported_device`). Later platform
  controller hub (PCH) generations need workarounds this crate does not carry.
- The I219's link-up half (`platform_controller_hub::link::check_for_copper_link`) has run on
  one I219 at three speeds: the Sunrise Point `8086:15e3` (PHY id `0x015400a0`) on the machine
  xenon. At 1000 Mbit/s, at commit `e203164` on 2026-11-28 (UTC), four checks before link reported
  a latency tolerance of zero. At link up the check raised the pointer gap from 8, reported
  `0x08b9` (about 189 us) with a 3 KiB high-water mark, and returned `Up` at 1000 Mbit/s full
  duplex. It noted no clock gate, `HV_PM_CTRL` or Energy Efficient Ethernet failure, and frames
  then passed with no cyclic redundancy check (CRC) errors and none missed. At 100 and 10 Mbit/s,
  at commit `f3c619f` on 2026-11-28 (UTC), each boot advertised only the speed under test, at both
  duplexes, with autonegotiation on. The check returned `Up` at that speed, full duplex, after
  reporting `0x0c3a` with a 3 KiB high-water mark at 100 Mbit/s and `0x1003` with 23 KiB at
  10 Mbit/s, and frames then passed with no CRC errors and none missed. The maintainers keep the
  console logs. Only the simulator checks half duplex and other I219 parts, and no run has
  measured what K1 or the K0s timer does to receive latency. It does not configure flow control
  and never turns Energy Efficient Ethernet on.
- One I219 has run the crate with a cable: a Sunrise Point I219 (`8086:15e3`) on the machine
  xenon, cabled to a gigabit switch, at commit `a583ffe` on 2026-11-28 (UTC). The three passes
  returned, and `Hardware::note` received `ManagementEngineUltraLowPowerExit`,
  `PhysicalLayerDeviceReached` and `LocalAreaNetworkConnectedDeviceConfigured`, in that order.
  `DEVICE_STATUS_LINK_UP` rose with the PHY's link, at 1000 Mbit/s full duplex, without the link-up
  half. Frames passed on receive and on transmit: the controller counted 71846 good frames received
  and 35780 transmitted, with no CRC errors and none missed. Only the simulator, which is this
  crate's reading of FreeBSD, checks other I219 parts.
- Legacy descriptors on the I219 are an assumption from the 8254x lineage.
- CI does not run the three fuzz targets in `fuzz/`. A crash input would be public before its fix, so the weekly run
  fuzzes only crates that ship no `unsafe`, and `DirectMemoryAccessRegion` is an `unsafe trait` here. Run
  each by hand: `cargo +nightly fuzz run <target>`, with the names from `cargo fuzz list`.

## Minimum Rust version

Rust 1.88.

## License

Licensed under either of MIT ([LICENSE-MIT](LICENSE-MIT)) or Apache-2.0
([LICENSE-APACHE](LICENSE-APACHE)), at your option. The files under `src/platform_controller_hub/`
adapt FreeBSD's Intel shared code and `if_em.c` and `if_em.h`. They also carry Intel's BSD-3-Clause
notice ([LICENSE-BSD-3-Clause-Intel](LICENSE-BSD-3-Clause-Intel)) and the BSD-2-Clause notice of
`if_em.c` and `if_em.h` (Intel, Nicole Graziano, Kevin Bowling;
[LICENSE-BSD-2-Clause-FreeBSD](LICENSE-BSD-2-Clause-FreeBSD)). A binary redistribution must
reproduce both notices. Their
SPDX expression is `BSD-2-Clause AND BSD-3-Clause`. The manifest's `license` field names all three:
`(MIT OR Apache-2.0) AND BSD-3-Clause AND BSD-2-Clause`.
