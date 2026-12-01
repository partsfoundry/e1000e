use super::Hardware;

/// PCI configuration offset of the descriptor ring status word (`PCICFG_DESC_RING_STATUS`,
/// OpenBSD's `sys/dev/pci/if_em.h`, then FreeBSD's `sys/dev/e1000/if_em.h`).
#[doc(alias = "PCICFG_DESC_RING_STATUS")]
pub const PCI_CONFIGURATION_DESCRIPTOR_RING_STATUS_REGISTER: u32 = 0xe4;
/// The bit in it that says the descriptor rings need a flush (`FLUSH_DESC_REQUIRED`, OpenBSD's
/// `sys/dev/pci/if_em.h`, then FreeBSD's `sys/dev/e1000/if_em.h`).
#[doc(alias = "FLUSH_DESC_REQUIRED")]
pub const DESCRIPTOR_RING_FLUSH_REQUIRED: u16 = 1 << 8;
/// Future Extended NVM 11 (`FEXTNVM11`), the "disable `MULR` fix" bit, set before the flush. `MULR` is
/// the sources' own term and is left unexpanded: no source expands it for this bit. FreeBSD's
/// `e1000_ich8lan.h` defines `E1000_FEXTNVM11_DISABLE_MULR_FIX` with no comment, and the
/// similar-looking `E1000_TCTL_MULR` ("Multiple request support") is a different bit in the
/// transmit control register; nothing connects them, and the maintainers chose not to guess. "Future
/// Extended NVM 11" is the confirmed expansion of the register (FreeBSD's `e1000_regs.h` comment on
/// `E1000_FEXTNVM11`, offset 0x5BBC). Sources: OpenBSD's `sys/dev/pci/if_em_hw.h`, then FreeBSD's
/// `sys/dev/e1000/e1000_ich8lan.h`.
#[doc(alias = "FEXTNVM11_DISABLE_MULR_FIX")]
#[doc(alias = "E1000_FEXTNVM11_DISABLE_MULR_FIX")]
pub const FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_DISABLE_MULR_FIX: u32 = 1 << 13;
/// The length in bytes of this crate's transmit ring, as `TDLEN` holds it: 16 bytes a descriptor.
pub(crate) const TRANSMIT_RING_LENGTH_BYTES: u32 = crate::TRANSMIT_ENTRIES as u32 * 16;
/// The length in bytes of this crate's receive ring, as `RDLEN` holds it: 16 bytes a descriptor.
pub(crate) const RECEIVE_RING_LENGTH_BYTES: u32 = crate::RECEIVE_ENTRIES as u32 * 16;
/// The dummy transmit's length: FreeBSD sends 512 bytes of the ring itself.
pub(crate) const TRANSMIT_DUMMY_LENGTH_BYTES: u16 = 512;

/// Is a flush required, given the status word and `TDLEN`? FreeBSD flushes nothing when the
/// transmit ring has no length.
pub const fn is_flush_required(status: u16, transmit_descriptor_length: u32) -> bool {
    status & DESCRIPTOR_RING_FLUSH_REQUIRED != 0 && transmit_descriptor_length != 0
}
// The 512-byte length and the flag byte at bit 24 share no bit, so | and ^ compose them
// identically; the compiler checks that here, so the word's
// OR-to-XOR swap is an equivalent mutant.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!((TRANSMIT_DUMMY_LENGTH_BYTES as u64) & (0x02u64 << 24) == 0);

/// The dummy transmit descriptor's second word: insert FCS, 512 bytes, no end of packet and no
/// status report, exactly FreeBSD's `txd_lower`.
pub const fn dummy_transmit_descriptor_command_word() -> u64 {
    TRANSMIT_DUMMY_LENGTH_BYTES as u64 | (0x02u64 << 24)
}
/// **The one divergence.** FreeBSD writes the dummy at its own completion cursor and then
/// writes that same index to `TDT`. This driver has no completion cursor at reset time, so it
/// writes the dummy at the device's current tail and advances the tail by one, which hands the
/// device exactly that descriptor: the effect the FreeBSD comment describes ("assign the ring
/// itself as the data of the next descriptor").
pub const fn tail_after_dummy_transmit(transmit_descriptor_tail: u32, entries: u16) -> u32 {
    (transmit_descriptor_tail + 1) % entries as u32
}
// The mask clears the register's low half, 0x1f and 1 << 8 land in that cleared half, and the two
// small constants and 0x0100_0000 share no bits with each other, so in the OR chain every swapped
// XOR meets two operands that share no bit. The compiler checks that here, so
// the word's OR-to-XOR swaps are equivalent mutants.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(
    0x1f_u32 & 0xffff_c000 == 0
        && (1u32 << 8) & 0xffff_c000 == 0
        && 0x1f & (1u32 << 8) == 0
        && (1u32 << 8) & 0x0100_0000 == 0
);

