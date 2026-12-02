#![no_std]
#![deny(unsafe_code)]
//! **The Intel `e1000e` family, as pure logic**: the 82574L and the Sunrise Point I219.
//!
//! Everything a driver computes, and nothing it touches. A driver may split into a kernel half
//! that resets the controller and reads its MAC address, and a stack half whose [`DataPlane`]
//! points the rings at its region, fills descriptors and moves the tails; this crate serves either,
//! or one driver that does both. A ring's base and tail share a page ([`registers`]), so with an
//! input-output memory management unit (IOMMU) confining direct memory access (DMA), a stack half
//! needs only [`RECEIVE_QUEUE_PAGE`] and [`TRANSMIT_QUEUE_PAGE`] mapped to program the rings and
//! move frames; starting and stopping the device takes four registers in the first page of base
//! address register 0 (BAR0) as well, which a stack half reaches itself or asks the kernel half to
//! write. The register facts
//! come from OpenBSD's `if_em_hw.h` and `pcidevs` for the 82574L and from FreeBSD's Intel
//! shared code for the I219 ([`platform_controller_hub`]).
//!
//! The crate has one `unsafe` item, the [`DirectMemoryAccessRegion`] trait, whose implementation
//! is the caller's promise about its memory; every function is safe to call.

//! # BUGS
//!
//! - **The I219's bring-up and link-up half have run on one part only**, which
//!   [`platform_controller_hub`]'s own BUGS records.
//! - **Legacy descriptors on the I219 are an assumption**, believed from the 8254x lineage and not
//!   read anywhere.
//! - **One receive and one transmit queue, and only receive waits on an interrupt**
//!   ([`enable_receive_interrupts`]). Transmit completion and link status change stay polled. No
//!   checksum offload, no segmentation offload, no jumbo frames. Each is a later decision rather
//!   than an omission.

#[cfg(test)]
extern crate std;

// The README's usage example runs as a doctest, so it cannot drift from the API.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

#[doc(alias = "pch")]
pub mod platform_controller_hub;

/// Register offsets in base address register 0 (BAR0). Read from OpenBSD's `if_em_hw.h`; queue 0 only.
pub mod registers;

/// Offsets inside the DMA region, which the driver allocates contiguous and confines whole.
pub mod layout;

#[cfg(test)]
mod tests;

mod control_registers;
mod data_plane;
mod descriptor;
mod interrupt;
mod supported_devices;

pub use control_registers::{
    DEVICE_CONTROL_AUTO_SPEED_DETECTION_ENABLE, DEVICE_CONTROL_GLOBAL_RESET,
    DEVICE_CONTROL_SET_LINK_UP, DEVICE_STATUS_LINK_UP, EXTENDED_DEVICE_CONTROL_DRIVER_LOAD,
    INTERRUPT_CAUSE_LINK_STATUS_CHANGE, INTERRUPT_CAUSE_RECEIVE_DESCRIPTOR_MINIMUM_THRESHOLD,
    INTERRUPT_CAUSE_RECEIVE_OVERRUN, INTERRUPT_CAUSE_RECEIVE_SEQUENCE_ERROR,
    INTERRUPT_CAUSE_RECEIVE_TIMER, INTERRUPT_CAUSE_TRANSMIT_DESCRIPTOR_WRITTEN_BACK,
    INTERRUPT_CAUSE_TRANSMIT_QUEUE_EMPTY, RECEIVE_FILTER_CONTROL_EXTENDED_DESCRIPTORS_ENABLE,
    RECEIVE_MAC_ADDRESS_HIGH_VALID, is_link_up, receive_control_register_value,
    station_mac_address_from_receive_words, transmit_control_register_value,
    transmit_inter_packet_gap_register_value,
};
pub use data_plane::{
    DataPlane, DirectMemoryAccessRegion, StartError, StopError, Tails, TransmitError,
};
use descriptor::*;
pub use descriptor::{
    BUFFER_BYTES, MAXIMUM_FRAME_BYTES, RECEIVE_ENTRIES, RECEIVE_FRAME_ERROR_MASK,
    RECEIVE_QUEUE_PAGE, RECEIVE_STATUS_DESCRIPTOR_DONE, RECEIVE_STATUS_END_OF_PACKET,
    ReceiveVerdict, TAIL_IN_PAGE, TRANSMIT_COMMAND, TRANSMIT_ENTRIES, TRANSMIT_QUEUE_PAGE,
    TRANSMIT_STATUS_DESCRIPTOR_DONE, receive_verdict, transmit_descriptor_command_word,
};
pub use interrupt::{
    INTERRUPT_THROTTLING_REGISTER_VALUE, RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER_VALUE,
    RECEIVE_DELAY_TIMER_REGISTER_VALUE, RECEIVE_INTERRUPT_CAUSES, enable_receive_interrupts,
    read_and_clear_interrupt_causes,
};
use memory_address_kinds::VirtualDeviceAddress;
/// The register access the I219 sequences and the 82574L's PHY identifier read both take.
pub use platform_controller_hub::Hardware;
pub use supported_devices::{VENDOR_INTEL, is_supported_device, model_name};

#[cfg(kani)]
mod proofs;
#[cfg(kani)]
mod receive_proofs;
#[cfg(kani)]
mod ring_proofs;
