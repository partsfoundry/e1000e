# Bring-up order

This crate makes no register access of its own. A driver performs the bring-up below with its own
volatile accesses to base address register 0 (BAR0), and calls the crate where the list names it.
[`DataPlane::start`](../src/data_plane.rs) programs both rings from the region's bus address and
enables receive and transmit itself, so the caller never writes a ring base. It refuses a device
whose receive or transmit is already enabled, or whose bus mastering is off.

## 82574L (QEMU's `-device e1000e`)

The order follows FreeBSD's `em_reset`, `em_initialize_receive_unit` and
`em_initialize_transmit_unit`, reduced to what a polled driver with legacy descriptors needs.

1. Enable bus mastering in the function's Peripheral Component Interconnect (PCI) command register. QEMU receives nothing without it.
2. Mask every interrupt: write all ones to `INTERRUPT_CLEAR_MASK_REGISTER` (`IMC`), then read
   `INTERRUPT_CAUSE_READ_REGISTER` (`ICR`) to clear what is pending.
3. Reset: set `DEVICE_CONTROL_GLOBAL_RESET` in `DEVICE_CONTROL_REGISTER` (`CTRL`), wait for the
   bit to read as clear, then mask the interrupts and read `ICR` again. FreeBSD's
   `e1000_reset_hw_82571` does the same, with a 10-millisecond wait before the reset.
4. Tell management firmware a driver has the device: set `EXTENDED_DEVICE_CONTROL_DRIVER_LOAD` in
   `EXTENDED_DEVICE_CONTROL_REGISTER`.
5. Link: set `DEVICE_CONTROL_SET_LINK_UP` and `DEVICE_CONTROL_AUTO_SPEED_DETECTION_ENABLE` in
   `CTRL`. `is_link_up` reads `DEVICE_STATUS_LINK_UP` in `DEVICE_STATUS_REGISTER`, which says when
   the link is up.
6. The station address: read `RECEIVE_MAC_ADDRESS_0_LOW_REGISTER` and
   `RECEIVE_MAC_ADDRESS_0_HIGH_REGISTER` and pass both to `station_mac_address_from_receive_words`.
7. Clear the multicast table: write zero to each of the `MULTICAST_TABLE_ARRAY_ENTRIES` 32-bit
   entries from `MULTICAST_TABLE_ARRAY_REGISTER` on.
8. Legacy receive descriptors: clear `RECEIVE_FILTER_CONTROL_EXTENDED_DESCRIPTORS_ENABLE` in
   `RECEIVE_FILTER_CONTROL_REGISTER`. The crate parses only the legacy format.
9. Configure, still disabled: write `receive_control_register_value()` to
   `RECEIVE_CONTROL_REGISTER`, `transmit_control_register_value()` to `TRANSMIT_CONTROL_REGISTER`
   and `transmit_inter_packet_gap_register_value()` to `TRANSMIT_INTER_PACKET_GAP_REGISTER`.
   Neither control value carries its enable bit.
10. `DataPlane::new` with the region and the registers, then `DataPlane::start`. It posts every
    receive buffer, writes both rings' base (the region's bus address plus
    `layout::RECEIVE_RING_OFFSET_BYTES` or `layout::TRANSMIT_RING_OFFSET_BYTES`), length, head and
    tail, moves the receive tail and sets `RCTL.EN` and `TCTL.EN`. The data plane owns the region
    from here on; `DataPlane::stop`, or dropping it, switches receive and transmit off and waits
    for the device to stop mastering the bus before the region comes back.

[qemu.md](qemu.md) runs this list under QEMU, one line per step, from `tests/qemu-smoke/`.

A split driver does steps 1 to 9 in its kernel half and maps only `RECEIVE_QUEUE_PAGE` and
`TRANSMIT_QUEUE_PAGE` into the stack half, which calls step 10 and everything after it; the ring
base registers are in those pages. Starting and stopping the device also reach three registers of
page 0 (`CTRL`, `RCTL` and `TCTL`), and stopping reads `STATUS` as well, so the stack half either
maps that page too or has its `Hardware` ask the kernel half to make them.

## I219 (Sunrise Point)

The I219 needs FreeBSD's three passes from `platform_controller_hub::sequence` around the same
steps. Its module documentation names the FreeBSD function each one follows and every place the
port departs from it.

1. At attach: `sequence::initialize_physical_layer_device_workarounds`.
2. Before any reset: `flush::empty_descriptor_rings`, given the region an earlier data plane
   programmed the rings from, which needs the transmit and receive rings already at their bases and
   of their lengths if the device asks for a flush. It borrows the region; the data plane takes it
   later.
3. `sequence::global_reset`, which also writes the packet buffer allocation.
4. Steps 2, 4, 6 and 7 of the 82574L list.
5. `sequence::initialize_hardware` with `sequence::AdvertisedSpeeds::All`, which also sets up
   the copper link.
6. Steps 8 and 9 of the 82574L list.
7. `DataPlane::new` and `DataPlane::start`, then `sequence::transmit_errata` once transmit is on.
8. `link::check_for_copper_link` with a `link::LinkWatch` built from the platform's latency limits
   (PCI configuration offsets `0xA8` and `0xAA`), called on every link status change and
   periodically, as FreeBSD's `em_if_update_admin_status` calls it. Call
   `LinkWatch::note_link_status_change` when the device reports one. A check that is not due returns
   `LinkReport::NotChecked` without touching the device.

## Counting frames

Four counters in `registers` say what crossed the wire, independent of the rings:
`GOOD_PACKETS_RECEIVED_COUNT_REGISTER`, `GOOD_PACKETS_TRANSMITTED_COUNT_REGISTER`,
`CYCLIC_REDUNDANCY_CHECK_ERROR_COUNT_REGISTER` and `MISSED_PACKET_COUNT_REGISTER`. Each is 32 bits
and clears when it is read, so a driver adds every read to a running total of its own.
`sequence::initialize_hardware` does not clear them, so read each once and discard it before step
10 of the 82574L list. They sit in BAR0's page at `0x4000`, outside `RECEIVE_QUEUE_PAGE` and
`TRANSMIT_QUEUE_PAGE`, so in a split driver it is the kernel half that reads them.
