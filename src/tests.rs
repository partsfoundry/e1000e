//! The crate's host tests.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

use super::*;

const BUS_ADDRESS: u64 = 0x8000_0000;

/// A simulated 82574L: the region as bytes, the tails as the driver wrote them, a device side
/// that consumes posted receive descriptors and completed transmit ones the way the hardware does
/// (head chases tail), the ring registers starting the data plane writes, and the four registers
/// stopping the device's DMA touches.
///
/// The data plane owns its region and its registers, so the test keeps the device behind an
/// `Rc` and hands the data plane a [`Region`] and a [`Registers`] that reach it, the way the
/// memory and BAR0 reach a real device.
struct SimulatedDevice {
    memory: Vec<u8>,
    bus_address: u64,
    receive_tail: u32,
    transmit_tail: u32,
    receive_head: u16,
    transmit_head: u16,
    barriers: usize,
    sent: Vec<Vec<u8>>,
    /// Keep the receive ring full of frames the driver will not deliver (a CRC error on a 64-byte
    /// frame): each time the driver hands a slot back, the head, which sat one slot behind it, is
    /// free to advance, and the device writes that slot at once. `refills` counts those writes.
    refilling: bool,
    refills: u64,
    /// Keep the newest receive tail back instead of storing it, as [`Tails`] allows.
    hold_receive_tail: bool,
    held_receive_tail: Option<u32>,
    receive_tail_stores: usize,
    receive_control: u32,
    transmit_control: u32,
    device_control: u32,
    /// How many `STATUS` reads after `CTRL.GIO_MASTER_DISABLE` still show requests pending, or
    /// `None` for a device that never finishes them.
    master_busy_reads: Option<u32>,
    status_reads: u32,
    delays: u32,
    /// Set by the region's drop, with whether the device could still master the bus then.
    region_released: bool,
    released_while_mastering: bool,
    /// The ring base, length, head and tail registers as last written through [`Hardware`].
    ring_registers: BTreeMap<u32, u32>,
    /// Every register write and barrier, in order: a register write as its offset and value, a
    /// barrier as [`BARRIER`], and each tail write through [`Tails`] as that tail's register.
    log: Vec<(u32, u32)>,
}

/// A barrier, in [`SimulatedDevice::log`].
const BARRIER: (u32, u32) = (u32::MAX, 0);

/// The registers [`DataPlane::start`] programs for each ring, in [`SimulatedDevice::ring_registers`].
const RING_REGISTERS: [u32; 10] = [
    registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
    registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
    registers::RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER,
    registers::RECEIVE_DESCRIPTOR_HEAD_REGISTER,
    registers::RECEIVE_DESCRIPTOR_TAIL_REGISTER,
    registers::TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
    registers::TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
    registers::TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER,
    registers::TRANSMIT_DESCRIPTOR_HEAD_REGISTER,
    registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER,
];

impl SimulatedDevice {
    fn new() -> Rc<RefCell<SimulatedDevice>> {
        Rc::new(RefCell::new(SimulatedDevice {
            memory: vec![0xa5; layout::DIRECT_MEMORY_ACCESS_REGION_BYTES as usize],
            bus_address: BUS_ADDRESS,
            receive_tail: 0,
            transmit_tail: 0,
            receive_head: 0,
            transmit_head: 0,
            barriers: 0,
            sent: Vec::new(),
            refilling: false,
            refills: 0,
            hold_receive_tail: false,
            held_receive_tail: None,
            receive_tail_stores: 0,
            receive_control: 0,
            transmit_control: 0,
            device_control: 0,
            master_busy_reads: Some(0),
            status_reads: 0,
            delays: 0,
            region_released: false,
            released_while_mastering: false,
            ring_registers: BTreeMap::new(),
            log: Vec::new(),
        }))
    }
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
    /// The ring base the device holds in the register pair at `low` and `high`.
    fn ring_base(&self, low: u32, high: u32) -> u64 {
        let register = |offset| u64::from(self.ring_registers.get(&offset).copied().unwrap_or(0));
        register(low) | register(high) << 32
    }
    /// The device walks a ring only when its base and length are the region's ring, as the data
    /// plane's start programs them.
    fn assert_rings_are_the_regions(&self) {
        assert_eq!(
            self.ring_base(
                registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
                registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER
            ),
            self.bus_address + layout::RECEIVE_RING_OFFSET_BYTES,
            "the device's receive ring is not the region's"
        );
        assert_eq!(
            self.ring_base(
                registers::TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
                registers::TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER
            ),
            self.bus_address + layout::TRANSMIT_RING_OFFSET_BYTES,
            "the device's transmit ring is not the region's"
        );
    }
    /// The device's bus mastering has stopped: disabled, and no request pending.
    fn is_stopped(&self) -> bool {
        self.device_control & platform_controller_hub::reset::CTRL_GIO_MASTER_DISABLE != 0
            && self.master_busy_reads == Some(0)
    }
    /// The device receives `frame` off the wire with `status` and `errors`, if it owns a
    /// descriptor; false when the ring is full (head has caught the tail).
    fn deliver(&mut self, frame: &[u8], length: u16, status: u8, errors: u8) -> bool {
        self.assert_rings_are_the_regions();
        assert_ne!(
            self.receive_control & control_registers::RECEIVE_CONTROL_ENABLE,
            0,
            "a frame arrived with receive disabled"
        );
        if u32::from(self.receive_head) == self.receive_tail {
            return false;
        }
        let d = layout::receive_descriptor(self.receive_head);
        let buffer_bus_address = self.read_u64(d);
        let off = buffer_bus_address - self.bus_address;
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
        self.assert_rings_are_the_regions();
        assert_ne!(
            self.transmit_control & control_registers::TRANSMIT_CONTROL_ENABLE,
            0,
            "a frame was sent with transmit disabled"
        );
        let d = layout::transmit_descriptor(self.transmit_head);
        let buffer_bus_address = self.read_u64(d);
        let word = self.read_u64(d + 8);
        assert_eq!((word >> 24) as u8, TRANSMIT_COMMAND);
        let len = (word & 0xffff) as usize;
        let mut f = vec![0; len];
        self.read_bytes(buffer_bus_address - self.bus_address, &mut f);
        self.sent.push(f);
        self.write_u64(d + 8, word | (TRANSMIT_STATUS_DESCRIPTOR_DONE as u64) << 32);
        self.transmit_head = (self.transmit_head + 1) % TRANSMIT_ENTRIES;
    }
}

