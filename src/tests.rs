//! The crate's host tests.

use std::vec;
use std::vec::Vec;

use super::*;

const PHYSICAL_ADDRESS: u64 = 0x8000_0000;

/// A simulated 82574L: the region as bytes, the tails as the driver wrote them, and a device
/// side that consumes posted receive descriptors and completed transmit ones the way the
/// hardware does (head chases tail).
struct SimulatedDevice {
    memory: Vec<u8>,
    receive_tail: u32,
    transmit_tail: u32,
    receive_head: u16,
    transmit_head: u16,
    barriers: usize,
    sent: Vec<Vec<u8>>,
}

impl DirectMemoryAccessRegion for SimulatedDevice {
    fn read_u64(&self, offset: u64) -> u64 {
        let o = offset as usize;
        u64::from_le_bytes(self.memory[o..o + 8].try_into().unwrap())
    }
    fn write_u64(&mut self, offset: u64, value: u64) {
        let o = offset as usize;
        self.memory[o..o + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn read_bytes(&self, offset: u64, out: &mut [u8]) {
        let o = offset as usize;
        out.copy_from_slice(&self.memory[o..o + out.len()]);
    }
    fn write_bytes(&mut self, offset: u64, source: &[u8]) {
        let o = offset as usize;
        self.memory[o..o + source.len()].copy_from_slice(source);
    }
}

struct TailRegisters<'a>(&'a mut u32, &'a mut u32, &'a mut usize);
impl Tails for TailRegisters<'_> {
    fn set_receive_tail(&mut self, value: u32) {
        *self.0 = value;
    }
    fn set_transmit_tail(&mut self, value: u32) {
        *self.1 = value;
    }
    fn barrier(&mut self) {
        *self.2 += 1;
    }
}