/// **Receive Descriptor Control** (`E1000_RXDCTL`, FreeBSD's `e1000_regs.h`) for the receive flush:
/// prefetch threshold 31, host threshold 1, granularity in descriptors, the rest of the register
/// kept.
#[doc(alias = "receive descriptor control")]
#[doc(alias = "rxdctl")]
#[doc(alias = "E1000_RXDCTL")]
pub const fn receive_descriptor_control_register_value_for_flush(current: u32) -> u32 {
    (current & 0xffff_c000) | 0x1f | 1 << 8 | 0x0100_0000
}

/// **What the flush needs beyond BAR0 and the region**: the configuration-space status word, which
/// [`Hardware`] does not reach, and the ordering between the region and the registers.
pub trait FlushSupport {
    /// Read the 16-bit descriptor ring status word at
    /// [`PCI_CONFIGURATION_DESCRIPTOR_RING_STATUS_REGISTER`] in the function's configuration space,
    /// fresh each call: the device changes it, so a cached value is wrong.
    fn descriptor_ring_status(&mut self) -> u16;
    /// Order every region access before this against every register access after it, as seen by
    /// the device: the barrier [`crate::Tails::barrier`] describes. Called between writing the
    /// dummy descriptor and the tail write that hands it to the device.
    fn barrier(&mut self);
}

/// What [`empty_descriptor_rings`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EmptiedRings {
    /// The device did not ask for a flush, or the transmit ring has no length.
    NotRequired,
    /// The device asked, and its transmit ring is not the caller's: it is at `base`, not where the
    /// caller's ring is, or its length (`TDLEN`) is not this crate's ring of
    /// [`crate::TRANSMIT_ENTRIES`] descriptors. Nothing was sent, since the dummy descriptor must
    /// go where the device reads and the caller owns, so the reset that follows may hang the device.
    ForeignTransmitRing {
        /// The transmit ring's base as `TDBAL` and `TDBAH` hold it.
        base: u64,
    },
    /// The transmit ring was flushed, and the device then stopped asking.
    TransmitFlushed,
    /// The transmit ring was flushed and the device still asked, but its receive ring is not the
    /// caller's: it is at `base`, not where the caller's ring is, or its length (`RDLEN`) is not
    /// this crate's ring of [`crate::RECEIVE_ENTRIES`] descriptors. Receive was not switched on,
    /// since the device would then read descriptors and write frames into memory the caller does
    /// not own, so the reset that follows may hang the device.
    ForeignReceiveRing {
        /// The receive ring's base as `RDBAL` and `RDBAH` hold it.
        base: u64,
    },
    /// The transmit ring was flushed, the device still asked, and the receive ring was flushed.
    BothFlushed,
}