/// The simulated device's memory, as the data plane owns it.
struct Region(Rc<RefCell<SimulatedDevice>>);

// SAFETY: the memory is a `Vec` the simulated device owns; the only other reader and writer is the
// device side of the simulation, which plays the device, and the `Rc` keeps it alive.
#[allow(unsafe_code)]
unsafe impl DirectMemoryAccessRegion for Region {
    fn direct_memory_access_bus_address(&self) -> VirtualDeviceAddress {
        VirtualDeviceAddress::new(self.0.borrow().bus_address)
    }
    fn read_u64(&self, offset: u64) -> u64 {
        self.0.borrow().read_u64(offset)
    }
    fn write_u64(&mut self, offset: u64, value: u64) {
        let mut device = self.0.borrow_mut();
        device.write_u64(offset, value);
        let ring = layout::receive_descriptor(0);
        let ring_end = ring + u64::from(RECEIVE_ENTRIES) * 16;
        if device.refilling
            && (ring..ring_end).contains(&offset)
            && (offset - ring) % 16 == 8
            && value == 0
        {
            let slot = ((offset - ring) / 16) as u16;
            let head = (slot + RECEIVE_ENTRIES - 1) % RECEIVE_ENTRIES;
            let crc_error = 64 | (GOOD as u64) << 32 | 0x01 << 40;
            device.write_u64(layout::receive_descriptor(head) + 8, crc_error);
            device.refills += 1;
        }
    }
    fn read_bytes(&self, offset: u64, out: &mut [u8]) {
        self.0.borrow().read_bytes(offset, out);
    }
    fn write_bytes(&mut self, offset: u64, source: &[u8]) {
        self.0.borrow_mut().write_bytes(offset, source);
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        let mut device = self.0.borrow_mut();
        device.released_while_mastering = !device.is_stopped();
        device.region_released = true;
    }
}

/// The simulated device's registers: the two tails and the four registers the stop touches.
struct Registers(Rc<RefCell<SimulatedDevice>>);

impl Tails for Registers {
    fn set_receive_tail(&mut self, value: u32) {
        let mut device = self.0.borrow_mut();
        device
            .log
            .push((registers::RECEIVE_DESCRIPTOR_TAIL_REGISTER, value));
        device.receive_tail_stores += 1;
        if device.hold_receive_tail {
            device.held_receive_tail = Some(value);
        } else {
            device.receive_tail = value;
        }
    }
    fn set_transmit_tail(&mut self, value: u32) {
        let mut device = self.0.borrow_mut();
        device
            .log
            .push((registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER, value));
        device.transmit_tail = value;
    }
    fn barrier(&mut self) {
        let mut device = self.0.borrow_mut();
        device.log.push(BARRIER);
        device.barriers += 1;
    }
}

