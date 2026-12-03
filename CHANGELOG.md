# Changelog

Dates are UTC. One line per release, what changed and why, so a reader of the diff has the
sentence beside it.

## 0.1.0-pre.7

- The weekly fuzz run is not opted in: the crate ships an `unsafe trait`, and crash inputs are public.
  The run was red instead of fuzzing. `README.md` says how to run the fuzz by hand.
- Breaking: names ruled 2026-12-03. The word is `id` everywhere in a name, also inside an expanded
  acronym: `physical_layer_device::read_identifier_at_device_number` is
  `read_id_at_device_number`, and `PHYSICAL_LAYER_DEVICE_IDENTIFIER_WORD_1_REGISTER` and
  `..._WORD_2_REGISTER` are `PHYSICAL_LAYER_DEVICE_ID_WORD_1_REGISTER` and `..._ID_WORD_2_REGISTER`.
  The specification spellings stay as doc aliases.

## 0.1.0-pre.6

- The interrupt throttle (`INTERRUPT_THROTTLING_REGISTER_VALUE`) is 488 units of 256 ns, at most
  8,004 interrupts a second, in place of 195 (at most 20,032). 488 is OpenBSD's `DEFAULT_ITR` and
  matches FreeBSD's default rate; the crate's sources are BSD drivers and Intel's manuals, and the
  old value had no source among them. At 1000 Mbit/s one interrupt now covers about 10 full-size
  frames of the 64 receive descriptors, and the latency it can add is at most 124.9 µs. The
  register facts, device ids and control words cite OpenBSD's `if_em_hw.h` and `pcidevs`; every
  value agrees with them, and none changed.
- Breaking: the crate takes the name `e1000e_ethernet` in place of `e1000e`, before its first
  publication. The package, the library and every path change (`use e1000e_ethernet::...`), and the
  repository becomes partsfoundry/e1000e_ethernet. The pre-release tags already cut keep their names.
- Breaking: register offsets are `u32`, as in designware_ethernet and designware_mobile_storage.
  `Hardware::read`, `write` and `read_flash_status` take an `offset: u32`, and every register
  offset constant (those in `registers`, `platform_controller_hub::registers`, the flash register
  offsets, `RECEIVE_QUEUE_PAGE`, `TRANSMIT_QUEUE_PAGE`, `TAIL_IN_PAGE` and
  `flush::PCI_CONFIGURATION_DESCRIPTOR_RING_STATUS_REGISTER`) is `u32`. The offsets of the direct
  memory access region trait stay `u64`. The physical layer device registers were already `u32`.
- Breaking: the direct memory access (DMA) region reports its own bus address, and the data plane
  owns it. Every function in the crate is safe to call, and the only `unsafe` a caller writes is
  one `unsafe impl`. `DirectMemoryAccessRegion` is an `unsafe trait` with `direct_memory_access_bus_address`. Its
  `# Safety` section states the four promises an implementation makes. The bus address is where
  the device sees the memory, the memory is valid for the region's length, nothing else reaches
  it, and it stays mapped while the value lives. `DataPlane::new` and `try_new` take the region and
  the registers (`Tails` and `Hardware`) by value instead of a physical address, and `start`,
  `receive`, `transmit` and `can_transmit` no longer take them. `try_new` gives both back when the
  region would run past the top of the address space. `DataPlane::stop` switches receive and
  transmit off, sets bus master disable and waits up to 80 milliseconds for the device to stop
  mastering the bus, as OpenBSD's `em_disable_pciex_master` and FreeBSD's
  `e1000_disable_pcie_master_generic` do. It then returns the region
  and the registers. Its error is `StopError`, and the device keeps the region, leaked, when
  it never stops. Dropping a data plane does the same. `region`, `registers` and `registers_mut` reach what it
  owns. `flush::empty_descriptor_rings` borrows the region in place of a transmit ring address
  and writes the dummy descriptor through it, so `FlushSupport` loses `write_transmit_descriptor`
  and gains `barrier`.
