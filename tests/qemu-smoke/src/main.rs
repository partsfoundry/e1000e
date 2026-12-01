//! **The data plane under QEMU's `-device e1000e`**: a bare-metal consumer of the crate that owns
//! the controller's registers and the direct memory access (DMA) region, performs the bring-up
//! order in `docs/bring-up.md` step by step, then sends one Address Resolution Protocol (ARP)
//! request to QEMU's user-mode network gateway and receives its reply through
//! [`e1000e_ethernet::DataPlane`], and last stops the device and takes the region back. It prints each
//! step to the serial port and ends QEMU with a pass or fail status. `run.sh` builds and runs it.

#![no_std]
#![no_main]

/// Print to the serial port, like `print!`.
macro_rules! say {
    ($($argument:tt)*) => {{
        use core::fmt::Write as _;
        let _ = write!($crate::machine::Serial, $($argument)*);
    }};
}

mod boot;
mod gateway_lookup;
mod machine;
mod receive_tail_cost;

use e1000e_ethernet::platform_controller_hub::sequence::BringUpObservation;
use e1000e_ethernet::{DataPlane, DirectMemoryAccessRegion, Hardware, Tails, layout, registers::*};
use machine::{EXIT_FAIL, EXIT_PASS, PciFunction, Registers, exit_qemu};
use memory_address_kinds::VirtualDeviceAddress;

/// The region's size, whole pages.
const REGION_BYTES: usize = layout::DIRECT_MEMORY_ACCESS_REGION_PAGES as usize * 4096;

#[repr(C, align(4096))]
struct RegionMemory([u8; REGION_BYTES]);

/// The DMA region. Identity-mapped with no IOMMU, so its address is the bus address the device is
/// given.
static mut REGION_MEMORY: RegionMemory = RegionMemory([0; REGION_BYTES]);

/// The DMA region as the data plane reads and writes it: volatile accesses, bounded to the region.
/// [`Region::take`] makes the only one.
struct Region {
    base: *mut u8,
}

impl Region {
    /// The one region over [`REGION_MEMORY`]. `smoke_main` calls it once, and nothing else names
    /// the static.
    fn take() -> Region {
        Region {
            base: (&raw mut REGION_MEMORY).cast::<u8>(),
        }
    }

    fn at(&self, offset: u64, length: usize) -> *mut u8 {
        let end = (offset as usize).checked_add(length);
        assert!(
            end.is_some_and(|end| end <= REGION_BYTES),
            "an access outside the region"
        );
        // SAFETY: the assertion keeps `offset .. offset + length` inside the region.
        unsafe { self.base.add(offset as usize) }
    }
}

// SAFETY: the bus address is the static's own address, which the device sees unchanged because the
// boot stub identity-maps memory and the machine has no IOMMU. The static is `REGION_BYTES` long,
// at least the region's length, and never freed. `Region::take` is called once and nothing else
// reaches the static, so this value is the only way to it, and it lives as long as the program.
#[allow(unsafe_code)]
unsafe impl DirectMemoryAccessRegion for Region {
    fn direct_memory_access_bus_address(&self) -> VirtualDeviceAddress {
        VirtualDeviceAddress::new(self.base as u64)
    }
    fn read_u64(&self, offset: u64) -> u64 {
        // SAFETY: `at` bounds the access; every offset the data plane passes is 8-aligned.
        u64::from_le(unsafe { core::ptr::read_volatile(self.at(offset, 8).cast::<u64>()) })
    }
    fn write_u64(&mut self, offset: u64, value: u64) {
        // SAFETY: as in `read_u64`.
        unsafe { core::ptr::write_volatile(self.at(offset, 8).cast::<u64>(), value.to_le()) };
    }
    fn read_bytes(&self, offset: u64, out: &mut [u8]) {
        let source = self.at(offset, out.len());
        for (index, byte) in out.iter_mut().enumerate() {
            // SAFETY: `at` bounds the whole run.
            *byte = unsafe { core::ptr::read_volatile(source.add(index)) };
        }
    }
    fn write_bytes(&mut self, offset: u64, source: &[u8]) {
        let destination = self.at(offset, source.len());
        for (index, byte) in source.iter().enumerate() {
            // SAFETY: `at` bounds the whole run.
            unsafe { core::ptr::write_volatile(destination.add(index), *byte) };
        }
    }
}

