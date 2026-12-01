//! Drive both rings against a fake device on the host: the region over a shared `Vec<u8>`, the
//! registers as integers, a frame received, a frame sent, and the device stopped.
//!
//! Run it with `cargo run --example host_ring`. On hardware, the region is the mapped direct memory
//! access (DMA) memory and the registers are BAR0, with the volatile accesses and the barrier that
//! each trait's documentation states; everything else here stays the same.

use std::cell::RefCell;
use std::rc::Rc;

use e1000e_ethernet::platform_controller_hub::sequence::BringUpObservation;
use e1000e_ethernet::{
    DataPlane, DirectMemoryAccessRegion, Hardware, RECEIVE_ENTRIES, RECEIVE_STATUS_DESCRIPTOR_DONE,
    RECEIVE_STATUS_END_OF_PACKET, TRANSMIT_STATUS_DESCRIPTOR_DONE, Tails, VENDOR_INTEL, layout,
};
use memory_address_kinds::VirtualDeviceAddress;

/// Where the region sits in the device's view of memory.
const BUS_ADDRESS: u64 = 0x1000_0000;

/// The memory both the driver and the "device" below reach. Plain memory is right here because
/// the device is this program; a real one needs volatile accesses.
type Memory = Rc<RefCell<Vec<u8>>>;

fn read_u64(memory: &Memory, offset: u64) -> u64 {
    let at = offset as usize;
    let mut word = [0; 8];
    word.copy_from_slice(&memory.borrow()[at..at + 8]);
    u64::from_le_bytes(word)
}

fn write_u64(memory: &Memory, offset: u64, value: u64) {
    let at = offset as usize;
    memory.borrow_mut()[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// The DMA region the data plane owns.
struct Region(Memory);

// SAFETY: the memory is `DIRECT_MEMORY_ACCESS_REGION_BYTES` long and lives as long as the `Rc`.
// The only other access is the simulated device in `main`, which plays the part of the hardware;
// no real device is given `BUS_ADDRESS`.
#[allow(unsafe_code)]
unsafe impl DirectMemoryAccessRegion for Region {
    fn direct_memory_access_bus_address(&self) -> VirtualDeviceAddress {
        VirtualDeviceAddress::new(BUS_ADDRESS)
    }
    fn read_u64(&self, offset: u64) -> u64 {
        read_u64(&self.0, offset)
    }
    fn write_u64(&mut self, offset: u64, value: u64) {
        write_u64(&self.0, offset, value);
    }
    fn read_bytes(&self, offset: u64, out: &mut [u8]) {
        let at = offset as usize;
        out.copy_from_slice(&self.0.borrow()[at..at + out.len()]);
    }
    fn write_bytes(&mut self, offset: u64, source: &[u8]) {
        let at = offset as usize;
        self.0.borrow_mut()[at..at + source.len()].copy_from_slice(source);
    }
}

/// The two tail registers, as integers, and the rest of BAR0, which reads as zero: a device that
/// has stopped mastering the bus the moment it is asked to.
#[derive(Debug, Default)]
struct Registers {
    receive: u32,
    transmit: u32,
}

impl Tails for Registers {
    fn set_receive_tail(&mut self, value: u32) {
        self.receive = value;
    }
    fn set_transmit_tail(&mut self, value: u32) {
        self.transmit = value;
    }
    fn barrier(&mut self) {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }
}

impl Hardware for Registers {
    fn read(&mut self, _offset: u32) -> u32 {
        0
    }
    fn write(&mut self, _offset: u32, _value: u32) {}
    fn read_flash_status(&mut self, _offset: u32) -> u16 {
        0
    }
    fn delay_microseconds(&mut self, _microseconds: u64) {}
    fn pci_vendor_id(&mut self) -> u16 {
        VENDOR_INTEL
    }
    fn note(&mut self, _note: BringUpObservation) {}
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let memory: Memory = Rc::new(RefCell::new(vec![
        0;
        layout::DIRECT_MEMORY_ACCESS_REGION_BYTES
            as usize
    ]));
    let mut data_plane = DataPlane::new(Region(Rc::clone(&memory)), Registers::default());
    data_plane.start()?;
    assert_eq!(
        data_plane.registers().receive,
        u32::from(RECEIVE_ENTRIES - 1)
    );

    // The device receives a 60-byte frame into descriptor 0: it reads the buffer address the
    // driver posted, writes the bytes there, then writes the length and status back.
    let descriptor = layout::receive_descriptor(0);
    let buffer = (read_u64(&memory, descriptor) - BUS_ADDRESS) as usize;
    let frame: Vec<u8> = (0..60).collect();
    memory.borrow_mut()[buffer..buffer + frame.len()].copy_from_slice(&frame);
    let status = RECEIVE_STATUS_DESCRIPTOR_DONE | RECEIVE_STATUS_END_OF_PACKET;
    write_u64(&memory, descriptor + 8, 60 | u64::from(status) << 32);

    let mut out = [0u8; 2048];
    let length = data_plane
        .receive(&mut out)
        .ok_or("the device wrote a frame, and receive found none")?;
    assert_eq!(&out[..length], &frame[..]);
    assert_eq!(
        data_plane.registers().receive,
        0,
        "descriptor 0 is handed back as the new tail"
    );
    println!("received {length} bytes");

    // Send a frame: the driver fills transmit descriptor 0 and moves the tail past it.
    let reply = [0xffu8; 42];
    data_plane.transmit(&reply)?;
    assert_eq!(data_plane.registers().transmit, 1);
    let descriptor = layout::transmit_descriptor(0);
    let sent_from = (read_u64(&memory, descriptor) - BUS_ADDRESS) as usize;
    assert_eq!(memory.borrow()[sent_from..sent_from + reply.len()], reply);

    // The device sends it and reports done, which frees the descriptor for the next frame.
    let word = read_u64(&memory, descriptor + 8);
    write_u64(
        &memory,
        descriptor + 8,
        word | u64::from(TRANSMIT_STATUS_DESCRIPTOR_DONE) << 32,
    );
    assert!(data_plane.can_transmit());
    println!("sent {} bytes", reply.len());

    // Stop the device: once it no longer masters the bus, the region and the registers come back.
    let (_region, _registers) = data_plane.stop()?;
    println!("stopped");
    Ok(())
}
