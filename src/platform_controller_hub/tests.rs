//! The module's host tests.

use super::*;
use crate::VirtualDeviceAddress;

#[test]
fn the_pch_class_is_every_claimed_i219_and_not_qemus_part() {
    assert!(!is_platform_controller_hub_device(0x10d3));
    for &(id, model) in crate::supported_devices::DEVICE_IDS {
        assert_eq!(
            is_platform_controller_hub_device(id),
            model.starts_with("I219"),
            "{id:#06x} {model}"
        );
    }
}

#[test]
fn the_ulp_request_clears_the_indication_and_enforces() {
    let h = ultra_low_power::register_value_requesting_exit(ultra_low_power::H2ME_ULP | 0x1);
    assert_eq!(h & ultra_low_power::H2ME_ULP, 0);
    assert_ne!(h & ultra_low_power::H2ME_ENFORCE_SETTINGS, 0);
    assert_eq!(h & 1, 1, "other bits survive");
    assert_eq!(
        ultra_low_power::register_value_releasing_request(h)
            & ultra_low_power::H2ME_ENFORCE_SETTINGS,
        0
    );
    assert!(!ultra_low_power::is_configuration_done(
        ultra_low_power::FWSM_ULP_CFG_DONE
    ));
    assert!(ultra_low_power::has_management_engine(
        ultra_low_power::ICH_FWSM_FW_VALID
    ));
}

#[test]
fn the_flush_runs_only_when_asked_and_the_ring_has_length() {
    assert!(flush::is_flush_required(
        flush::DESCRIPTOR_RING_FLUSH_REQUIRED,
        256
    ));
    assert!(!flush::is_flush_required(
        flush::DESCRIPTOR_RING_FLUSH_REQUIRED,
        0
    ));
    assert!(!flush::is_flush_required(0, 256));
    assert_eq!(flush::tail_after_dummy_transmit(15, 16), 0);
    assert_eq!(
        flush::receive_descriptor_control_register_value_for_flush(0xffff_ffff) & 0x3fff,
        0x1f | 1 << 8
    );
    assert_ne!(
        flush::receive_descriptor_control_register_value_for_flush(0) & 0x0100_0000,
        0
    );
    // No end of packet, no report status: the dummy is never a frame anyone waits on.
    assert_eq!(
        (flush::dummy_transmit_descriptor_command_word() >> 24) as u8 & (0x01 | 0x08),
        0
    );
}

/// The flush's and the management interface's single bits as the numbers FreeBSD's `if_em.h` and
/// `e1000_ich8lan.h` and OpenBSD's `if_em_hw.h` write them.
#[test]
fn the_flush_and_management_bits_are_the_numbers_the_sources_write() {
    assert_eq!(
        flush::DESCRIPTOR_RING_FLUSH_REQUIRED,
        0x0100,
        "FLUSH_DESC_REQUIRED"
    );
    assert_eq!(
        flush::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_DISABLE_MULR_FIX,
        0x0000_2000,
        "E1000_FEXTNVM11_DISABLE_MULR_FIX"
    );
    use physical_layer_device::management_data_interface_control as mdic;
    assert_eq!(
        mdic::MANAGEMENT_DATA_IO_TRANSACTION_READY,
        0x1000_0000,
        "E1000_MDIC_READY"
    );
    assert_eq!(
        mdic::MANAGEMENT_DATA_IO_TRANSACTION_ERROR,
        0x4000_0000,
        "E1000_MDIC_ERROR"
    );
}

/// The flush's register values exactly as FreeBSD writes them: the dummy descriptor is 512
/// bytes with only `IFCS` (`txd_lower`), the tail moves one slot and wraps, and `RXDCTL` keeps
/// every bit above the two thresholds, including the granularity bit when it was already set.
#[test]
fn the_flush_values_are_freebsds() {
    assert_eq!(flush::dummy_transmit_descriptor_command_word(), 0x0200_0200);
    assert_eq!(flush::tail_after_dummy_transmit(3, 16), 4);
    assert_eq!(flush::tail_after_dummy_transmit(15, 16), 0);
    assert_eq!(
        flush::receive_descriptor_control_register_value_for_flush(0xffff_ffff),
        0xffff_c11f
    );
    assert_eq!(
        flush::receive_descriptor_control_register_value_for_flush(0x0100_0000),
        0x0100_011f
    );
    assert_eq!(
        flush::receive_descriptor_control_register_value_for_flush(0),
        0x0100_011f
    );
}