/// How the receive tail reaches `RDT`.
#[derive(Clone, Copy, PartialEq)]
enum ReceiveTail {
    /// Every value is stored when the data plane passes it.
    EveryValue,
    /// Only the newest value is kept, and [`QueueRegisters::store_held_receive_tail`] stores it.
    HeldBack,
}

/// The registers the data plane writes, through BAR0: the two tails while it runs, and the four
/// of page 0 that stopping the device needs. Receive tail stores are counted.
struct QueueRegisters<'a> {
    registers: &'a Registers,
    receive_tail: ReceiveTail,
    held_receive_tail: Option<u32>,
    receive_tail_stores: u32,
}

impl<'a> QueueRegisters<'a> {
    fn new(registers: &'a Registers) -> Self {
        QueueRegisters {
            registers,
            receive_tail: ReceiveTail::EveryValue,
            held_receive_tail: None,
            receive_tail_stores: 0,
        }
    }

    /// Store the newest receive tail the data plane asked for, if it asked for one.
    fn store_held_receive_tail(&mut self) {
        if let Some(value) = self.held_receive_tail.take() {
            self.barrier();
            self.store_receive_tail(value);
        }
    }

    fn store_receive_tail(&mut self, value: u32) {
        self.registers
            .write(RECEIVE_DESCRIPTOR_TAIL_REGISTER, value);
        self.receive_tail_stores += 1;
    }
}

impl Tails for QueueRegisters<'_> {
    fn set_receive_tail(&mut self, value: u32) {
        match self.receive_tail {
            ReceiveTail::EveryValue => self.store_receive_tail(value),
            ReceiveTail::HeldBack => self.held_receive_tail = Some(value),
        }
    }
    fn set_transmit_tail(&mut self, value: u32) {
        self.registers
            .write(TRANSMIT_DESCRIPTOR_TAIL_REGISTER, value);
    }
    fn barrier(&mut self) {
        // x86_64 keeps stores in order and loads in order, as `Tails::barrier` states.
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
}

impl Hardware for QueueRegisters<'_> {
    fn read(&mut self, offset: u32) -> u32 {
        self.registers.read(offset)
    }
    fn write(&mut self, offset: u32, value: u32) {
        self.registers.write(offset, value);
    }
    fn read_flash_status(&mut self, _offset: u32) -> u16 {
        fail("the data plane read the flash status")
    }
    fn delay_microseconds(&mut self, microseconds: u64) {
        // No timer is set up; a register read leaves the guest for QEMU's device model and takes
        // at least a microsecond, so this waits at least as long as asked.
        for _ in 0..microseconds {
            self.registers.read(DEVICE_STATUS_REGISTER);
        }
    }
    fn pci_vendor_id(&mut self) -> u16 {
        e1000e_ethernet::VENDOR_INTEL
    }
    fn note(&mut self, _note: BringUpObservation) {}
}

/// The data plane as this program holds it.
type SmokeDataPlane<'a> = DataPlane<Region, QueueRegisters<'a>>;

/// How many register reads a wait makes before it gives up.
const WAIT_READS: u32 = 10_000_000;

fn fail(reason: &str) -> ! {
    say!("FAIL: {reason}\n");
    exit_qemu(EXIT_FAIL)
}

/// Read `offset` until `done` holds of the value, or fail after [`WAIT_READS`] reads.
fn wait_for(registers: &Registers, offset: u32, done: impl Fn(u32) -> bool, what: &str) -> u32 {
    for _ in 0..WAIT_READS {
        let value = registers.read(offset);
        if done(value) {
            return value;
        }
        core::hint::spin_loop();
    }
    fail(what)
}

