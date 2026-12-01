use super::*;

/// Falsification: replayable `falsifications/proofs.a_delivered_frame_always_fits_the_buffer_and_the_room.patch`
/// **No word a device can write makes the driver read outside a buffer or past its caller's
/// space.** The descriptor's second word is entirely the device's; this is every value of it.
///
#[kani::proof]
fn a_delivered_frame_always_fits_the_buffer_and_the_room() {
    let word: u64 = kani::any();
    let room: usize = kani::any();
    if let ReceiveVerdict::Frame(n) = receive_verdict(word, room) {
        assert!(n <= room);
        assert!(n as u64 <= BUFFER_BYTES);
        assert!(n <= MAXIMUM_FRAME_BYTES);
    }
}

/// Falsification: replayable `falsifications/proofs.a_written_descriptor_with_a_frame_error_is_dropped.patch`
/// **A descriptor the device has written with any bit of [`RECEIVE_FRAME_ERROR_MASK`] set is
/// dropped, whatever its length and the caller's room.**
///
#[kani::proof]
fn a_written_descriptor_with_a_frame_error_is_dropped() {
    let word: u64 = kani::any();
    let room: usize = kani::any();
    let status = (word >> 32) as u8;
    let errors = (word >> 40) as u8;
    if status & RECEIVE_STATUS_DESCRIPTOR_DONE != 0 && errors & RECEIVE_FRAME_ERROR_MASK != 0 {
        assert!(receive_verdict(word, room) == ReceiveVerdict::Drop);
    }
}

/// Falsification: replayable `falsifications/proofs.a_written_descriptor_without_end_of_packet_is_dropped.patch`
/// **A descriptor the device has written without end-of-packet is dropped, whatever its length and
/// the caller's room**, since a frame that spans buffers is never reassembled.
///
#[kani::proof]
fn a_written_descriptor_without_end_of_packet_is_dropped() {
    let word: u64 = kani::any();
    let room: usize = kani::any();
    let status = (word >> 32) as u8;
    if status & RECEIVE_STATUS_DESCRIPTOR_DONE != 0 && status & RECEIVE_STATUS_END_OF_PACKET == 0 {
        assert!(receive_verdict(word, room) == ReceiveVerdict::Drop);
    }
}

/// Falsification: replayable `falsifications/proofs.every_ring_offset_is_inside_the_region.patch`
/// **Every descriptor and buffer offset, for any index, lies inside the region.**
///
#[kani::proof]
fn every_ring_offset_is_inside_the_region() {
    let index: u16 = kani::any();
    assert!(layout::receive_descriptor(index) + 16 <= layout::TRANSMIT_RING_OFFSET_BYTES);
    assert!(layout::transmit_descriptor(index) + 16 <= layout::RECEIVE_BUFFERS_OFFSET_BYTES);
    assert!(layout::receive_buffer(index) + BUFFER_BYTES <= layout::TRANSMIT_BUFFERS_OFFSET_BYTES);
    assert!(
        layout::transmit_buffer(index) + BUFFER_BYTES <= layout::DIRECT_MEMORY_ACCESS_REGION_BYTES
    );
}

/// A region whose every word is whatever the device chose at the moment of the read, counting the
/// receive status words the data plane reads.
struct AnyWordRegion {
    status_reads: core::cell::Cell<u32>,
}

// SAFETY: no memory stands behind it and no device reads it; every read is the model checker's
// choice and every write is dropped.
#[allow(unsafe_code)]
unsafe impl DirectMemoryAccessRegion for AnyWordRegion {
    fn direct_memory_access_bus_address(&self) -> VirtualDeviceAddress {
        VirtualDeviceAddress::new(0x8000_0000)
    }
    fn read_u64(&self, offset: u64) -> u64 {
        if offset < layout::TRANSMIT_RING_OFFSET_BYTES && offset % 16 == 8 {
            self.status_reads.set(self.status_reads.get() + 1);
        }
        kani::any()
    }
    fn write_u64(&mut self, _offset: u64, _value: u64) {}
    fn read_bytes(&self, _offset: u64, _out: &mut [u8]) {}
    fn write_bytes(&mut self, _offset: u64, _source: &[u8]) {}
}

struct AnyTails;

impl Tails for AnyTails {
    fn set_receive_tail(&mut self, _value: u32) {}
    fn set_transmit_tail(&mut self, _value: u32) {}
    fn barrier(&mut self) {}
}

/// The four registers stopping the device touches: every read is zero, so the device reports no
/// request pending and the data plane's drop at the end of the harness returns at once.
impl Hardware for AnyTails {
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
    fn note(&mut self, _note: platform_controller_hub::sequence::BringUpObservation) {}
}

/// Falsification: replayable `falsifications/proofs.one_receive_examines_at_most_one_lap_of_the_ring.patch`
/// **One call to `receive` examines at most one lap of the ring, whatever the device writes.** Every
/// status word is chosen afresh at each read, so the device may write each descriptor again the
/// moment it is handed back.
///
#[kani::proof]
#[kani::unwind(66)]
fn one_receive_examines_at_most_one_lap_of_the_ring() {
    let region = AnyWordRegion {
        status_reads: core::cell::Cell::new(0),
    };
    let mut data_plane = DataPlane::new(region, AnyTails);
    assert!(data_plane.start().is_ok());
    let mut out = [0u8; 64];
    let _ = data_plane.receive(&mut out);
    assert!(data_plane.region().status_reads.get() <= u32::from(RECEIVE_ENTRIES));
}