impl SimulatedDevice {
    fn new() -> SimulatedDevice {
        SimulatedDevice {
            memory: vec![0xa5; layout::DIRECT_MEMORY_ACCESS_REGION_BYTES as usize],
            receive_tail: 0,
            transmit_tail: 0,
            receive_head: 0,
            transmit_head: 0,
            barriers: 0,
            sent: Vec::new(),
        }
    }
    fn with<R>(
        &mut self,
        action: impl FnOnce(&mut SimulatedDevice, &mut TailRegisters<'_>) -> R,
    ) -> R {
        let (mut receive_tail, mut transmit_tail, mut b) =
            (self.receive_tail, self.transmit_tail, self.barriers);
        let r = action(
            self,
            &mut TailRegisters(&mut receive_tail, &mut transmit_tail, &mut b),
        );
        (self.receive_tail, self.transmit_tail, self.barriers) = (receive_tail, transmit_tail, b);
        r
    }
    /// The device receives `frame` off the wire with `status` and `errors`, if it owns a
    /// descriptor; false when the ring is full (head has caught the tail).
    fn deliver(&mut self, frame: &[u8], length: u16, status: u8, errors: u8) -> bool {
        if u32::from(self.receive_head) == self.receive_tail {
            return false;
        }
        let d = layout::receive_descriptor(self.receive_head);
        let buffer_physical_address = self.read_u64(d);
        let off = buffer_physical_address - PHYSICAL_ADDRESS;
        assert_eq!(
            off,
            layout::receive_buffer(self.receive_head),
            "a descriptor names a foreign buffer"
        );
        self.write_bytes(off, frame);
        self.write_u64(
            d + 8,
            length as u64 | (status as u64) << 32 | (errors as u64) << 40,
        );
        self.receive_head = (self.receive_head + 1) % RECEIVE_ENTRIES;
        true
    }
    /// The device sends every descriptor up to the tail and writes `DD` back.
    fn drain_transmit(&mut self) {
        while u32::from(self.transmit_head) != self.transmit_tail {
            self.send_one();
        }
    }
    /// The device sends the descriptor at its head and writes `DD` back.
    fn send_one(&mut self) {
        let d = layout::transmit_descriptor(self.transmit_head);
        let buffer_physical_address = self.read_u64(d);
        let word = self.read_u64(d + 8);
        assert_eq!((word >> 24) as u8, TRANSMIT_COMMAND);
        let len = (word & 0xffff) as usize;
        let mut f = vec![0; len];
        self.read_bytes(buffer_physical_address - PHYSICAL_ADDRESS, &mut f);
        self.sent.push(f);
        self.write_u64(d + 8, word | (TRANSMIT_STATUS_DESCRIPTOR_DONE as u64) << 32);
        self.transmit_head = (self.transmit_head + 1) % TRANSMIT_ENTRIES;
    }
}

fn started() -> (SimulatedDevice, DataPlane) {
    let mut simulator = SimulatedDevice::new();
    let mut data_plane = DataPlane::new(PHYSICAL_ADDRESS);
    simulator.with(|s, r| data_plane.start(s, r));
    (simulator, data_plane)
}

fn frame(tag: u8, length: usize) -> Vec<u8> {
    (0..length).map(|k| tag ^ k as u8).collect()
}

const GOOD: u8 = RECEIVE_STATUS_DESCRIPTOR_DONE | RECEIVE_STATUS_END_OF_PACKET;

#[test]
fn start_posts_every_receive_buffer_but_one_and_names_only_its_own_buffers() {
    let (simulator, _) = started();
    assert_eq!(simulator.receive_tail, u32::from(RECEIVE_ENTRIES - 1));
    for i in 0..RECEIVE_ENTRIES {
        let d = layout::receive_descriptor(i);
        assert_eq!(
            simulator.read_u64(d),
            PHYSICAL_ADDRESS + layout::receive_buffer(i)
        );
        assert_eq!(
            simulator.read_u64(d + 8),
            0,
            "a stale status would read as a frame"
        );
    }
    assert!(
        simulator.barriers >= 1,
        "the tail was written with no barrier before it"
    );
}

#[test]
fn frames_arrive_in_order_across_many_laps_of_the_ring() {
    let (mut simulator, mut data_plane) = started();
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for n in 0..5 * RECEIVE_ENTRIES as usize {
        let f = frame(n as u8, 60 + n % 1400);
        assert!(
            simulator.deliver(&f, f.len() as u16, GOOD, 0),
            "ring full at frame {n}"
        );
        let got = simulator.with(|s, r| data_plane.receive(s, r, &mut out));
        assert_eq!(got, Some(f.len()));
        assert_eq!(&out[..f.len()], &f[..]);
        assert_eq!(
            simulator.with(|s, r| data_plane.receive(s, r, &mut out)),
            None
        );
    }
    assert_eq!(data_plane.dropped(), 0);
}

#[test]
fn a_full_ring_holds_all_but_one_and_drains_completely() {
    let (mut simulator, mut data_plane) = started();
    let mut delivered = 0;
    while simulator.deliver(&frame(1, 64), 64, GOOD, 0) {
        delivered += 1;
    }
    assert_eq!(delivered, RECEIVE_ENTRIES - 1);
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for _ in 0..delivered {
        assert_eq!(
            simulator.with(|s, r| data_plane.receive(s, r, &mut out)),
            Some(64)
        );
    }
    // Every slot was handed back, so the device can fill the ring again.
    let mut again = 0;
    while simulator.deliver(&frame(2, 64), 64, GOOD, 0) {
        again += 1;
    }
    assert_eq!(again, RECEIVE_ENTRIES - 1);
}

#[test]
fn a_lying_or_bad_descriptor_is_dropped_and_the_ring_moves_on() {
    let (mut simulator, mut data_plane) = started();
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    assert!(simulator.deliver(&frame(1, 64), 0xffff, GOOD, 0)); // longer than any buffer
    assert!(simulator.deliver(&frame(2, 64), 64, RECEIVE_STATUS_DESCRIPTOR_DONE, 0)); // no end of packet
    assert!(simulator.deliver(&frame(3, 64), 64, GOOD, 0x01)); // CRC error
    assert!(simulator.deliver(&frame(4, 8), 8, GOOD, 0)); // shorter than a header
    let f = frame(5, 99);
    assert!(simulator.deliver(&f, 99, GOOD, 0));
    assert_eq!(
        simulator.with(|s, r| data_plane.receive(s, r, &mut out)),
        Some(99)
    );
    assert_eq!(&out[..99], &f[..]);
    assert_eq!(data_plane.dropped(), 4);
}

#[test]
fn a_frame_larger_than_the_callers_room_is_dropped_not_truncated() {
    let (mut simulator, mut data_plane) = started();
    assert!(simulator.deliver(&frame(1, 600), 600, GOOD, 0));
    let mut small = [0u8; 576];
    assert_eq!(
        simulator.with(|s, r| data_plane.receive(s, r, &mut small)),
        None
    );
    assert_eq!(data_plane.dropped(), 1);
    assert_eq!(data_plane.dropped_for_lack_of_room(), 1);
}

#[test]
fn a_device_that_overwrote_the_buffer_physical_address_gets_it_back_on_repost() {
    let (mut simulator, mut data_plane) = started();
    assert!(simulator.deliver(&frame(1, 64), 64, GOOD, 0));
    simulator.write_u64(layout::receive_descriptor(0), 0xdead_0000);
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    assert_eq!(
        simulator.with(|s, r| data_plane.receive(s, r, &mut out)),
        Some(64)
    );
    assert_eq!(
        simulator.read_u64(layout::receive_descriptor(0)),
        PHYSICAL_ADDRESS + layout::receive_buffer(0)
    );
}

#[test]
fn transmit_sends_exact_bytes_and_reports_full_until_the_device_catches_up() {
    let (mut simulator, mut data_plane) = started();
    let mut queued = Vec::new();
    loop {
        // A bound, so a transmit that never reports a full ring fails here instead of hanging.
        assert!(
            queued.len() < TRANSMIT_ENTRIES as usize,
            "the ring never filled"
        );
        let f = frame(queued.len() as u8, 60 + queued.len() * 90);
        match simulator.with(|s, r| data_plane.transmit(s, r, &f)) {
            Ok(()) => queued.push(f),
            Err(TransmitError::Full) => break,
            Err(e) => panic!("{e:?}"),
        }
    }
    assert_eq!(queued.len(), TRANSMIT_ENTRIES as usize - 1);
    assert!(!data_plane.can_transmit(&mut simulator));
    simulator.drain_transmit();
    assert_eq!(simulator.sent, queued);
    assert!(data_plane.can_transmit(&mut simulator));
    // And the ring keeps going round.
    for n in 0..3 * TRANSMIT_ENTRIES as usize {
        let f = frame(n as u8, MAXIMUM_FRAME_BYTES);
        simulator
            .with(|s, r| data_plane.transmit(s, r, &f))
            .unwrap();
        simulator.drain_transmit();
        assert_eq!(simulator.sent.last(), Some(&f));
    }
}

/// **A descriptor the device has sent frees exactly one slot.** The device sends one frame of a
/// full ring, so one more frame fits and the ring is full again, the clean cursor having moved
/// one step and no further.
#[test]
fn one_sent_descriptor_frees_exactly_one_slot() {
    let (mut simulator, mut data_plane) = started();
    let f = frame(7, 60);
    for _ in 0..TRANSMIT_ENTRIES - 1 {
        simulator
            .with(|s, r| data_plane.transmit(s, r, &f))
            .unwrap();
    }
    assert!(!data_plane.can_transmit(&mut simulator));
    simulator.send_one();
    assert!(data_plane.can_transmit(&mut simulator));
    simulator
        .with(|s, r| data_plane.transmit(s, r, &f))
        .unwrap();
    assert_eq!(
        simulator.with(|s, r| data_plane.transmit(s, r, &f)),
        Err(TransmitError::Full)
    );
}

/// A base whose region would wrap the address space is refused at once, not when a buffer
/// address first overflows; the highest base that fits is accepted.
#[test]
fn a_region_running_past_the_top_of_physical_memory_is_refused() {
    let highest = u64::MAX - layout::DIRECT_MEMORY_ACCESS_REGION_BYTES;
    let _ = DataPlane::new(highest);
    assert!(std::panic::catch_unwind(|| DataPlane::new(highest + 1)).is_err());
    assert!(DataPlane::try_new(highest).is_some());
    assert!(DataPlane::try_new(highest + 1).is_none());
    assert!(DataPlane::try_new(u64::MAX).is_none());
}

#[test]
fn transmit_refuses_empty_and_oversized_frames() {
    let (mut simulator, mut data_plane) = started();
    assert_eq!(
        simulator.with(|s, r| data_plane.transmit(s, r, &[])),
        Err(TransmitError::BadLength)
    );
    let big = vec![0u8; MAXIMUM_FRAME_BYTES + 1];
    assert_eq!(
        simulator.with(|s, r| data_plane.transmit(s, r, &big)),
        Err(TransmitError::BadLength)
    );
    assert_eq!(simulator.transmit_tail, 0, "a refused frame moved the tail");
}

#[test]
fn the_layout_fits_its_pages_and_the_rings_fit_theirs() {
    assert_eq!(layout::DIRECT_MEMORY_ACCESS_REGION_PAGES, 18);
    assert!(
        RECEIVE_ENTRIES as u64 * 16 <= PAGE_BYTES && TRANSMIT_ENTRIES as u64 * 16 <= PAGE_BYTES
    );
    assert_eq!(
        RECEIVE_ENTRIES as u64 * 16 % 128,
        0,
        "RDLEN must be a multiple of 128"
    );
    assert_eq!(
        TRANSMIT_ENTRIES as u64 * 16 % 128,
        0,
        "TDLEN must be a multiple of 128"
    );
    assert!(MAXIMUM_FRAME_BYTES as u64 <= BUFFER_BYTES);
    assert_eq!(layout::RECEIVE_BUFFERS_OFFSET_BYTES % PAGE_BYTES, 0);
    assert_eq!(layout::TRANSMIT_BUFFERS_OFFSET_BYTES % PAGE_BYTES, 0);
}

#[test]
fn the_queue_pages_hold_the_tails_and_not_the_control_registers() {
    assert_eq!(
        registers::RECEIVE_DESCRIPTOR_TAIL_REGISTER & !0xfff,
        RECEIVE_QUEUE_PAGE
    );
    assert_eq!(
        registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER & !0xfff,
        TRANSMIT_QUEUE_PAGE
    );
    assert_eq!(
        registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER - TRANSMIT_QUEUE_PAGE,
        TAIL_IN_PAGE
    );
    // The finding: base and tail share a page, so the split cannot keep ring placement.
    assert_eq!(
        registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER & !0xfff,
        RECEIVE_QUEUE_PAGE
    );
    for r in [
        registers::DEVICE_CONTROL_REGISTER,
        registers::DEVICE_STATUS_REGISTER,
        registers::RECEIVE_CONTROL_REGISTER,
        registers::TRANSMIT_CONTROL_REGISTER,
        registers::INTERRUPT_CLEAR_MASK_REGISTER,
        registers::INTERRUPT_SET_MASK_REGISTER,
        registers::INTERRUPT_THROTTLING_REGISTER,
        registers::RECEIVE_MAC_ADDRESS_0_LOW_REGISTER,
        registers::RECEIVE_MAC_ADDRESS_0_HIGH_REGISTER,
        registers::RECEIVE_FILTER_CONTROL_REGISTER,
        registers::CYCLIC_REDUNDANCY_CHECK_ERROR_COUNT_REGISTER,
        registers::MISSED_PACKET_COUNT_REGISTER,
        registers::GOOD_PACKETS_RECEIVED_COUNT_REGISTER,
        registers::GOOD_PACKETS_TRANSMITTED_COUNT_REGISTER,
    ] {
        let page = r & !0xfff;
        assert!(
            page != RECEIVE_QUEUE_PAGE && page != TRANSMIT_QUEUE_PAGE,
            "{r:#x} is mapped"
        );
    }
}

#[test]
fn the_station_mac_address_reads_from_entry_zero_and_refuses_an_invalid_one() {
    // QEMU's default, 52:54:00:12:34:56, as RAL/RAH hold it.
    let receive_mac_address_low = u32::from_le_bytes([0x52, 0x54, 0x00, 0x12]);
    let receive_mac_address_high =
        u32::from_le_bytes([0x34, 0x56, 0, 0]) | RECEIVE_MAC_ADDRESS_HIGH_VALID;
    assert_eq!(
        station_mac_address_from_receive_words(receive_mac_address_low, receive_mac_address_high),
        Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56])
    );
    assert_eq!(
        station_mac_address_from_receive_words(
            receive_mac_address_low,
            receive_mac_address_high & !RECEIVE_MAC_ADDRESS_HIGH_VALID
        ),
        None
    );
    assert_eq!(
        station_mac_address_from_receive_words(0, RECEIVE_MAC_ADDRESS_HIGH_VALID),
        None
    );
    assert_eq!(
        station_mac_address_from_receive_words(0x01, RECEIVE_MAC_ADDRESS_HIGH_VALID),
        None,
        "a group address"
    );
}