impl Hardware for Registers {
    fn read(&mut self, offset: u32) -> u32 {
        let mut device = self.0.borrow_mut();
        match offset {
            registers::RECEIVE_CONTROL_REGISTER => device.receive_control,
            registers::TRANSMIT_CONTROL_REGISTER => device.transmit_control,
            registers::DEVICE_CONTROL_REGISTER => device.device_control,
            registers::DEVICE_STATUS_REGISTER => {
                device.status_reads += 1;
                let disabled = device.device_control
                    & platform_controller_hub::reset::CTRL_GIO_MASTER_DISABLE
                    != 0;
                match device.master_busy_reads {
                    Some(0) => 0,
                    Some(n) if disabled => {
                        device.master_busy_reads = Some(n - 1);
                        platform_controller_hub::reset::STATUS_GIO_MASTER_ENABLE
                    }
                    _ => platform_controller_hub::reset::STATUS_GIO_MASTER_ENABLE,
                }
            }
            _ if RING_REGISTERS.contains(&offset) => {
                device.ring_registers.get(&offset).copied().unwrap_or(0)
            }
            _ => panic!("the data plane read {offset:#x}"),
        }
    }
    fn write(&mut self, offset: u32, value: u32) {
        let mut device = self.0.borrow_mut();
        device.log.push((offset, value));
        match offset {
            registers::RECEIVE_CONTROL_REGISTER => device.receive_control = value,
            registers::TRANSMIT_CONTROL_REGISTER => device.transmit_control = value,
            registers::DEVICE_CONTROL_REGISTER => device.device_control = value,
            registers::RECEIVE_DESCRIPTOR_HEAD_REGISTER => device.receive_head = value as u16,
            registers::TRANSMIT_DESCRIPTOR_HEAD_REGISTER => device.transmit_head = value as u16,
            registers::RECEIVE_DESCRIPTOR_TAIL_REGISTER => device.receive_tail = value,
            registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER => device.transmit_tail = value,
            _ if RING_REGISTERS.contains(&offset) => {}
            _ => panic!("the data plane wrote {offset:#x}"),
        }
        if RING_REGISTERS.contains(&offset) {
            device.ring_registers.insert(offset, value);
        }
    }
    fn read_flash_status(&mut self, _: u32) -> u16 {
        panic!("the data plane read the flash")
    }
    fn delay_microseconds(&mut self, microseconds: u64) {
        assert_eq!(microseconds, 100);
        self.0.borrow_mut().delays += 1;
    }
    fn pci_vendor_id(&mut self) -> u16 {
        panic!("the data plane read configuration space")
    }
    fn note(&mut self, _: platform_controller_hub::sequence::BringUpObservation) {}
}

type SimulatedDataPlane = DataPlane<Region, Registers>;

fn data_plane_over(simulator: &Rc<RefCell<SimulatedDevice>>) -> SimulatedDataPlane {
    DataPlane::new(Region(simulator.clone()), Registers(simulator.clone()))
}

fn started() -> (Rc<RefCell<SimulatedDevice>>, SimulatedDataPlane) {
    let simulator = SimulatedDevice::new();
    let mut data_plane = data_plane_over(&simulator);
    data_plane.start().unwrap();
    (simulator, data_plane)
}

fn frame(tag: u8, length: usize) -> Vec<u8> {
    (0..length).map(|k| tag ^ k as u8).collect()
}

const GOOD: u8 = RECEIVE_STATUS_DESCRIPTOR_DONE | RECEIVE_STATUS_END_OF_PACKET;

#[test]
fn start_posts_every_receive_buffer_but_one_and_names_only_its_own_buffers() {
    let (simulator, _) = started();
    assert_eq!(
        simulator.borrow().receive_tail,
        u32::from(RECEIVE_ENTRIES - 1)
    );
    for i in 0..RECEIVE_ENTRIES {
        let d = layout::receive_descriptor(i);
        assert_eq!(
            simulator.borrow().read_u64(d),
            BUS_ADDRESS + layout::receive_buffer(i)
        );
        assert_eq!(
            simulator.borrow().read_u64(d + 8),
            0,
            "a stale status would read as a frame"
        );
    }
    assert!(
        simulator.borrow().barriers >= 1,
        "the tail was written with no barrier before it"
    );
}

#[test]
fn frames_arrive_in_order_across_many_laps_of_the_ring() {
    let (simulator, mut data_plane) = started();
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for n in 0..5 * RECEIVE_ENTRIES as usize {
        let f = frame(n as u8, 60 + n % 1400);
        assert!(
            simulator.borrow_mut().deliver(&f, f.len() as u16, GOOD, 0),
            "ring full at frame {n}"
        );
        let got = data_plane.receive(&mut out);
        assert_eq!(got, Some(f.len()));
        assert_eq!(&out[..f.len()], &f[..]);
        assert_eq!(data_plane.receive(&mut out), None);
    }
    assert_eq!(data_plane.dropped(), 0);
}

#[test]
fn a_full_ring_holds_all_but_one_and_drains_completely() {
    let (simulator, mut data_plane) = started();
    let mut delivered = 0;
    while simulator.borrow_mut().deliver(&frame(1, 64), 64, GOOD, 0) {
        delivered += 1;
    }
    assert_eq!(delivered, RECEIVE_ENTRIES - 1);
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for _ in 0..delivered {
        assert_eq!(data_plane.receive(&mut out), Some(64));
    }
    // Every slot was handed back, so the device can fill the ring again.
    let mut again = 0;
    while simulator.borrow_mut().deliver(&frame(2, 64), 64, GOOD, 0) {
        again += 1;
    }
    assert_eq!(again, RECEIVE_ENTRIES - 1);
}