/// The Management Engine handshake touches only its own two bits: the request sets `ENFORCE_SETTINGS` even
/// when it is already set, and the release clears it and nothing else.
#[test]
fn the_ulp_handshake_changes_only_its_own_bits() {
    assert_eq!(
        ultra_low_power::register_value_requesting_exit(ultra_low_power::H2ME_ENFORCE_SETTINGS)
            & ultra_low_power::H2ME_ENFORCE_SETTINGS,
        ultra_low_power::H2ME_ENFORCE_SETTINGS
    );
    assert_eq!(
        ultra_low_power::register_value_releasing_request(u32::MAX),
        !ultra_low_power::H2ME_ENFORCE_SETTINGS
    );
    assert_eq!(ultra_low_power::register_value_releasing_request(0x1), 0x1);
}

/// A millisecond is a thousand microseconds of the device's clock, and a posted-write flush is
/// one read of `STATUS`, FreeBSD's `E1000_WRITE_FLUSH`.
#[test]
fn a_delay_is_in_milliseconds_and_a_flush_reads_status() {
    let mut s =
        simulator::SimulatedHardware::new(simulator::PhysicalLayerDeviceStartState::Healthy, true);
    delay_milliseconds(&mut s, 3);
    assert_eq!(s.elapsed_microseconds, 3000);
    flush_writes(&mut s);
    assert_eq!(s.reads, [crate::registers::DEVICE_STATUS_REGISTER]);
}

/// One step of the flush, as the recording fakes below saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Read(u32),
    Write(u32, u32),
    Delay(u64),
    Status,
    /// A store to the DMA region, at a byte offset from its base.
    RegionWrite(u64, u64),
    Barrier,
}

type Log = core::cell::RefCell<std::vec::Vec<Step>>;

/// Registers that answer the flush's reads with fixed values and log every access.
struct Registers<'a> {
    values: std::collections::HashMap<u32, u32>,
    log: &'a Log,
}

/// A ring that answers status reads from a queue and logs every access to the same log.
struct Ring<'a> {
    statuses: std::vec::Vec<u16>,
    log: &'a Log,
}

impl Hardware for Registers<'_> {
    fn read(&mut self, offset: u32) -> u32 {
        self.log.borrow_mut().push(Step::Read(offset));
        self.values.get(&offset).copied().unwrap_or(0)
    }
    fn write(&mut self, offset: u32, value: u32) {
        self.log.borrow_mut().push(Step::Write(offset, value));
    }
    fn read_flash_status(&mut self, offset: u32) -> u16 {
        self.read(offset) as u16
    }
    fn delay_microseconds(&mut self, microseconds: u64) {
        self.log.borrow_mut().push(Step::Delay(microseconds));
    }
    fn pci_vendor_id(&mut self) -> u16 {
        0x8086
    }
    fn note(&mut self, _: sequence::BringUpObservation) {}
}

impl flush::FlushSupport for Ring<'_> {
    fn descriptor_ring_status(&mut self) -> u16 {
        self.log.borrow_mut().push(Step::Status);
        self.statuses.remove(0)
    }
    fn barrier(&mut self) {
        self.log.borrow_mut().push(Step::Barrier);
    }
}

/// A DMA region at `bus_address` that logs every store to the same log and reads as zero.
struct LoggedRegion<'a> {
    bus_address: u64,
    log: &'a Log,
}

// SAFETY: no memory stands behind it and no device reads it; the flush tests only log the stores.
#[allow(unsafe_code)]
unsafe impl crate::DirectMemoryAccessRegion for LoggedRegion<'_> {
    fn direct_memory_access_bus_address(&self) -> VirtualDeviceAddress {
        VirtualDeviceAddress::new(self.bus_address)
    }
    fn read_u64(&self, _: u64) -> u64 {
        0
    }
    fn write_u64(&mut self, offset: u64, value: u64) {
        self.log.borrow_mut().push(Step::RegionWrite(offset, value));
    }
    fn read_bytes(&self, _: u64, out: &mut [u8]) {
        out.fill(0);
    }
    fn write_bytes(&mut self, _: u64, _: &[u8]) {
        unreachable!("the flush writes descriptors only");
    }
}

/// The two stores and the barrier the flush makes for the dummy descriptor at `index` of a
/// transmit ring at bus address `ring`.
fn dummy_descriptor(index: u16, ring: u64) -> [Step; 3] {
    let offset = crate::layout::transmit_descriptor(index);
    [
        Step::RegionWrite(offset, ring),
        Step::RegionWrite(offset + 8, flush::dummy_transmit_descriptor_command_word()),
        Step::Barrier,
    ]
}