#[test]
fn the_claimed_ids_are_intel_and_qemus_is_among_them() {
    assert!(is_supported_device(0x8086, 0x10d3));
    assert!(is_supported_device(0x8086, 0x15b7));
    assert!(
        !is_supported_device(0x10ec, 0x10d3),
        "a Realtek part with a colliding id"
    );
    assert!(
        !is_supported_device(0x8086, 0x100e),
        "the older e1000, a different register map"
    );
    assert_eq!(model_name(0x10d3), Some("82574L (QEMU's e1000e)"));
}

#[test]
fn the_control_words_carry_the_bits_the_device_needs() {
    assert_ne!(receive_control_register_value() & 0x2, 0, "RCTL.EN");
    assert_ne!(
        receive_control_register_value() & 0x8000,
        0,
        "broadcast, for the DHCP offer"
    );
    assert_eq!(
        receive_control_register_value() & 0x18,
        0,
        "never promiscuous"
    );
    assert_eq!(
        receive_control_register_value() & 0x0003_0000,
        0,
        "2048-byte buffers"
    );
    assert_ne!(transmit_control_register_value() & 0x2, 0, "TCTL.EN");
}

/// The three control words as whole values, so a field that lands at the wrong shift is caught
/// as well as a missing enable bit. `TCTL`: `EN`, `PSP`, `CT` 15 at bit 4, `COLD` 63 at bit 12. `TIPG`:
/// `IPGT` 8, `IPGR1` 8 at bit 10, `IPGR2` 6 at bit 20 (Linux's `DEFAULT_82543_TIPG_*`).
#[test]
fn the_control_words_are_linuxs_values_exactly() {
    assert_eq!(receive_control_register_value(), 0x0400_8002);
    assert_eq!(transmit_control_register_value(), 0x0003_f0fa);
    assert_eq!(
        transmit_control_register_value() >> 4 & 0xff,
        15,
        "collision threshold"
    );
    assert_eq!(
        transmit_control_register_value() >> 12 & 0x3ff,
        63,
        "collision distance"
    );
    assert_eq!(transmit_inter_packet_gap_register_value(), 0x0060_2008);
    assert_eq!(
        (
            transmit_inter_packet_gap_register_value() & 0x3ff,
            transmit_inter_packet_gap_register_value() >> 10 & 0x3ff,
            transmit_inter_packet_gap_register_value() >> 20 & 0x3ff
        ),
        (8, 8, 6)
    );
}