#[test]
fn a_lying_or_bad_descriptor_is_dropped_and_the_ring_moves_on() {
    let (simulator, mut data_plane) = started();
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    assert!(
        simulator
            .borrow_mut()
            .deliver(&frame(1, 64), 0xffff, GOOD, 0)
    ); // longer than any buffer
    assert!(
        simulator
            .borrow_mut()
            .deliver(&frame(2, 64), 64, RECEIVE_STATUS_DESCRIPTOR_DONE, 0)
    ); // no end of packet
    assert!(
        simulator
            .borrow_mut()
            .deliver(&frame(3, 64), 64, GOOD, 0x01)
    ); // CRC error
    assert!(simulator.borrow_mut().deliver(&frame(4, 8), 8, GOOD, 0)); // shorter than a header
    let f = frame(5, 99);
    assert!(simulator.borrow_mut().deliver(&f, 99, GOOD, 0));
    assert_eq!(data_plane.receive(&mut out), Some(99));
    assert_eq!(&out[..99], &f[..]);
    assert_eq!(data_plane.dropped(), 4);
}

#[test]
fn a_frame_larger_than_the_callers_room_is_dropped_not_truncated() {
    let (simulator, mut data_plane) = started();
    assert!(simulator.borrow_mut().deliver(&frame(1, 600), 600, GOOD, 0));
    let mut small = [0u8; 576];
    assert_eq!(data_plane.receive(&mut small), None);
    assert_eq!(data_plane.dropped(), 1);
    assert_eq!(data_plane.dropped_for_lack_of_room(), 1);
}

#[test]
fn a_device_that_overwrote_the_buffer_physical_address_gets_it_back_on_repost() {
    let (simulator, mut data_plane) = started();
    assert!(simulator.borrow_mut().deliver(&frame(1, 64), 64, GOOD, 0));
    simulator
        .borrow_mut()
        .write_u64(layout::receive_descriptor(0), 0xdead_0000);
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    assert_eq!(data_plane.receive(&mut out), Some(64));
    assert_eq!(
        simulator.borrow().read_u64(layout::receive_descriptor(0)),
        BUS_ADDRESS + layout::receive_buffer(0)
    );
}

#[test]
fn transmit_sends_exact_bytes_and_reports_full_until_the_device_catches_up() {
    let (simulator, mut data_plane) = started();
    let mut queued = Vec::new();
    loop {
        // A bound, so a transmit that never reports a full ring fails here instead of hanging.
        assert!(
            queued.len() < TRANSMIT_ENTRIES as usize,
            "the ring never filled"
        );
        let f = frame(queued.len() as u8, 60 + queued.len() * 90);
        match data_plane.transmit(&f) {
            Ok(()) => queued.push(f),
            Err(TransmitError::Full) => break,
            Err(e) => panic!("{e:?}"),
        }
    }
    assert_eq!(queued.len(), TRANSMIT_ENTRIES as usize - 1);
    assert!(!data_plane.can_transmit());
    simulator.borrow_mut().drain_transmit();
    assert_eq!(simulator.borrow().sent, queued);
    assert!(data_plane.can_transmit());
    // And the ring keeps going round.
    for n in 0..3 * TRANSMIT_ENTRIES as usize {
        let f = frame(n as u8, MAXIMUM_FRAME_BYTES);
        data_plane.transmit(&f).unwrap();
        simulator.borrow_mut().drain_transmit();
        assert_eq!(simulator.borrow().sent.last(), Some(&f));
    }
}

/// **A descriptor the device has sent frees exactly one slot.** The device sends one frame of a
/// full ring, so one more frame fits and the ring is full again, the clean cursor having moved
/// one step and no further.
#[test]
fn one_sent_descriptor_frees_exactly_one_slot() {
    let (simulator, mut data_plane) = started();
    let f = frame(7, 60);
    for _ in 0..TRANSMIT_ENTRIES - 1 {
        data_plane.transmit(&f).unwrap();
    }
    assert!(!data_plane.can_transmit());
    simulator.borrow_mut().send_one();
    assert!(data_plane.can_transmit());
    data_plane.transmit(&f).unwrap();
    assert_eq!(data_plane.transmit(&f), Err(TransmitError::Full));
}

/// A region whose span would wrap the address space is refused at once, not when a buffer address
/// first overflows; the highest base that fits is accepted, and a refused region and its
/// registers come back untouched.
#[test]
fn a_region_running_past_the_top_of_the_address_space_is_refused() {
    let highest = u64::MAX - layout::DIRECT_MEMORY_ACCESS_REGION_BYTES;
    let at = |bus_address: u64| {
        let simulator = SimulatedDevice::new();
        simulator.borrow_mut().bus_address = bus_address;
        simulator
    };
    drop(data_plane_over(&at(highest)));
    let wraps = at(highest + 1);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| data_plane_over(&wraps))).is_err()
    );
    let simulator = at(highest);
    assert!(DataPlane::try_new(Region(simulator.clone()), Registers(simulator.clone())).is_ok());
    for bus_address in [highest + 1, u64::MAX] {
        let simulator = at(bus_address);
        match DataPlane::try_new(Region(simulator.clone()), Registers(simulator.clone())) {
            Ok(_) => panic!("a region at {bus_address:#x} was taken"),
            Err((region, _)) => {
                assert_eq!(region.direct_memory_access_bus_address().get(), bus_address);
            }
        }
        assert_eq!(
            simulator.borrow().device_control,
            0,
            "a refused region stopped the device"
        );
    }
}