const RECEIVE_CONTROL: u32 = 0x0400_8002;

/// Runs the flush against a device whose transmit ring is at `device_ring` with its tail at
/// `tail`, whose status reads return `statuses` in turn, for a caller whose region puts its
/// transmit ring at `ring`.
fn flush_steps(
    statuses: &[u16],
    device_ring: u64,
    tail: u32,
    ring: u64,
) -> (flush::EmptiedRings, std::vec::Vec<Step>) {
    flush_steps_with_length(statuses, device_ring, 256, tail, ring)
}

/// The receive ring of a region whose transmit ring is at bus address `ring`.
fn receive_ring_beside(ring: u64) -> u64 {
    ring - crate::layout::TRANSMIT_RING_OFFSET_BYTES + crate::layout::RECEIVE_RING_OFFSET_BYTES
}

/// The length in bytes of this crate's receive ring, as `RDLEN` holds it.
const RECEIVE_RING_LENGTH_BYTES: u32 = crate::RECEIVE_ENTRIES as u32 * 16;

/// [`flush_steps`] with the device's `TDLEN` given as `length` in bytes. The device's receive ring
/// is the caller's.
fn flush_steps_with_length(
    statuses: &[u16],
    device_ring: u64,
    length: u32,
    tail: u32,
    ring: u64,
) -> (flush::EmptiedRings, std::vec::Vec<Step>) {
    flush_steps_with_receive_ring(
        statuses,
        device_ring,
        length,
        tail,
        ring,
        (receive_ring_beside(ring), RECEIVE_RING_LENGTH_BYTES),
    )
}

/// [`flush_steps_with_length`] with the device's receive ring at `device_receive_ring.0` and its
/// `RDLEN` at `device_receive_ring.1` bytes.
fn flush_steps_with_receive_ring(
    statuses: &[u16],
    device_ring: u64,
    length: u32,
    tail: u32,
    ring: u64,
    device_receive_ring: (u64, u32),
) -> (flush::EmptiedRings, std::vec::Vec<Step>) {
    use crate::registers::{
        RECEIVE_CONTROL_REGISTER, RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
        RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
        RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER, TRANSMIT_CONTROL_REGISTER,
        TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
        TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
        TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER, TRANSMIT_DESCRIPTOR_TAIL_REGISTER,
    };
    let log = Log::default();
    let values = [
        (
            registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_REGISTER,
            // The bit the flush sets is already on, so an XOR in place of the OR would clear it.
            0x1 | flush::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_DISABLE_MULR_FIX,
        ),
        (TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER, length),
        (
            TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
            device_ring as u32,
        ),
        (
            TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
            (device_ring >> 32) as u32,
        ),
        // TRANSMIT_CONTROL_ENABLE (0x2) is already on, so an XOR in place of the OR would clear it.
        (TRANSMIT_CONTROL_REGISTER, 0x8 | 0x2),
        (TRANSMIT_DESCRIPTOR_TAIL_REGISTER, tail),
        (RECEIVE_CONTROL_REGISTER, RECEIVE_CONTROL),
        (
            RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
            device_receive_ring.0 as u32,
        ),
        (
            RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
            (device_receive_ring.0 >> 32) as u32,
        ),
        (
            RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER,
            device_receive_ring.1,
        ),
        (registers::RECEIVE_DESCRIPTOR_CONTROL_REGISTER, 0x0001_0000),
    ]
    .into_iter()
    .collect();
    let mut hardware = Registers { values, log: &log };
    let mut rings = Ring {
        statuses: statuses.to_vec(),
        log: &log,
    };
    let mut region = LoggedRegion {
        bus_address: ring - crate::layout::TRANSMIT_RING_OFFSET_BYTES,
        log: &log,
    };
    let outcome = flush::empty_descriptor_rings(&mut hardware, &mut rings, &mut region);
    (outcome, log.into_inner())
}

const MULR_FIX_DISABLED: Step = Step::Write(
    registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_REGISTER,
    0x1 | flush::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_DISABLE_MULR_FIX,
);

/// Without the request bit, the flush only sets `DISABLE_MULR_FIX` and stops.
#[test]
fn the_flush_without_a_request_only_disables_the_mulr_fix() {
    let (outcome, steps) = flush_steps(&[0], 0x1000, 3, 0x1000);
    assert_eq!(outcome, flush::EmptiedRings::NotRequired);
    assert_eq!(
        steps,
        [
            Step::Read(registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_REGISTER),
            MULR_FIX_DISABLED,
            Step::Status,
            Step::Read(crate::registers::TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER),
        ]
    );
}