/// The single-bit control constants and the multicast table's length, as the numbers OpenBSD's
/// `sys/dev/pci/if_em_hw.h` writes them, so a bit that moves cannot agree with itself.
#[test]
fn the_control_bits_are_the_numbers_openbsd_writes() {
    assert_eq!(DEVICE_CONTROL_SET_LINK_UP, 0x0000_0040, "E1000_CTRL_SLU");
    assert_eq!(
        DEVICE_CONTROL_AUTO_SPEED_DETECTION_ENABLE, 0x0000_0020,
        "E1000_CTRL_ASDE"
    );
    assert_eq!(DEVICE_CONTROL_GLOBAL_RESET, 0x0400_0000, "E1000_CTRL_RST");
    assert_eq!(
        EXTENDED_DEVICE_CONTROL_DRIVER_LOAD, 0x1000_0000,
        "E1000_CTRL_EXT_DRV_LOAD"
    );
    assert_eq!(DEVICE_STATUS_LINK_UP, 0x0000_0002, "E1000_STATUS_LU");
    assert_eq!(
        RECEIVE_FILTER_CONTROL_EXTENDED_DESCRIPTORS_ENABLE, 0x0000_8000,
        "E1000_RFCTL_EXTEN"
    );
    assert_eq!(RECEIVE_MAC_ADDRESS_HIGH_VALID, 0x8000_0000, "E1000_RAH_AV");
    assert_eq!(
        registers::MULTICAST_TABLE_ARRAY_ENTRIES,
        128,
        "E1000_NUM_MTA_REGISTERS"
    );
}