/// **Empty the descriptor rings before the reset, if the device says it must**: FreeBSD's
/// `em_flush_desc_rings`, `em_flush_tx_ring` and `em_flush_rx_ring` (`if_em.c`), in their order.
/// `region` is the caller's DMA region, whose transmit ring (at
/// [`crate::layout::TRANSMIT_RING_OFFSET_BYTES`] from its bus address) the device must be reading;
/// the dummy descriptor goes into it, and its buffer is the ring itself. The one divergence is
/// said at [`tail_after_dummy_transmit`], and two checks are added: the transmit flush runs only
/// when the device's transmit ring is the region's, at its base and of its length, and the receive
/// flush switches receive on only when the device's receive ring (at
/// [`crate::layout::RECEIVE_RING_OFFSET_BYTES`] from the region's bus address) is the region's in
/// the same way.
///
/// The region is borrowed, not taken: the flush runs during bring-up, before a
/// [`crate::DataPlane`] owns the region, and the region goes on to one. The dummy descriptor
/// asks for no status report, so the device writes nothing back into the region; its only access
/// is the 512-byte read the dummy transmit makes, which the flush waits 250 microseconds for.
/// While the receive flush holds receive on for 150 microseconds, the device may read the
/// region's receive descriptors and write a frame to the buffer one of them names; the check
/// keeps that ring the region's, and the descriptors in it are the caller's.
#[doc(alias = "em_flush_desc_rings")]
#[doc(alias = "em_flush_tx_ring")]
#[doc(alias = "em_flush_rx_ring")]
pub fn empty_descriptor_rings(
    hardware: &mut impl Hardware,
    rings: &mut impl FlushSupport,
    region: &mut impl crate::DirectMemoryAccessRegion,
) -> EmptiedRings {
    use crate::control_registers::{RECEIVE_CONTROL_ENABLE, TRANSMIT_CONTROL_ENABLE};
    use crate::registers::{
        RECEIVE_CONTROL_REGISTER, RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
        RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
        RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER, TRANSMIT_CONTROL_REGISTER,
        TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
        TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
        TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER, TRANSMIT_DESCRIPTOR_TAIL_REGISTER,
    };
    let extended = hardware.read(super::registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_REGISTER);
    hardware.write(
        super::registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_REGISTER,
        extended | FUTURE_EXTENDED_NON_VOLATILE_MEMORY_11_DISABLE_MULR_FIX,
    );
    let status = rings.descriptor_ring_status();
    let transmit_descriptor_length = hardware.read(TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER);
    if !is_flush_required(status, transmit_descriptor_length) {
        return EmptiedRings::NotRequired;
    }
    // The halves share no bit, so their sum is the joined address, and unlike an OR no mutation of
    // the sum survives a test that gives both halves a value.
    let base = u64::from(hardware.read(TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER))
        + (u64::from(hardware.read(TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER)) << 32);
    // The tail is reduced modulo this crate's ring below, which is the device's ring only when
    // the length agrees as well as the base.
    let transmit_ring = region
        .direct_memory_access_bus_address()
        .get()
        .wrapping_add(crate::layout::TRANSMIT_RING_OFFSET_BYTES);
    if base != transmit_ring || transmit_descriptor_length != TRANSMIT_RING_LENGTH_BYTES {
        return EmptiedRings::ForeignTransmitRing { base };
    }
    let transmit_control = hardware.read(TRANSMIT_CONTROL_REGISTER);
    hardware.write(
        TRANSMIT_CONTROL_REGISTER,
        transmit_control | TRANSMIT_CONTROL_ENABLE,
    );
    let tail =
        hardware.read(TRANSMIT_DESCRIPTOR_TAIL_REGISTER) % u32::from(crate::TRANSMIT_ENTRIES);
    let descriptor_offset = crate::layout::transmit_descriptor(tail as u16);
    region.write_u64(descriptor_offset, transmit_ring);
    region.write_u64(
        descriptor_offset + 8,
        dummy_transmit_descriptor_command_word(),
    );
    rings.barrier();
    hardware.write(
        TRANSMIT_DESCRIPTOR_TAIL_REGISTER,
        tail_after_dummy_transmit(tail, crate::TRANSMIT_ENTRIES),
    );
    hardware.delay_microseconds(250);
    if rings.descriptor_ring_status() & DESCRIPTOR_RING_FLUSH_REQUIRED == 0 {
        return EmptiedRings::TransmitFlushed;
    }
    // Receive is switched on below, so the device must hold the region's receive ring, at its
    // base and of its length, before anything of the receive half runs. The halves are joined as
    // the transmit base is.
    let base = u64::from(hardware.read(RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER))
        + (u64::from(hardware.read(RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER)) << 32);
    let receive_descriptor_length = hardware.read(RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER);
    let receive_ring = region
        .direct_memory_access_bus_address()
        .get()
        .wrapping_add(crate::layout::RECEIVE_RING_OFFSET_BYTES);
    if base != receive_ring || receive_descriptor_length != RECEIVE_RING_LENGTH_BYTES {
        return EmptiedRings::ForeignReceiveRing { base };
    }
    let receive_control = hardware.read(RECEIVE_CONTROL_REGISTER);
    hardware.write(
        RECEIVE_CONTROL_REGISTER,
        receive_control & !RECEIVE_CONTROL_ENABLE,
    );
    super::flush_writes(hardware);
    hardware.delay_microseconds(150);
    let current = hardware.read(super::registers::RECEIVE_DESCRIPTOR_CONTROL_REGISTER);
    hardware.write(
        super::registers::RECEIVE_DESCRIPTOR_CONTROL_REGISTER,
        receive_descriptor_control_register_value_for_flush(current),
    );
    hardware.write(
        RECEIVE_CONTROL_REGISTER,
        receive_control | RECEIVE_CONTROL_ENABLE,
    );
    super::flush_writes(hardware);
    hardware.delay_microseconds(150);
    hardware.write(
        RECEIVE_CONTROL_REGISTER,
        receive_control & !RECEIVE_CONTROL_ENABLE,
    );
    EmptiedRings::BothFlushed
}