/// A transmit ring the caller does not own is never written, and neither is any register past
/// `FEXTNVM11`.
#[test]
fn the_flush_refuses_a_transmit_ring_that_is_not_the_callers() {
    let (outcome, steps) = flush_steps(
        &[flush::DESCRIPTOR_RING_FLUSH_REQUIRED],
        0x2_0000_1000,
        3,
        0x1000,
    );
    assert_eq!(
        outcome,
        flush::EmptiedRings::ForeignTransmitRing {
            base: 0x2_0000_1000
        }
    );
    let writes: std::vec::Vec<_> = steps
        .iter()
        .filter(|s| matches!(s, Step::Write(..) | Step::RegionWrite(..)))
        .collect();
    assert_eq!(writes, [&MULR_FIX_DISABLED]);
}

/// A transmit ring at the caller's base but of another length is not the caller's either: its
/// tail would index a ring this crate does not lay out.
#[test]
fn the_flush_refuses_a_transmit_ring_of_another_length() {
    let (outcome, steps) = flush_steps_with_length(
        &[flush::DESCRIPTOR_RING_FLUSH_REQUIRED],
        0x1000,
        512,
        20,
        0x1000,
    );
    assert_eq!(
        outcome,
        flush::EmptiedRings::ForeignTransmitRing { base: 0x1000 }
    );
    let writes: std::vec::Vec<_> = steps
        .iter()
        .filter(|s| matches!(s, Step::Write(..) | Step::RegionWrite(..)))
        .collect();
    assert_eq!(writes, [&MULR_FIX_DISABLED]);
}

/// The full flush in FreeBSD's order: transmit enabled, the dummy at the tail, the tail advanced,
/// 250 µs, then the receive ring checked against the region, disabled, rethresholded, pulsed on for 150 µs and disabled.
#[test]
fn the_flush_runs_both_rings_in_freebsds_order() {
    use crate::registers::{
        DEVICE_STATUS_REGISTER, RECEIVE_CONTROL_REGISTER,
        RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
        RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
        RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER, TRANSMIT_CONTROL_REGISTER,
        TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
        TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
        TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER, TRANSMIT_DESCRIPTOR_TAIL_REGISTER,
    };
    let ring = 0x1_0000_1000;
    let required = flush::DESCRIPTOR_RING_FLUSH_REQUIRED;
    let (outcome, steps) = flush_steps(&[required, required], ring, 15, ring);
    assert_eq!(outcome, flush::EmptiedRings::BothFlushed);
    assert_eq!(
        steps,
        [
            Step::Read(registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_REGISTER),
            MULR_FIX_DISABLED,
            Step::Status,
            Step::Read(TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER),
            Step::Read(TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER),
            Step::Read(TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER),
            Step::Read(TRANSMIT_CONTROL_REGISTER),
            Step::Write(TRANSMIT_CONTROL_REGISTER, 0x8 | 0x2),
            Step::Read(TRANSMIT_DESCRIPTOR_TAIL_REGISTER),
            dummy_descriptor(15, ring)[0],
            dummy_descriptor(15, ring)[1],
            dummy_descriptor(15, ring)[2],
            Step::Write(TRANSMIT_DESCRIPTOR_TAIL_REGISTER, 0),
            Step::Delay(250),
            Step::Status,
            Step::Read(RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER),
            Step::Read(RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER),
            Step::Read(RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER),
            Step::Read(RECEIVE_CONTROL_REGISTER),
            Step::Write(RECEIVE_CONTROL_REGISTER, RECEIVE_CONTROL & !0x2),
            Step::Read(DEVICE_STATUS_REGISTER),
            Step::Delay(150),
            Step::Read(registers::RECEIVE_DESCRIPTOR_CONTROL_REGISTER),
            Step::Write(
                registers::RECEIVE_DESCRIPTOR_CONTROL_REGISTER,
                flush::receive_descriptor_control_register_value_for_flush(0x0001_0000)
            ),
            Step::Write(RECEIVE_CONTROL_REGISTER, RECEIVE_CONTROL | 0x2),
            Step::Read(DEVICE_STATUS_REGISTER),
            Step::Delay(150),
            Step::Write(RECEIVE_CONTROL_REGISTER, RECEIVE_CONTROL & !0x2),
        ]
    );
}