/// Each of the five frame-error bits drops the frame on its own, so no one of them can fall out
/// of the mask unnoticed: CRC, symbol, sequence, carrier extension and receive data errors.
#[test]
fn every_frame_error_bit_drops_the_frame() {
    let good = |errors: u8| 60 | (GOOD as u64) << 32 | (errors as u64) << 40;
    assert_eq!(receive_verdict(good(0), 1514), ReceiveVerdict::Frame(60));
    for bit in [0x01, 0x02, 0x04, 0x10, 0x80] {
        assert_eq!(
            receive_verdict(good(bit), 1514),
            ReceiveVerdict::Drop,
            "error bit {bit:#04x}"
        );
    }
    // Bits 3 and 6 are not frame errors (TCP/UDP and IP checksum), and checksum offload is off.
    assert_eq!(
        receive_verdict(good(0x08 | 0x40), 1514),
        ReceiveVerdict::Frame(60)
    );
}

/// A transmit descriptor's command byte asks for all three things the ring depends on: end of
/// packet, the FCS appended, and a status write-back that `reclaim` waits for.
#[test]
fn the_transmit_command_is_end_of_packet_frame_check_sequence_and_report_status() {
    assert_eq!(TRANSMIT_COMMAND & 0x01, 0x01, "EOP");
    assert_eq!(TRANSMIT_COMMAND & 0x02, 0x02, "IFCS");
    assert_eq!(TRANSMIT_COMMAND & 0x08, 0x08, "RS");
    assert_eq!(TRANSMIT_COMMAND, 0x0b);
}

/// The descriptor status bits as the numbers OpenBSD's `sys/dev/pci/if_em_hw.h` writes them.
#[test]
fn the_descriptor_status_bits_are_the_numbers_openbsd_writes() {
    assert_eq!(RECEIVE_STATUS_DESCRIPTOR_DONE, 0x01, "E1000_RXD_STAT_DD");
    assert_eq!(RECEIVE_STATUS_END_OF_PACKET, 0x02, "E1000_RXD_STAT_EOP");
    assert_eq!(TRANSMIT_STATUS_DESCRIPTOR_DONE, 0x01, "E1000_TXD_STAT_DD");
}