#[test]
fn transmit_refuses_empty_and_oversized_frames() {
    let (simulator, mut data_plane) = started();
    assert_eq!(data_plane.transmit(&[]), Err(TransmitError::BadLength));
    let big = vec![0u8; MAXIMUM_FRAME_BYTES + 1];
    assert_eq!(data_plane.transmit(&big), Err(TransmitError::BadLength));
    assert_eq!(
        simulator.borrow().transmit_tail,
        0,
        "a refused frame moved the tail"
    );
}

#[test]
fn the_layout_fits_its_pages_and_the_rings_fit_theirs() {
    assert_eq!(layout::DIRECT_MEMORY_ACCESS_REGION_PAGES, 42);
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
    assert_eq!(
        receive_control_register_value() & 0x2,
        0,
        "RCTL.EN, which the data plane sets"
    );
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
    assert_eq!(
        transmit_control_register_value() & 0x2,
        0,
        "TCTL.EN, which the data plane sets"
    );
}

/// The three control words as whole values, so a field that lands at the wrong shift is caught
/// as well as a stray enable bit. `TCTL`: `PSP`, `CT` 15 at bit 4, `COLD` 63 at bit 12. `TIPG`:
/// `IPGT` 8, `IPGR1` 8 at bit 10, `IPGR2` 6 at bit 20 (OpenBSD's `DEFAULT_82543_TIPG_*`).
#[test]
fn the_control_words_are_the_documented_values_exactly() {
    assert_eq!(receive_control_register_value(), 0x0400_8000);
    assert_eq!(transmit_control_register_value(), 0x0003_f0f8);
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
    let (simulator, mut data_plane) = started();
    for i in 0..TRANSMIT_ENTRIES {
        let d = layout::transmit_descriptor(i);
        assert_eq!(
            (
                simulator.borrow().read_u64(d),
                simulator.borrow().read_u64(d + 8)
            ),
            (0, 0),
            "descriptor {i}"
        );
    }
    assert_eq!(data_plane.receive_cursor(), 0);
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for n in 1..=3u16 {
        assert!(simulator.borrow_mut().deliver(&frame(1, 64), 64, GOOD, 0));
        assert_eq!(data_plane.receive(&mut out), Some(64));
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
    assert_eq!(
        TransmitError::NotStarted.to_string(),
        "the data plane has not started"
    );
    assert_eq!(
        StartError::DeviceRunning.to_string(),
        "receive or transmit was already enabled"
    );
    assert_eq!(
        StartError::BusMasteringDisabled.to_string(),
        "bus mastering is disabled, and the device needs a reset"
    );
}

#[test]
fn receive_returns_after_one_lap_of_frames_it_does_not_deliver() {
    let (simulator, mut data_plane) = started();
    for _ in 1..RECEIVE_ENTRIES {
        assert!(
            simulator
                .borrow_mut()
                .deliver(&frame(1, 64), 64, GOOD, 0x01)
        );
    }
    assert!(
        !simulator
            .borrow_mut()
            .deliver(&frame(1, 64), 64, GOOD, 0x01),
        "the ring is full"
    );
    simulator.borrow_mut().refilling = true;
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for call in 1..=3u32 {
        assert_eq!(data_plane.receive(&mut out), None);
        assert_eq!(data_plane.dropped(), call * u32::from(RECEIVE_ENTRIES));
        assert_eq!(
            simulator.borrow().refills,
            u64::from(call) * u64::from(RECEIVE_ENTRIES)
        );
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
    let (simulator, mut data_plane) = started();
    let f = frame(7, MAXIMUM_FRAME_BYTES);
    assert!(
        simulator
            .borrow_mut()
            .deliver(&f, MAXIMUM_FRAME_BYTES as u16, GOOD, 0)
    );
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    assert_eq!(data_plane.receive(&mut out), Some(MAXIMUM_FRAME_BYTES));
    assert_eq!(data_plane.transmit(&f), Ok(()));
    assert!(
        simulator
            .borrow_mut()
            .deliver(&frame(8, 1519), 1519, GOOD, 0)
    );
    assert_eq!(data_plane.receive(&mut out), None);
    assert_eq!(data_plane.dropped(), 1);
    assert_eq!(data_plane.dropped_for_lack_of_room(), 0);
}

#[test]
fn a_caller_buffer_too_small_is_counted_apart_from_a_bad_frame() {
    let (simulator, mut data_plane) = started();
    assert!(simulator.borrow_mut().deliver(&frame(1, 600), 600, GOOD, 0)); // good, but too big for the caller
    assert!(
        simulator
            .borrow_mut()
            .deliver(&frame(2, 64), 64, GOOD, 0x01)
    ); // CRC error: bad whatever the room
    assert!(simulator.borrow_mut().deliver(&frame(3, 8), 8, GOOD, 0)); // shorter than a header
    let mut small = [0u8; 576];
    assert_eq!(data_plane.receive(&mut small), None);
    assert_eq!(data_plane.dropped(), 3);
    assert_eq!(data_plane.dropped_for_lack_of_room(), 1);
}

#[test]
fn a_receive_tail_held_back_to_one_store_per_burst_hands_back_every_slot() {
    let (simulator, mut data_plane) = started();
    simulator.borrow_mut().hold_receive_tail = true;
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    for lap in 0..5u8 {
        let mut sent = Vec::new();
        while simulator.borrow_mut().deliver(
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
        let before = simulator.borrow().receive_tail;
        simulator.borrow_mut().receive_tail_stores = 0;
        for f in &sent {
            assert_eq!(data_plane.receive(&mut out), Some(f.len()));
            assert_eq!(&out[..f.len()], &f[..]);
        }
        assert_eq!(data_plane.receive(&mut out), None);
        let mut device = simulator.borrow_mut();
        assert_eq!(
            device.receive_tail, before,
            "the device saw a held-back tail"
        );
        assert_eq!(
            device.receive_tail_stores,
            sent.len(),
            "one tail value per frame"
        );
        // The one store the burst makes: the newest value hands back every slot at once.
        device.receive_tail = device.held_receive_tail.expect("receive named no tail");
    }
    assert_eq!(data_plane.dropped(), 0);
}

/// A register file holding one Device Status word; every other offset reads zero.
struct DeviceStatus(u32);

impl Hardware for DeviceStatus {
    fn read(&mut self, offset: u32) -> u32 {
        if offset == registers::DEVICE_STATUS_REGISTER {
            self.0
        } else {
            0
        }
    }
    fn write(&mut self, _: u32, _: u32) {}
    fn read_flash_status(&mut self, _: u32) -> u16 {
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

/// The registers as a running device holds them: both enables set among other bits.
fn running(simulator: &Rc<RefCell<SimulatedDevice>>) {
    let mut device = simulator.borrow_mut();
    device.receive_control =
        receive_control_register_value() | control_registers::RECEIVE_CONTROL_ENABLE;
    device.transmit_control =
        transmit_control_register_value() | control_registers::TRANSMIT_CONTROL_ENABLE;
    device.device_control = DEVICE_CONTROL_SET_LINK_UP;
}

/// `stop` clears exactly the two enable bits, sets exactly the bus-master disable bit, and hands
/// the region back once the device reports no request pending.
#[test]
fn stop_clears_both_enables_disables_bus_mastering_and_returns_the_region() {
    let (simulator, data_plane) = started();
    running(&simulator);
    simulator.borrow_mut().master_busy_reads = Some(5);
    let Ok((region, _registers)) = data_plane.stop() else {
        panic!("the device did not stop");
    };
    {
        let device = simulator.borrow();
        assert_eq!(
            device.receive_control,
            receive_control_register_value() & !control_registers::RECEIVE_CONTROL_ENABLE
        );
        assert_eq!(
            device.transmit_control,
            transmit_control_register_value() & !control_registers::TRANSMIT_CONTROL_ENABLE
        );
        assert_eq!(
            device.device_control,
            DEVICE_CONTROL_SET_LINK_UP | platform_controller_hub::reset::CTRL_GIO_MASTER_DISABLE
        );
        assert_eq!(
            (device.status_reads, device.delays),
            (6, 5),
            "five reads with requests pending, a delay after each, then the read that shows none"
        );
        assert!(!device.region_released, "stop released the region itself");
    }
    drop(region);
    let device = simulator.borrow();
    assert!(device.region_released && !device.released_while_mastering);
}

/// `stop` sets bus-master disable even when the device already has it set (a bring-up that never
/// cleared it, say): it keeps the bit rather than toggling it off, so the device still stops.
#[test]
fn stop_keeps_bus_master_disable_that_is_already_set() {
    let (simulator, data_plane) = started();
    running(&simulator);
    {
        let mut device = simulator.borrow_mut();
        device.device_control |= platform_controller_hub::reset::CTRL_GIO_MASTER_DISABLE;
        device.master_busy_reads = Some(2);
    }
    assert!(data_plane.stop().is_ok(), "the device did not stop");
    assert_eq!(
        simulator.borrow().device_control,
        DEVICE_CONTROL_SET_LINK_UP | platform_controller_hub::reset::CTRL_GIO_MASTER_DISABLE
    );
}

/// A device whose requests never finish keeps its region: `stop` waits the whole 80 milliseconds,
/// leaks the region and hands back only the registers.
#[test]
#[cfg_attr(
    miri,
    ignore = "leaks the region on purpose, which Miri reports as a leak"
)]
fn a_device_that_never_stops_keeps_its_region() {
    use std::string::ToString;

    let (simulator, data_plane) = started();
    running(&simulator);
    simulator.borrow_mut().master_busy_reads = None;
    let Err(error) = data_plane.stop() else {
        panic!("a device that never stops handed back its region");
    };
    assert_eq!(
        error.to_string(),
        "the device was still mastering the bus when the wait ran out"
    );
    assert_eq!(std::format!("{error:?}"), "StopError { .. }");
    let _registers = error.into_inner();
    let device = simulator.borrow();
    assert_eq!((device.status_reads, device.delays), (800, 800));
    assert!(!device.region_released, "the region was handed back");
}

/// The error is a `core::error::Error` whatever the registers are: they need not be `Debug`.
#[test]
fn the_stop_error_is_an_error_for_registers_that_are_not_debug() {
    struct Opaque;
    fn is_error<E: core::error::Error>() {}
    is_error::<StopError<Opaque>>();
}

/// Dropping a data plane stops the device's DMA before the region goes.
#[test]
fn dropping_a_data_plane_stops_the_device_before_releasing_the_region() {
    let (simulator, data_plane) = started();
    running(&simulator);
    simulator.borrow_mut().master_busy_reads = Some(3);
    drop(data_plane);
    let device = simulator.borrow();
    assert!(device.region_released, "the region was not released");
    assert!(!device.released_while_mastering);
    assert_eq!(
        device.receive_control & control_registers::RECEIVE_CONTROL_ENABLE,
        0
    );
    assert_eq!(
        device.transmit_control & control_registers::TRANSMIT_CONTROL_ENABLE,
        0
    );
}

/// Dropping a data plane whose device never stops leaks the region instead of releasing it.
#[test]
#[cfg_attr(
    miri,
    ignore = "leaks the region on purpose, which Miri reports as a leak"
)]
fn dropping_a_data_plane_whose_device_never_stops_leaks_the_region() {
    let (simulator, data_plane) = started();
    running(&simulator);
    simulator.borrow_mut().master_busy_reads = None;
    drop(data_plane);
    let device = simulator.borrow();
    assert_eq!(device.status_reads, 800);
    assert!(!device.region_released, "the region was released");
}

/// Leaking a data plane leaks its region too: nothing stops the device, and nothing releases the
/// memory it may still write.
#[test]
#[cfg_attr(
    miri,
    ignore = "leaks the region on purpose, which Miri reports as a leak"
)]
fn forgetting_a_data_plane_leaks_its_region() {
    let (simulator, data_plane) = started();
    running(&simulator);
    core::mem::forget(data_plane);
    let device = simulator.borrow();
    assert!(!device.region_released);
    assert_eq!(device.status_reads, 0);
}