- The receive half of `flush::empty_descriptor_rings` checks the device's receive ring (`RDBAL`,
  `RDBAH` and `RDLEN`) against the region's before it switches receive on, as the transmit half
  checks the transmit ring. When they differ it writes nothing more and returns the new
  `EmptiedRings::ForeignReceiveRing`, so the device never reads descriptors or writes a frame
  outside the region during the flush.
- Breaking: `DataPlane::start` programs the rings itself. It writes both rings' base, length, head
  and tail registers from the region's bus address, moves the receive tail, and then sets
  `RCTL.EN` and `TCTL.EN`. Before, the caller programmed the ring bases through `Hardware`, so the
  address the device used was still the caller's, unchecked against the region. `start` returns
  `Result<(), StartError>`, refusing without writing anything when receive or transmit is already
  enabled (`StartError::DeviceRunning`) or bus mastering is disabled
  (`StartError::BusMasteringDisabled`). `receive_control_register_value` and
  `transmit_control_register_value` no longer carry the enable bit, which is the data plane's to
  set. Before a successful start, `receive` returns `None`, `can_transmit` returns `false` and
  `transmit` returns the new `TransmitError::NotStarted`.
- Breaking: the names round, which also ratifies every other public name
  as built. `DataPlane::device` and `device_mut` are `registers` and `registers_mut`.
  `DeviceDidNotStop` is `StopError`, and `into_device` is `into_inner`; `StopError` implements
  `Display` and `core::error::Error` for every registers type, `Debug` or not.
  `DirectMemoryAccessRegion::bus_address`, which returned a `u64`, is
  `direct_memory_access_bus_address`, which returns a `memory_address_kinds::VirtualDeviceAddress`;
  the crate now depends on `memory_address_kinds`, pinned to a commit on its main.
  `LinkReport::Up`'s field `is_full_duplex` is `full_duplex`. `LinkWatch::link_status_changed` is
  `note_link_status_change`. The crate drops `link::MAXIMUM_FRAME_SIZE_BYTES`, and `MAXIMUM_FRAME_BYTES`
  at the crate root is the one frame size. `AdvertisedSpeeds::Every` is `All`. In
  `BringUpObservation`, `PointerGapRaised { from }` is `{ previous }` and
  `LinkPhysicalLayerDeviceAccessFailed { offset, error }` is `{ offset, source }`.
  `acknowledge_interrupt` is `read_and_clear_interrupt_causes` (alias `ICR`), and its
  documentation says that the read clears every set cause bit, so a second read loses them. The
  old spellings carry no alias.

## 0.1.0-pre.5

- The receive ring has 64 descriptors (`RECEIVE_ENTRIES`), up from 16, so the ring holds a full
  65,535-byte Transmission Control Protocol (TCP) receive window: 45 segments of 1460 bytes, 46
  descriptors with the one the ring holds back. The descriptors take 1,024 bytes of their page,
  and the region grows to 42 pages (`layout::DIRECT_MEMORY_ACCESS_REGION_PAGES`), up from 18, for
  128 KiB of receive buffers. A caller that sizes its region from that constant needs no change.
- Breaking: `platform_controller_hub::sequence::initialize_hardware` and `setup_copper_link` take
  an `AdvertisedSpeeds`, which speeds the copper link offers its partner. `Every` is what both
  advertised before; `HundredMegabitsPerSecondOnly` and `TenMegabitsPerSecondOnly` let a bench
  bring the link up at a speed below gigabit with autonegotiation still on. Provisional names.
- Receive can wait on an interrupt. `enable_receive_interrupts` writes the moderation values
  (`INTERRUPT_THROTTLING_REGISTER_VALUE`, `RECEIVE_DELAY_TIMER_REGISTER_VALUE`,
  `RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER_VALUE`), whose doc comments give the latency and rate each
  buys, and then unmasks `RECEIVE_INTERRUPT_CAUSES`; `acknowledge_interrupt` reads `ICR`.
  `registers` names `RECEIVE_DELAY_TIMER_REGISTER` and `RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER`.
  The simulator latches causes in `ICR` until a read clears them. Provisional names.