/// Every buffer and descriptor index is reduced modulo its ring, and successive slots sit one
/// buffer or one descriptor apart inside their own range of the region, so two slots never
/// share memory and no index reaches past its ring.
#[test]
fn ring_slots_are_distinct_evenly_spaced_and_wrap() {
    for i in 0..2 * RECEIVE_ENTRIES {
        let next = (i + 1) % RECEIVE_ENTRIES;
        assert_eq!(
            layout::receive_buffer(i),
            layout::receive_buffer(i % RECEIVE_ENTRIES)
        );
        assert_eq!(
            layout::receive_descriptor(i),
            layout::receive_descriptor(i % RECEIVE_ENTRIES)
        );
        assert!(
            (layout::RECEIVE_BUFFERS_OFFSET_BYTES..layout::TRANSMIT_BUFFERS_OFFSET_BYTES)
                .contains(&layout::receive_buffer(i))
        );
        assert!(
            (layout::RECEIVE_RING_OFFSET_BYTES..layout::TRANSMIT_RING_OFFSET_BYTES)
                .contains(&layout::receive_descriptor(i))
        );
        if next != 0 {
            assert_eq!(
                layout::receive_buffer(next) - layout::receive_buffer(i % RECEIVE_ENTRIES),
                BUFFER_BYTES
            );
            assert_eq!(
                layout::receive_descriptor(next) - layout::receive_descriptor(i % RECEIVE_ENTRIES),
                16
            );
        }
    }
    for i in 0..2 * TRANSMIT_ENTRIES {
        let next = (i + 1) % TRANSMIT_ENTRIES;
        assert_eq!(
            layout::transmit_buffer(i),
            layout::transmit_buffer(i % TRANSMIT_ENTRIES)
        );
        assert_eq!(
            layout::transmit_descriptor(i),
            layout::transmit_descriptor(i % TRANSMIT_ENTRIES)
        );
        assert!(
            (layout::TRANSMIT_BUFFERS_OFFSET_BYTES..layout::DIRECT_MEMORY_ACCESS_REGION_BYTES)
                .contains(&layout::transmit_buffer(i))
        );
        assert!(
            (layout::TRANSMIT_RING_OFFSET_BYTES..layout::RECEIVE_BUFFERS_OFFSET_BYTES)
                .contains(&layout::transmit_descriptor(i))
        );
        if next != 0 {
            assert_eq!(
                layout::transmit_buffer(next) - layout::transmit_buffer(i % TRANSMIT_ENTRIES),
                BUFFER_BYTES
            );
            assert_eq!(
                layout::transmit_descriptor(next)
                    - layout::transmit_descriptor(i % TRANSMIT_ENTRIES),
                16
            );
        }
    }
    assert_eq!(
        layout::receive_buffer(0),
        layout::RECEIVE_BUFFERS_OFFSET_BYTES
    );
    assert_eq!(
        layout::transmit_buffer(0),
        layout::TRANSMIT_BUFFERS_OFFSET_BYTES
    );
    assert_eq!(
        layout::receive_descriptor(0),
        layout::RECEIVE_RING_OFFSET_BYTES
    );
    assert_eq!(
        layout::transmit_descriptor(0),
        layout::TRANSMIT_RING_OFFSET_BYTES
    );
}

/// `start` clears the whole transmit ring, so no descriptor holds the region's stale bytes
/// (the simulation fills it with `0xa5`), and the receive cursor names the slot `receive`
/// reads next.
#[test]
fn start_clears_the_transmit_ring_and_the_cursor_follows_receive() {
    let (mut simulator, mut data_plane) = started();
    for i in 0..TRANSMIT_ENTRIES {
        let d = layout::transmit_descriptor(i);
        assert_eq!(
            (simulator.read_u64(d), simulator.read_u64(d + 8)),
            (0, 0),
            "descriptor {i}"
        );
    }
    assert_eq!(data_plane.receive_cursor(), 0);
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for n in 1..=3u16 {
        assert!(simulator.deliver(&frame(1, 64), 64, GOOD, 0));
        assert_eq!(
            simulator.with(|s, r| data_plane.receive(s, r, &mut out)),
            Some(64)
        );
        assert_eq!(data_plane.receive_cursor(), n);
    }
}

#[test]
fn transmit_errors_say_which_limit_was_hit() {
    use std::string::ToString;

    assert_eq!(
        TransmitError::BadLength.to_string(),
        "the frame is empty or longer than the maximum frame size"
    );
    assert_eq!(
        TransmitError::Full.to_string(),
        "every transmit descriptor still belongs to the device"
    );
}