/// The accessors reach what the data plane owns: the region's memory and the registers.
#[test]
fn the_accessors_reach_the_region_and_the_registers() {
    let (simulator, mut data_plane) = started();
    assert_eq!(
        data_plane.region().direct_memory_access_bus_address().get(),
        BUS_ADDRESS
    );
    assert_eq!(
        data_plane.region().read_u64(layout::receive_descriptor(1)),
        BUS_ADDRESS + layout::receive_buffer(1)
    );
    data_plane.registers_mut().set_transmit_tail(3);
    assert_eq!(simulator.borrow().transmit_tail, 3);
    assert!(Rc::ptr_eq(&data_plane.registers().0, &simulator));
}

/// A bus address with both halves non-zero, so a ring base written with its halves swapped, shifted
/// the wrong way or truncated is caught.
const HIGH_BUS_ADDRESS: u64 = 0x0000_0012_3456_7000;

/// `start` points both rings at the region: base from the region's own bus address, length of the
/// crate's ring, head and transmit tail at zero, the receive tail on the last slot. It then sets
/// both enables and keeps every other bit of the two controls as the caller programmed them.
#[test]
fn start_programs_both_rings_from_the_regions_bus_address_and_then_enables_them() {
    let simulator = SimulatedDevice::new();
    {
        let mut device = simulator.borrow_mut();
        device.bus_address = HIGH_BUS_ADDRESS;
        device.receive_control = receive_control_register_value();
        device.transmit_control = transmit_control_register_value();
        device.receive_head = 5;
        device.transmit_head = 7;
    }
    let mut data_plane = data_plane_over(&simulator);
    assert_eq!(data_plane.start(), Ok(()));
    let device = simulator.borrow();
    let receive_ring = HIGH_BUS_ADDRESS + layout::RECEIVE_RING_OFFSET_BYTES;
    let transmit_ring = HIGH_BUS_ADDRESS + layout::TRANSMIT_RING_OFFSET_BYTES;
    let expected: BTreeMap<u32, u32> = [
        (
            registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
            receive_ring as u32,
        ),
        (
            registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
            (receive_ring >> 32) as u32,
        ),
        (
            registers::RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER,
            u32::from(RECEIVE_ENTRIES) * 16,
        ),
        (registers::RECEIVE_DESCRIPTOR_HEAD_REGISTER, 0),
        (registers::RECEIVE_DESCRIPTOR_TAIL_REGISTER, 0),
        (
            registers::TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
            transmit_ring as u32,
        ),
        (
            registers::TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
            (transmit_ring >> 32) as u32,
        ),
        (
            registers::TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER,
            u32::from(TRANSMIT_ENTRIES) * 16,
        ),
        (registers::TRANSMIT_DESCRIPTOR_HEAD_REGISTER, 0),
        (registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER, 0),
    ]
    .into_iter()
    .collect();
    assert_eq!(device.ring_registers, expected);
    device.assert_rings_are_the_regions();
    assert_eq!((device.receive_head, device.transmit_head), (0, 0));
    assert_eq!(device.receive_tail, u32::from(RECEIVE_ENTRIES - 1));
    assert_eq!(device.transmit_tail, 0);
    assert_eq!(
        device.receive_control,
        receive_control_register_value() | control_registers::RECEIVE_CONTROL_ENABLE
    );
    assert_eq!(
        device.transmit_control,
        transmit_control_register_value() | control_registers::TRANSMIT_CONTROL_ENABLE
    );
    assert_eq!(
        device.device_control, 0,
        "start wrote the device control register"
    );
}