/// A tail that reads as all ones, as a device gone from the bus reads, is reduced to a slot of the
/// ring before anything adds to it: the dummy lands in slot 15 and the tail wraps to 0.
#[test]
fn the_flush_reduces_an_all_ones_tail_to_a_slot_of_the_ring() {
    let required = flush::DESCRIPTOR_RING_FLUSH_REQUIRED;
    let (outcome, steps) = flush_steps(&[required, 0], 0x1000, u32::MAX, 0x1000);
    assert_eq!(outcome, flush::EmptiedRings::TransmitFlushed);
    assert!(
        steps
            .windows(3)
            .any(|three| three == dummy_descriptor(15, 0x1000))
    );
    assert!(steps.contains(&Step::Write(
        crate::registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER,
        0
    )));
}

/// When the transmit flush clears the request, the receive ring is left alone.
#[test]
fn the_flush_stops_after_the_transmit_ring_when_the_request_clears() {
    let (outcome, steps) = flush_steps(
        &[flush::DESCRIPTOR_RING_FLUSH_REQUIRED, 0],
        0x1000,
        0,
        0x1000,
    );
    assert_eq!(outcome, flush::EmptiedRings::TransmitFlushed);
    assert!(!steps.iter().any(
        |s| matches!(s, Step::Write(o, _) if *o == crate::registers::RECEIVE_CONTROL_REGISTER)
    ));
    assert!(
        steps
            .windows(3)
            .any(|three| three == dummy_descriptor(0, 0x1000))
    );
    assert!(steps.contains(&Step::Write(
        crate::registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER,
        1
    )));
}

/// The writes a flush made after the tail write that hands the dummy to the device: everything of
/// the receive half.
fn writes_after_the_tail(steps: &[Step]) -> std::vec::Vec<Step> {
    let tail = steps
        .iter()
        .position(|s| {
            matches!(s, Step::Write(o, _) if *o == crate::registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER)
        })
        .expect("the transmit half ran");
    steps[tail + 1..]
        .iter()
        .filter(|s| matches!(s, Step::Write(..) | Step::RegionWrite(..)))
        .copied()
        .collect()
}

/// A receive ring the caller does not own is never switched on: once the transmit flush is done,
/// the flush writes nothing at all. Both halves of the base are set, so a join of them other than
/// the sum is seen.
#[test]
fn the_flush_refuses_a_receive_ring_that_is_not_the_callers() {
    let required = flush::DESCRIPTOR_RING_FLUSH_REQUIRED;
    let (outcome, steps) = flush_steps_with_receive_ring(
        &[required, required],
        0x1000,
        256,
        3,
        0x1000,
        (0x2_0000_3000, RECEIVE_RING_LENGTH_BYTES),
    );
    assert_eq!(
        outcome,
        flush::EmptiedRings::ForeignReceiveRing {
            base: 0x2_0000_3000
        }
    );
    assert!(
        steps
            .windows(3)
            .any(|three| three == dummy_descriptor(3, 0x1000))
    );
    assert_eq!(writes_after_the_tail(&steps), []);
}

/// A receive ring at the caller's base but of another length is not the caller's either: the
/// device would read descriptors past the end of the region's ring.
#[test]
fn the_flush_refuses_a_receive_ring_of_another_length() {
    let required = flush::DESCRIPTOR_RING_FLUSH_REQUIRED;
    let ring = 0x3_0000_5000;
    let (outcome, steps) = flush_steps_with_receive_ring(
        &[required, required],
        ring,
        256,
        3,
        ring,
        (receive_ring_beside(ring), RECEIVE_RING_LENGTH_BYTES * 2),
    );
    assert_eq!(
        outcome,
        flush::EmptiedRings::ForeignReceiveRing {
            base: receive_ring_beside(ring)
        }
    );
    assert_eq!(writes_after_the_tail(&steps), []);
}

/// A receive ring whose base has both halves set and agrees with the region is flushed: the check
/// joins the halves into the region's address and compares the length, nothing else.
#[test]
fn the_flush_runs_the_receive_ring_when_both_halves_of_its_base_agree() {
    let required = flush::DESCRIPTOR_RING_FLUSH_REQUIRED;
    let ring = 0x3_0000_5000;
    let (outcome, steps) = flush_steps(&[required, required], ring, 3, ring);
    assert_eq!(outcome, flush::EmptiedRings::BothFlushed);
    assert!(writes_after_the_tail(&steps).contains(&Step::Write(
        crate::registers::RECEIVE_CONTROL_REGISTER,
        RECEIVE_CONTROL | 0x2
    )));
}