/// A device that keeps its receive ring full of frames the driver will not deliver (a CRC error on
/// a 64-byte frame). Each time the driver hands a slot back, the head, which sat one slot behind it,
/// is free to advance, and the device writes that slot at once. `refills` counts those writes.
struct RefillingDevice {
    simulator: SimulatedDevice,
    refills: u64,
}

impl DirectMemoryAccessRegion for RefillingDevice {
    fn read_u64(&self, offset: u64) -> u64 {
        self.simulator.read_u64(offset)
    }
    fn write_u64(&mut self, offset: u64, value: u64) {
        self.simulator.write_u64(offset, value);
        let ring = layout::receive_descriptor(0);
        let ring_end = ring + u64::from(RECEIVE_ENTRIES) * 16;
        if (ring..ring_end).contains(&offset) && (offset - ring) % 16 == 8 && value == 0 {
            let slot = ((offset - ring) / 16) as u16;
            let head = (slot + RECEIVE_ENTRIES - 1) % RECEIVE_ENTRIES;
            let crc_error = 64 | (GOOD as u64) << 32 | 0x01 << 40;
            self.simulator
                .write_u64(layout::receive_descriptor(head) + 8, crc_error);
            self.refills += 1;
        }
    }
    fn read_bytes(&self, offset: u64, out: &mut [u8]) {
        self.simulator.read_bytes(offset, out);
    }
    fn write_bytes(&mut self, offset: u64, source: &[u8]) {
        self.simulator.write_bytes(offset, source);
    }
}

#[test]
fn receive_returns_after_one_lap_of_frames_it_does_not_deliver() {
    let (mut simulator, mut data_plane) = started();
    for _ in 1..RECEIVE_ENTRIES {
        assert!(simulator.deliver(&frame(1, 64), 64, GOOD, 0x01));
    }
    assert!(
        !simulator.deliver(&frame(1, 64), 64, GOOD, 0x01),
        "the ring is full"
    );
    let mut device = RefillingDevice {
        simulator,
        refills: 0,
    };
    let (mut receive_tail, mut transmit_tail, mut barriers) = (0, 0, 0);
    let mut tails = TailRegisters(&mut receive_tail, &mut transmit_tail, &mut barriers);
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for call in 1..=3u32 {
        assert_eq!(data_plane.receive(&mut device, &mut tails, &mut out), None);
        assert_eq!(data_plane.dropped(), call * u32::from(RECEIVE_ENTRIES));
        assert_eq!(device.refills, u64::from(call) * u64::from(RECEIVE_ENTRIES));
    }
}

#[test]
fn the_interrupt_registers_and_cause_bits_sit_where_the_sources_put_them() {
    assert_eq!(registers::INTERRUPT_CAUSE_READ_REGISTER, 0xc0);
    assert_eq!(registers::INTERRUPT_THROTTLING_REGISTER, 0xc4);
    assert_eq!(registers::INTERRUPT_SET_MASK_REGISTER, 0xd0);
    assert_eq!(registers::INTERRUPT_CLEAR_MASK_REGISTER, 0xd8);
    assert_eq!(registers::RECEIVE_DELAY_TIMER_REGISTER, 0x2820);
    assert_eq!(registers::RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER, 0x282c);
    // The stack half holds the receive queue page, so it can reach both delay timers.
    for r in [
        registers::RECEIVE_DELAY_TIMER_REGISTER,
        registers::RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER,
    ] {
        assert_eq!(r & !0xfff, RECEIVE_QUEUE_PAGE);
    }
    assert_eq!(INTERRUPT_CAUSE_TRANSMIT_DESCRIPTOR_WRITTEN_BACK, 0x01);
    assert_eq!(INTERRUPT_CAUSE_TRANSMIT_QUEUE_EMPTY, 0x02);
    assert_eq!(INTERRUPT_CAUSE_LINK_STATUS_CHANGE, 0x04);
    assert_eq!(INTERRUPT_CAUSE_RECEIVE_SEQUENCE_ERROR, 0x08);
    assert_eq!(INTERRUPT_CAUSE_RECEIVE_DESCRIPTOR_MINIMUM_THRESHOLD, 0x10);
    assert_eq!(INTERRUPT_CAUSE_RECEIVE_OVERRUN, 0x40);
    assert_eq!(INTERRUPT_CAUSE_RECEIVE_TIMER, 0x80);
}