/// The order `start` keeps: every descriptor written and a barrier before any ring register, the
/// receive tail after the ring registers, and the two enables last, so the device never walks a
/// ring before its base, length, head and tail are the region's.
#[test]
fn start_enables_receive_and_transmit_only_after_the_rings_are_programmed() {
    let (simulator, _data_plane) = started();
    let device = simulator.borrow();
    let log = &device.log;
    let position = |entry: (u32, u32)| log.iter().position(|&e| e == entry).unwrap();
    let first_ring_write = log
        .iter()
        .position(|(offset, _)| RING_REGISTERS.contains(offset))
        .unwrap();
    let last_ring_write = log
        .iter()
        .rposition(|(offset, _)| RING_REGISTERS.contains(offset))
        .unwrap();
    assert_eq!(
        log.first(),
        Some(&BARRIER),
        "no barrier before the registers"
    );
    assert!(position(BARRIER) < first_ring_write);
    assert_eq!(
        log[last_ring_write],
        (
            registers::RECEIVE_DESCRIPTOR_TAIL_REGISTER,
            u32::from(RECEIVE_ENTRIES - 1)
        ),
        "the receive tail moves after the ring registers"
    );
    assert_eq!(
        &log[last_ring_write + 1..],
        &[
            (
                registers::RECEIVE_CONTROL_REGISTER,
                control_registers::RECEIVE_CONTROL_ENABLE
            ),
            (
                registers::TRANSMIT_CONTROL_REGISTER,
                control_registers::TRANSMIT_CONTROL_ENABLE
            ),
        ]
    );
}