- `platform_controller_hub::link::check_for_copper_link` ports FreeBSD's I219 link-up half
  (`e1000_check_for_copper_link_ich8lan`): the speed-dependent gap and physical layer device
  settings, the latency tolerance report, K1 and the K0s timer, so a link that comes up is set for
  its speed as FreeBSD sets it. Provisional names.
- Breaking: `DataPlane`'s two counters are private, read through `DataPlane::dropped()` and
  `DataPlane::dropped_for_lack_of_room()`, so a caller can no longer write them and the counts
  can move without breaking a caller.
- Breaking: the device table `DEVICE_IDS` is private. `is_supported_device` and `model_name`
  answer what a probe asks, and the table can grow a field without breaking a caller.
- `is_link_up` reads the link-up bit of Device Status, so a caller does not repeat the register and
  the mask. Provisional name.
- `DataPlane::try_new` returns `None` where `DataPlane::new` panics, a region that would run past
  the top of the physical address space. Provisional name.
- `#![forbid(unsafe_code)]` states that the crate has no `unsafe`, and the compiler holds it there.
- Examples on `DataPlane` (one frame each way) and on `sequence::initialize_hardware` (the I219
  bring-up order), and `examples/host_ring.rs` returns its errors with `?` rather than `expect`.
- Every public function that returns a `Result` has an `# Errors` section naming which error it
  returns and when.
- The manifest names its documentation, docs.rs.
- The package carries the crate, its example, its documents and the licenses (36 files, from 73),
  leaving out the repository's workflows, hooks, falsification patches and lint settings.

## 0.1.0-pre.4

- Removed the unused `KUMERAN_MODE_CONTROL_REGISTER`. It can return when a workaround for the
  Kumeran interconnect (K1 or link stall) needs it.
- The doc comments of `DataPlane::dropped` and `DataPlane::dropped_for_lack_of_room` say what each
  counts and that a caller reads them.

## 0.1.0-pre.3

- `Tails` lets an implementation hold a receive tail write back and store a later value in its
  place. Under QEMU with the Kernel Virtual Machine (KVM), one `RDT` store per burst of 15
  frames drains the burst 15 to 19 times faster than one store per frame; `docs/qemu.md` has the measurement and the smoke test repeats it.
- A third cargo-fuzz target, `e1000e_receive_ring`, drives `DataPlane::receive` against a device
  that fills descriptors in order and one that writes any status word anywhere.
- The frame-error, end-of-packet and refused-page assertions have their own Kani harnesses and
  falsification patches.

## 0.1.0-pre.2

- Breaking rename: the management data input output names spell it `io`. The two transaction bits
  are `MANAGEMENT_DATA_IO_TRANSACTION_READY` and `MANAGEMENT_DATA_IO_TRANSACTION_ERROR`, and the
  two accessors are `read_management_data_io` and `write_management_data_io`. The old spellings
  have no alias.
- A frame may carry a virtual local area network (VLAN) tag, so `MAXIMUM_FRAME_BYTES` is 1518. The
  receive statistics count the frames dropped for the caller's room (`dropped_for_lack_of_room`).
- The crate names the interrupt vocabulary: the `INTERRUPT_CAUSE_*` bits, `INTERRUPT_THROTTLING_REGISTER`
  and `INTERRUPT_SET_MASK_REGISTER`, each with its specification mnemonic as a search alias.
- The receive cursor has a proof: one read, from the consumed slot, within the caller's room.

## 0.1.0-pre.1

- First version.
- A bare-metal smoke test in `tests/qemu-smoke/` runs the data plane under QEMU's `-device e1000e`. `docs/qemu.md` says how to run it and what a pass prints.
- Two cargo-fuzz targets in `fuzz/`: the transmit ring against a device that writes arbitrary status words, and the descriptor ring flush against arbitrary register values.

## BUGS

- The template's lag check guards the CI pin, not this file; a change that matters to a user of
  the crate belongs in a release line here.