#[test]
fn a_frame_of_the_largest_size_with_a_vlan_tag_goes_both_ways() {
    assert_eq!(MAXIMUM_FRAME_BYTES, 14 + 4 + 1500);
    let (mut simulator, mut data_plane) = started();
    let f = frame(7, MAXIMUM_FRAME_BYTES);
    assert!(simulator.deliver(&f, MAXIMUM_FRAME_BYTES as u16, GOOD, 0));
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    assert_eq!(
        simulator.with(|s, r| data_plane.receive(s, r, &mut out)),
        Some(MAXIMUM_FRAME_BYTES)
    );
    assert_eq!(simulator.with(|s, r| data_plane.transmit(s, r, &f)), Ok(()));
    assert!(simulator.deliver(&frame(8, 1519), 1519, GOOD, 0));
    assert_eq!(
        simulator.with(|s, r| data_plane.receive(s, r, &mut out)),
        None
    );
    assert_eq!(data_plane.dropped(), 1);
    assert_eq!(data_plane.dropped_for_lack_of_room(), 0);
}

#[test]
fn a_caller_buffer_too_small_is_counted_apart_from_a_bad_frame() {
    let (mut simulator, mut data_plane) = started();
    assert!(simulator.deliver(&frame(1, 600), 600, GOOD, 0)); // good, but too big for the caller
    assert!(simulator.deliver(&frame(2, 64), 64, GOOD, 0x01)); // CRC error: bad whatever the room
    assert!(simulator.deliver(&frame(3, 8), 8, GOOD, 0)); // shorter than a header
    let mut small = [0u8; 576];
    assert_eq!(
        simulator.with(|s, r| data_plane.receive(s, r, &mut small)),
        None
    );
    assert_eq!(data_plane.dropped(), 3);
    assert_eq!(data_plane.dropped_for_lack_of_room(), 1);
}

/// Tails that keep the newest receive tail back instead of storing it, as [`Tails`] allows.
struct HeldBackReceiveTail {
    held: Option<u32>,
    stores: usize,
}
impl Tails for HeldBackReceiveTail {
    fn set_receive_tail(&mut self, value: u32) {
        self.held = Some(value);
        self.stores += 1;
    }
    fn set_transmit_tail(&mut self, _: u32) {
        unreachable!("receive writes no transmit tail");
    }
    fn barrier(&mut self) {}
}

#[test]
fn a_receive_tail_held_back_to_one_store_per_burst_hands_back_every_slot() {
    let (mut simulator, mut data_plane) = started();
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for lap in 0..5u8 {
        let mut sent = Vec::new();
        while simulator.deliver(
            &frame(lap, 60 + sent.len()),
            60 + sent.len() as u16,
            GOOD,
            0,
        ) {
            sent.push(frame(lap, 60 + sent.len()));
        }
        assert_eq!(
            sent.len(),
            usize::from(RECEIVE_ENTRIES - 1),
            "lap {lap} ring not refilled"
        );
        let before = simulator.receive_tail;
        let mut tails = HeldBackReceiveTail {
            held: None,
            stores: 0,
        };
        for f in &sent {
            assert_eq!(
                data_plane.receive(&mut simulator, &mut tails, &mut out),
                Some(f.len())
            );
            assert_eq!(&out[..f.len()], &f[..]);
        }
        assert_eq!(
            data_plane.receive(&mut simulator, &mut tails, &mut out),
            None
        );
        assert_eq!(
            simulator.receive_tail, before,
            "the device saw a held-back tail"
        );
        assert_eq!(tails.stores, sent.len(), "one tail value per frame");
        // The one store the burst makes: the newest value hands back every slot at once.
        simulator.receive_tail = tails.held.expect("receive named no tail");
    }
    assert_eq!(data_plane.dropped(), 0);
}

/// A register file holding one Device Status word; every other offset reads zero.
struct DeviceStatus(u32);

impl Hardware for DeviceStatus {
    fn read(&mut self, offset: u64) -> u32 {
        if offset == registers::DEVICE_STATUS_REGISTER {
            self.0
        } else {
            0
        }
    }
    fn write(&mut self, _: u64, _: u32) {}
    fn read_flash_status(&mut self, _: u64) -> u16 {
        0
    }
    fn delay_microseconds(&mut self, _: u64) {}
    fn pci_vendor_id(&mut self) -> u16 {
        VENDOR_INTEL
    }
    fn note(&mut self, _: platform_controller_hub::sequence::BringUpObservation) {}
}

/// The link is up exactly when Device Status carries its link-up bit, whatever else it carries.
#[test]
fn the_link_is_up_exactly_when_device_status_says_so() {
    assert!(is_link_up(&mut DeviceStatus(DEVICE_STATUS_LINK_UP)));
    assert!(is_link_up(&mut DeviceStatus(u32::MAX)));
    assert!(!is_link_up(&mut DeviceStatus(0)));
    assert!(!is_link_up(&mut DeviceStatus(!DEVICE_STATUS_LINK_UP)));
}