/// What a data plane that never started does: nothing. Receive delivers nothing, transmit refuses,
/// and neither touches the region or the registers.
fn assert_untouched_and_refusing(
    simulator: &Rc<RefCell<SimulatedDevice>>,
    data_plane: &mut SimulatedDataPlane,
) {
    let log_before = simulator.borrow().log.len();
    let mut out = [0u8; MAXIMUM_FRAME_BYTES];
    assert_eq!(data_plane.receive(&mut out), None);
    assert!(!data_plane.can_transmit());
    assert_eq!(
        data_plane.transmit(&frame(1, 60)),
        Err(TransmitError::NotStarted)
    );
    let device = simulator.borrow();
    assert_eq!(
        device.log.len(),
        log_before,
        "a register or tail was written"
    );
    assert!(
        device.memory.iter().all(|&byte| byte == 0xa5),
        "the region was written"
    );
}

#[test]
fn before_start_receive_and_transmit_refuse_and_touch_nothing() {
    let simulator = SimulatedDevice::new();
    let mut data_plane = data_plane_over(&simulator);
    assert_untouched_and_refusing(&simulator, &mut data_plane);
    assert!(simulator.borrow().log.is_empty());
}

/// `start` refuses a device with receive enabled, with transmit enabled, or with bus mastering
/// disabled, and writes nothing: no descriptor, no ring register, no tail, no enable.
#[test]
fn start_refuses_a_running_or_disabled_device_and_writes_nothing() {
    let cases: [(u32, u32, u32, StartError); 3] = [
        (
            control_registers::RECEIVE_CONTROL_ENABLE,
            0,
            0,
            StartError::DeviceRunning,
        ),
        (
            0,
            control_registers::TRANSMIT_CONTROL_ENABLE,
            0,
            StartError::DeviceRunning,
        ),
        (
            0,
            0,
            platform_controller_hub::reset::CTRL_GIO_MASTER_DISABLE,
            StartError::BusMasteringDisabled,
        ),
    ];
    for (receive_control, transmit_control, device_control, error) in cases {
        let simulator = SimulatedDevice::new();
        {
            let mut device = simulator.borrow_mut();
            device.receive_control = receive_control;
            device.transmit_control = transmit_control;
            device.device_control = device_control;
        }
        let mut data_plane = data_plane_over(&simulator);
        assert_eq!(data_plane.start(), Err(error));
        assert!(
            simulator.borrow().log.is_empty(),
            "a refused start wrote {:?}",
            simulator.borrow().log
        );
        assert_untouched_and_refusing(&simulator, &mut data_plane);
    }
}

/// A started data plane has enabled receive and transmit, so a second start refuses and changes
/// nothing the first one set up.
#[test]
fn a_second_start_refuses() {
    let (simulator, mut data_plane) = started();
    let log_before = simulator.borrow().log.len();
    assert_eq!(data_plane.start(), Err(StartError::DeviceRunning));
    assert_eq!(simulator.borrow().log.len(), log_before);
}