#[unsafe(no_mangle)]
extern "C" fn smoke_main() -> ! {
    say!("e1000e QEMU smoke test\n");
    let (function, device_identifier) = machine::find_pci_function(e1000e_ethernet::is_supported_device)
        .unwrap_or_else(|| {
            fail("no supported controller on PCI bus 0");
        });
    let model = e1000e_ethernet::model_name(device_identifier).unwrap_or("?");
    say!(
        "found 8086:{device_identifier:04x} {model} at 00:{:02x}.{}\n",
        function.device,
        function.function
    );
    let registers = Registers::new(memory_window_physical_address(function));
    let station = bring_up(function, &registers);
    configure(&registers);
    let region = Region::take();
    let region_bus_address = region.direct_memory_access_bus_address().get();
    let mut data_plane = DataPlane::new(region, QueueRegisters::new(&registers));
    if let Err(error) = data_plane.start() {
        say!("FAIL: DataPlane::start: {error}\n");
        exit_qemu(EXIT_FAIL)
    }
    let (receive_ring, receive_bytes) = ring_as_programmed(
        &registers,
        RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
        RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
        RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER,
    );
    let (transmit_ring, transmit_bytes) = ring_as_programmed(
        &registers,
        TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
        TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
        TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER,
    );
    if receive_ring != region_bus_address + layout::RECEIVE_RING_OFFSET_BYTES
        || transmit_ring != region_bus_address + layout::TRANSMIT_RING_OFFSET_BYTES
    {
        fail("DataPlane::start left a ring base outside the region");
    }
    say!(
        "step 10: DataPlane::start: receive ring at {receive_ring:#x}, {receive_bytes} bytes; \
         transmit ring at {transmit_ring:#x}, {transmit_bytes} bytes; {} receive buffers posted; \
         receive and transmit enabled\n",
        e1000e_ethernet::RECEIVE_ENTRIES - 1
    );
    gateway_lookup::exchange(&mut data_plane, station);
    let transmitted = registers.read(GOOD_PACKETS_TRANSMITTED_COUNT_REGISTER);
    let received = registers.read(GOOD_PACKETS_RECEIVED_COUNT_REGISTER);
    say!("counters: {transmitted} good frames transmitted, {received} good frames received\n");
    if transmitted == 0 || received == 0 {
        fail("the frame counters did not move");
    }
    receive_tail_cost::measure(&mut data_plane, &registers, station);
    let Ok((_region, _registers)) = data_plane.stop() else {
        fail("stop: the device was still mastering the bus when the wait ran out");
    };
    // The enable bit of `RCTL` and of `TCTL`, and `STATUS.GIO_MASTER_ENABLE`, from the 82574L
    // datasheet.
    const ENABLE: u32 = 1 << 1;
    const BUS_MASTER_ENABLE: u32 = 1 << 19;
    let enabled = registers.read(RECEIVE_CONTROL_REGISTER) & ENABLE != 0
        || registers.read(TRANSMIT_CONTROL_REGISTER) & ENABLE != 0;
    if enabled {
        fail("stop: receive or transmit is still enabled");
    }
    if registers.read(DEVICE_STATUS_REGISTER) & BUS_MASTER_ENABLE != 0 {
        fail("stop: the device still reports bus mastering");
    }
    say!("stopped: receive and transmit off, bus mastering off, region returned\n");
    say!("PASS\n");
    exit_qemu(EXIT_PASS)
}

/// BAR0's physical address, as the firmware assigned it.
fn memory_window_physical_address(function: PciFunction) -> u64 {
    let low = function.read_u32(0x10);
    if low & 1 != 0 {
        fail("BAR0 is an input-output port range, not memory");
    }
    let high = if (low >> 1) & 3 == 2 {
        function.read_u32(0x14)
    } else {
        0
    };
    let base = u64::from(high) << 32 | u64::from(low & !0xf);
    if base == 0 {
        fail("the firmware assigned BAR0 no address");
    }
    say!("BAR0 at {base:#x}\n");
    base
}

/// Steps 1 to 7 of the 82574L list in `docs/bring-up.md`. Returns the station address.
fn bring_up(function: PciFunction, registers: &Registers) -> [u8; 6] {
    let command = function.read_u32(0x04) as u16;
    function.write_u16(0x04, command | 1 << 1 | 1 << 2);
    say!("step 1: memory space and bus mastering enabled\n");
    registers.write(INTERRUPT_CLEAR_MASK_REGISTER, u32::MAX);
    registers.read(INTERRUPT_CAUSE_READ_REGISTER);
    say!("step 2: interrupts masked\n");
    let control = registers.read(DEVICE_CONTROL_REGISTER);
    registers.write(
        DEVICE_CONTROL_REGISTER,
        control | e1000e_ethernet::DEVICE_CONTROL_GLOBAL_RESET,
    );
    let reset_clear = |value: u32| value & e1000e_ethernet::DEVICE_CONTROL_GLOBAL_RESET == 0;
    wait_for(
        registers,
        DEVICE_CONTROL_REGISTER,
        reset_clear,
        "the reset bit never cleared",
    );
    registers.write(INTERRUPT_CLEAR_MASK_REGISTER, u32::MAX);
    registers.read(INTERRUPT_CAUSE_READ_REGISTER);
    say!("step 3: reset complete\n");
    let extended = registers.read(EXTENDED_DEVICE_CONTROL_REGISTER);
    registers.write(
        EXTENDED_DEVICE_CONTROL_REGISTER,
        extended | e1000e_ethernet::EXTENDED_DEVICE_CONTROL_DRIVER_LOAD,
    );
    say!("step 4: driver load set\n");
    let control = registers.read(DEVICE_CONTROL_REGISTER);
    let link_bits =
        e1000e_ethernet::DEVICE_CONTROL_SET_LINK_UP | e1000e_ethernet::DEVICE_CONTROL_AUTO_SPEED_DETECTION_ENABLE;
    registers.write(DEVICE_CONTROL_REGISTER, control | link_bits);
    let link_up = |value: u32| value & e1000e_ethernet::DEVICE_STATUS_LINK_UP != 0;
    wait_for(
        registers,
        DEVICE_STATUS_REGISTER,
        link_up,
        "the link never came up",
    );
    say!("step 5: link up\n");
    let station = e1000e_ethernet::station_mac_address_from_receive_words(
        registers.read(RECEIVE_MAC_ADDRESS_0_LOW_REGISTER),
        registers.read(RECEIVE_MAC_ADDRESS_0_HIGH_REGISTER),
    )
    .unwrap_or_else(|| fail("receive-address entry 0 holds no valid station address"));
    say!("step 6: station address ");
    gateway_lookup::say_mac_address(station);
    say!("\n");
    for entry in 0..MULTICAST_TABLE_ARRAY_ENTRIES as u32 {
        registers.write(MULTICAST_TABLE_ARRAY_REGISTER + entry * 4, 0);
    }
    say!("step 7: multicast table cleared\n");
    station
}

/// Steps 8 and 9 of the 82574L list: legacy descriptors, the counters read once, and the receive
/// and transmit controls written without their enable bits, which `DataPlane::start` sets.
fn configure(registers: &Registers) {
    let filter = registers.read(RECEIVE_FILTER_CONTROL_REGISTER);
    registers.write(
        RECEIVE_FILTER_CONTROL_REGISTER,
        filter & !e1000e_ethernet::RECEIVE_FILTER_CONTROL_EXTENDED_DESCRIPTORS_ENABLE,
    );
    say!("step 8: legacy receive descriptors\n");
    for counter in [
        GOOD_PACKETS_RECEIVED_COUNT_REGISTER,
        GOOD_PACKETS_TRANSMITTED_COUNT_REGISTER,
        CYCLIC_REDUNDANCY_CHECK_ERROR_COUNT_REGISTER,
        MISSED_PACKET_COUNT_REGISTER,
    ] {
        registers.read(counter);
    }
    registers.write(
        RECEIVE_CONTROL_REGISTER,
        e1000e_ethernet::receive_control_register_value(),
    );
    registers.write(
        TRANSMIT_CONTROL_REGISTER,
        e1000e_ethernet::transmit_control_register_value(),
    );
    registers.write(
        TRANSMIT_INTER_PACKET_GAP_REGISTER,
        e1000e_ethernet::transmit_inter_packet_gap_register_value(),
    );
    say!("step 9: receive and transmit configured, still disabled\n");
}

/// The ring base and length `DataPlane::start` left in the device, read back to check them against
/// the region.
fn ring_as_programmed(registers: &Registers, low: u32, high: u32, length: u32) -> (u64, u32) {
    let base = u64::from(registers.read(low)) | u64::from(registers.read(high)) << 32;
    (base, registers.read(length))
}

#[panic_handler]
fn panic(information: &core::panic::PanicInfo) -> ! {
    say!("FAIL: {information}\n");
    exit_qemu(EXIT_FAIL)
}
