//! **The data plane**: the regions and tails a driver supplies, and the receive and transmit loop
//! over them.

use super::*;

/// The DMA region, as the data plane reads and writes it, and where the device sees it. Offsets
/// are bytes from the region's base; an implementation bounds them (a mapped window, for example,
/// that panics on an out-of-window offset rather than touching memory it was not given).
///
/// The device writes this memory behind the compiler's back, and reads what the driver writes
/// without the compiler seeing a reader. So every method is a volatile access
/// (`core::ptr::read_volatile` and `write_volatile`, or a copy built from them): a read is never
/// served from an earlier one, and a write is never dropped or merged. `&self` on the reads is a
/// borrow of the mapping, not a promise that the memory does not change. An implementation over a
/// plain slice satisfies the signatures and is right only against a simulated device, as the
/// host tests use one. Ordering against the device is [`Tails::barrier`]'s.
///
/// The value is the region: whoever holds it holds the memory. [`DataPlane`] takes it by value
/// and gives it back only once the device has stopped, so the memory cannot be freed or reused
/// while the device may still write it.
///
/// # Safety
///
/// The data plane hands the device addresses built from [`DirectMemoryAccessRegion::direct_memory_access_bus_address`],
/// and the device reads and writes them with nothing in Rust checking. An implementation promises
/// four things, for as long as the value lives:
///
/// 1. **The bus address is where the device sees this memory.** The device's access to
///    [`DirectMemoryAccessRegion::direct_memory_access_bus_address`] plus an offset reaches the same byte the methods
///    reach at that offset, for every offset in the region, and every call returns the same
///    address. Under an input-output memory management unit (IOMMU) it is the IOMMU's address,
///    not the processor's physical one.
/// 2. **The memory is valid for the region's length.** It is
///    [`layout::DIRECT_MEMORY_ACCESS_REGION_BYTES`] long, contiguous as the device sees it, and
///    that span does not run past the top of the address space.
/// 3. **Nobody else accesses it.** Apart from the device, the memory is read and written only
///    through this trait's methods on this one value: no other mapping, no copy of the value that
///    reaches the same memory, no other device.
/// 4. **It stays mapped while the value lives.** The memory is not freed, unmapped or handed to
///    anything else until the value is dropped, so a value that is never dropped (leaked with
///    `core::mem::forget`, for example) keeps it forever.
#[allow(unsafe_code)] // The four promises above are the contract; the crate implements nothing.
pub unsafe trait DirectMemoryAccessRegion {
    /// The bus address of the region's first byte: where the device sees offset 0, as an address
    /// in the device's own address space. The data plane reads it once, when it takes the region.
    #[doc(alias = "bus address")]
    #[doc(alias = "dma_addr_t")]
    fn direct_memory_access_bus_address(&self) -> VirtualDeviceAddress;
    /// Read the little-endian `u64` at `offset`, as one volatile 64-bit load.
    fn read_u64(&self, offset: u64) -> u64;
    /// Write `value` at `offset`, little-endian, as one volatile 64-bit store.
    fn write_u64(&mut self, offset: u64, value: u64);
    /// Copy `out.len()` bytes starting at `offset` into `out`, by volatile loads.
    fn read_bytes(&self, offset: u64, out: &mut [u8]);
    /// Copy `source` to `offset`, by volatile stores.
    fn write_bytes(&mut self, offset: u64, source: &[u8]);
}

/// The two tail registers, and the ordering between them and the region. The only register writes
/// the data plane makes while it runs; starting it ([`DataPlane::start`]) and stopping it
/// ([`DataPlane::stop`]) go through [`Hardware`] as well.
///
/// Each tail write is one volatile 32-bit store to the queue's page of BAR0. The device acts on
/// every transmit tail write, so none may be dropped or merged.
///
/// **A receive tail write may be held back.** Each value the data plane passes names the newest
/// descriptor it has handed back, so a later value covers every earlier one: an implementation may
/// keep only the newest and store it later, after a [`Tails::barrier`]. The descriptors it covers
/// stay the driver's until that store, so the store must come before the caller waits for more
/// frames, or the device runs out of descriptors and drops what arrives. OpenBSD's `em` does the
/// same: `em_rxrefill_locked` (`if_em.c`) writes `RDT` once per batch `em_rxfill` refills. Under
/// QEMU, one store per burst of 15 frames instead of one per frame drains the burst 15 to 19 times
/// faster with the Kernel Virtual Machine (KVM) and 3 to 7 times faster without it;
/// [`docs/qemu.md`](https://github.com/partsfoundry/e1000e_ethernet/blob/main/docs/qemu.md) has the measurement.
///
/// [`Tails::barrier`] orders the region against the device on every architecture the crate builds
/// for: on `x86_64` a compiler fence (`core::sync::atomic::compiler_fence`) is enough, since the
/// processor keeps stores in order and loads in order; on `aarch64` it is `dmb osh` (the Arm
/// Architecture Reference Manual's `DMB OSHST` and `DMB OSHLD` are its store and load halves); on
/// `riscv64` it is `fence iorw, iorw`, every device and memory access in both sets, wider than the
/// `fence w,w`, `fence r,r` and `fence rw,rw` that OpenBSD's `riscv64` `atomic.h` uses for memory.
pub trait Tails {
    /// Write the receive tail (`RDT`), as one volatile 32-bit store, now or held back to a later
    /// store of a newer value.
    fn set_receive_tail(&mut self, value: u32);
    /// Write the transmit tail (`TDT`), as one volatile 32-bit store.
    fn set_transmit_tail(&mut self, value: u32);
    /// Order every region access before this against every access after it, as seen by the device.
    /// Called between filling a descriptor and the tail write that announces it, and between
    /// reading a status and reading the bytes it covers.
    fn barrier(&mut self);
}

/// Why a frame was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransmitError {
    /// Empty, or longer than [`MAXIMUM_FRAME_BYTES`].
    BadLength,
    /// Every descriptor is still the device's.
    Full,
    /// No [`DataPlane::start`] has succeeded, so the device's transmit ring is not this data
    /// plane's.
    NotStarted,
}

impl core::fmt::Display for TransmitError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            TransmitError::BadLength => "the frame is empty or longer than the maximum frame size",
            TransmitError::Full => "every transmit descriptor still belongs to the device",
            TransmitError::NotStarted => "the data plane has not started",
        })
    }
}

impl core::error::Error for TransmitError {}

/// Why [`DataPlane::start`] refused. Either way it wrote nothing, and the data plane stays
/// unstarted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StartError {
    /// `RCTL.EN` or `TCTL.EN` was already set: the device may be walking rings at addresses the
    /// data plane did not give it, and a ring's base must not change under a running device. The
    /// enable bits are the data plane's to set.
    DeviceRunning,
    /// `CTRL.GIO_MASTER_DISABLE` was set, as [`DataPlane::stop`] leaves it: the device cannot reach
    /// memory until a reset (as [`platform_controller_hub::sequence::global_reset`] makes) clears
    /// it.
    BusMasteringDisabled,
}

impl core::fmt::Display for StartError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            StartError::DeviceRunning => "receive or transmit was already enabled",
            StartError::BusMasteringDisabled => {
                "bus mastering is disabled, and the device needs a reset"
            }
        })
    }
}

impl core::error::Error for StartError {}

/// **The data plane**: the DMA region, the device's registers and two ring cursors. Everything a
/// network stack does to the device goes through this, so all of it runs on the host against a
/// simulated device. It owns the region and the registers (`D`), and gives the region back only
/// after stopping the device's DMA ([`DataPlane::stop`], or dropping it). Every method is safe;
/// the one `unsafe` a caller writes is the `unsafe impl` of [`DirectMemoryAccessRegion`].
/// [`DataPlane::start`] writes the ring registers from the region's bus address, then the enables.
/// It trusts that its [`Hardware`] and [`Tails`] are this device's registers, as `virtio-drivers`
/// trusts its safe `Transport`: a caller that writes the ring registers itself can undo that.
///
/// One frame each way, against a stand-in device (hidden here, shown in `examples/host_ring.rs`):
///
/// ```
/// use e1000e_ethernet::{DataPlane, DirectMemoryAccessRegion, RECEIVE_STATUS_DESCRIPTOR_DONE, layout};
/// # use std::{cell::RefCell, rc::Rc};
/// const BASE: u64 = 0x1000_0000;
/// # struct Region(Rc<RefCell<Vec<u8>>>);
/// # // SAFETY: the simulated device, through the other `Rc`, is the only other user of the memory.
/// # unsafe impl DirectMemoryAccessRegion for Region { fn direct_memory_access_bus_address(&self) -> memory_address_kinds::VirtualDeviceAddress { memory_address_kinds::VirtualDeviceAddress::new(BASE) } fn read_u64(&self, o: u64) -> u64 { let mut w = [0; 8]; self.read_bytes(o, &mut w); u64::from_le_bytes(w) } fn write_u64(&mut self, o: u64, v: u64) { self.write_bytes(o, &v.to_le_bytes()) } fn read_bytes(&self, o: u64, out: &mut [u8]) { out.copy_from_slice(&self.0.borrow()[o as usize..][..out.len()]) } fn write_bytes(&mut self, o: u64, s: &[u8]) { self.0.borrow_mut()[o as usize..][..s.len()].copy_from_slice(s) } }
/// # #[derive(Debug, Default)] struct Registers { receive: u32, transmit: u32 }
/// # impl e1000e_ethernet::Tails for Registers { fn set_receive_tail(&mut self, v: u32) { self.receive = v } fn set_transmit_tail(&mut self, v: u32) { self.transmit = v } fn barrier(&mut self) {} }
/// # impl e1000e_ethernet::Hardware for Registers { fn read(&mut self, _: u32) -> u32 { 0 } fn write(&mut self, _: u32, _: u32) {} fn read_flash_status(&mut self, _: u32) -> u16 { 0 } fn delay_microseconds(&mut self, _: u64) {} fn pci_vendor_id(&mut self) -> u16 { e1000e_ethernet::VENDOR_INTEL } fn note(&mut self, _: e1000e_ethernet::platform_controller_hub::sequence::BringUpObservation) {} }
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let memory = Rc::new(RefCell::new(vec![0; layout::DIRECT_MEMORY_ACCESS_REGION_BYTES as usize]));
/// # let device = |offset: u64, bytes: &[u8]| memory.borrow_mut()[offset as usize..][..bytes.len()].copy_from_slice(bytes);
/// let mut data_plane = DataPlane::new(Region(memory.clone()), Registers::default());
/// data_plane.start()?;
/// // The device writes a 60-byte frame into the buffer descriptor 0 names, then its status.
/// let descriptor = layout::receive_descriptor(0);
/// let buffer = data_plane.region().read_u64(descriptor) - BASE;
/// device(buffer, &[0xab; 60]);
/// let done = u64::from(RECEIVE_STATUS_DESCRIPTOR_DONE | e1000e_ethernet::RECEIVE_STATUS_END_OF_PACKET);
/// device(descriptor + 8, &(60 | done << 32).to_le_bytes());
/// let mut frame = [0; 2048];
/// assert_eq!(data_plane.receive(&mut frame), Some(60));
/// // One frame out: transmit descriptor 0 is filled and the tail moves past it.
/// data_plane.transmit(&frame[..60])?;
/// assert_eq!(data_plane.registers().transmit, 1);
/// let (_region, _registers) = data_plane.stop()?; // The device's DMA stopped; the region is back.
/// # Ok(()) }
/// ```
#[derive(Debug)]
pub struct DataPlane<R: DirectMemoryAccessRegion, D: Tails + Hardware> {
    /// `None` only inside [`DataPlane::stop`] and [`Drop::drop`], once the two are taken out.
    owned: Option<Owned<R, D>>,
    bus_address: u64,
    /// The last [`DataPlane::start`] succeeded: the device's rings are this region's.
    started: bool,
    receive_next: u16,
    transmit_next: u16,
    transmit_clean: u16,
    dropped: u32,
    dropped_for_lack_of_room: u32,
}

#[derive(Debug)]
struct Owned<R, D> {
    region: R,
    device: D,
}

/// The device's DMA did not stop: [`DataPlane::stop`] cleared both enables and asked the device to
/// stop mastering the bus, and `STATUS.GIO_MASTER_ENABLE` was still set when the wait ran out. The
/// region was leaked, since the device may still write it; the registers come back here. A
/// device in this state needs a reset (as [`platform_controller_hub::sequence::global_reset`]
/// makes) before it is used again.
pub struct StopError<D> {
    registers: D,
}

impl<D> StopError<D> {
    /// The registers, to reset the device or report it.
    pub fn into_inner(self) -> D {
        self.registers
    }
}

// By hand, so that the registers need not be `Debug` for the error to be.
impl<D> core::fmt::Debug for StopError<D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StopError").finish_non_exhaustive()
    }
}

impl<D> core::fmt::Display for StopError<D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("the device was still mastering the bus when the wait ran out")
    }
}

impl<D> core::error::Error for StopError<D> {}

/// Stop the device's DMA, as `e1000e_disable_pcie_master` does before a reset, and report whether
/// it stopped. Clear `RCTL.EN` and `TCTL.EN`, so neither ring is walked further; set
/// `CTRL.GIO_MASTER_DISABLE`, so the device issues no new bus-master request; then wait, up to
/// [`platform_controller_hub::reset::MASTER_WAIT_MICROSECONDS`] in 100-microsecond steps, for
/// `STATUS.GIO_MASTER_ENABLE` to clear, which says every request it had issued has completed.
fn stop_direct_memory_access(device: &mut impl Hardware) -> bool {
    use platform_controller_hub::reset;
    let receive_control = device.read(registers::RECEIVE_CONTROL_REGISTER);
    device.write(
        registers::RECEIVE_CONTROL_REGISTER,
        receive_control & !control_registers::RECEIVE_CONTROL_ENABLE,
    );
    let transmit_control = device.read(registers::TRANSMIT_CONTROL_REGISTER);
    device.write(
        registers::TRANSMIT_CONTROL_REGISTER,
        transmit_control & !control_registers::TRANSMIT_CONTROL_ENABLE,
    );
    let device_control = device.read(registers::DEVICE_CONTROL_REGISTER);
    device.write(
        registers::DEVICE_CONTROL_REGISTER,
        device_control | reset::CTRL_GIO_MASTER_DISABLE,
    );
    for _ in 0..reset::MASTER_WAIT_MICROSECONDS / 100 {
        if device.read(registers::DEVICE_STATUS_REGISTER) & reset::STATUS_GIO_MASTER_ENABLE == 0 {
            return true;
        }
        device.delay_microseconds(100);
    }
    false
}

/// Both descriptor rings of the region at `bus_address`: base, length, head and tail, each tail at
/// zero, so both rings are empty until the data plane posts to them. The device must have receive
/// and transmit disabled, as [`DataPlane::start`] checks: a ring's base must not change under a
/// running device.
fn program_descriptor_rings(device: &mut impl Hardware, bus_address: u64) {
    use platform_controller_hub::flush::{RECEIVE_RING_LENGTH_BYTES, TRANSMIT_RING_LENGTH_BYTES};
    let rings = [
        (
            bus_address.wrapping_add(layout::RECEIVE_RING_OFFSET_BYTES),
            RECEIVE_RING_LENGTH_BYTES,
            registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
            registers::RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
            registers::RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER,
            registers::RECEIVE_DESCRIPTOR_HEAD_REGISTER,
            registers::RECEIVE_DESCRIPTOR_TAIL_REGISTER,
        ),
        (
            bus_address.wrapping_add(layout::TRANSMIT_RING_OFFSET_BYTES),
            TRANSMIT_RING_LENGTH_BYTES,
            registers::TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER,
            registers::TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER,
            registers::TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER,
            registers::TRANSMIT_DESCRIPTOR_HEAD_REGISTER,
            registers::TRANSMIT_DESCRIPTOR_TAIL_REGISTER,
        ),
    ];
    for (base, length, low, high, length_register, head, tail) in rings {
        device.write(low, base as u32);
        device.write(high, (base >> 32) as u32);
        device.write(length_register, length);
        device.write(head, 0);
        device.write(tail, 0);
    }
}

impl<R: DirectMemoryAccessRegion, D: Tails + Hardware> DataPlane<R, D> {
    /// A data plane that owns `region` and `device`. It touches neither until
    /// [`DataPlane::start`], which points the device's rings at the region; until a start
    /// succeeds, [`DataPlane::receive`] and [`DataPlane::transmit`] refuse.
    ///
    /// # Panics
    ///
    /// When the region, [`layout::DIRECT_MEMORY_ACCESS_REGION_BYTES`] long from its bus address,
    /// would run past the top of the address space, since every buffer address is the base plus
    /// an offset. A region that keeps its promises never does; [`DataPlane::try_new`] refuses that
    /// case instead.
    pub fn new(region: R, device: D) -> DataPlane<R, D> {
        match DataPlane::try_new(region, device) {
            Ok(data_plane) => data_plane,
            Err(_) => {
                panic!("the direct memory access region runs past the top of the address space")
            }
        }
    }

    /// A data plane that owns `region` and `device`, or both back when the region,
    /// [`layout::DIRECT_MEMORY_ACCESS_REGION_BYTES`] long from its bus address, would run past the
    /// top of the address space. [`DataPlane::new`] without the panic.
    ///
    /// # Errors
    ///
    /// The region and the device, untouched, when the region would wrap.
    pub fn try_new(region: R, device: D) -> Result<DataPlane<R, D>, (R, D)> {
        let bus_address = region.direct_memory_access_bus_address().get();
        if bus_address
            .checked_add(layout::DIRECT_MEMORY_ACCESS_REGION_BYTES)
            .is_none()
        {
            return Err((region, device));
        }
        Ok(DataPlane {
            owned: Some(Owned { region, device }),
            bus_address,
            started: false,
            receive_next: 0,
            transmit_next: 0,
            transmit_clean: 0,
            dropped: 0,
            dropped_for_lack_of_room: 0,
        })
    }

    fn owned(&self) -> &Owned<R, D> {
        match &self.owned {
            Some(owned) => owned,
            None => unreachable!("taken only by stop and drop, which consume the data plane"),
        }
    }

    fn owned_mut(&mut self) -> &mut Owned<R, D> {
        match &mut self.owned {
            Some(owned) => owned,
            None => unreachable!("taken only by stop and drop, which consume the data plane"),
        }
    }

    /// The region, to read what the device wrote (a status the caller wants to see before
    /// [`DataPlane::receive`] consumes it, for example). Read-only: a write could aim a descriptor
    /// outside the region.
    pub fn region(&self) -> &R {
        &self.owned().region
    }

    /// The registers, to read what the device reports.
    pub fn registers(&self) -> &D {
        &self.owned().device
    }

    /// The registers, for the work the data plane does not do (acknowledging an interrupt or
    /// reading the link, for example).
    pub fn registers_mut(&mut self) -> &mut D {
        &mut self.owned_mut().device
    }

    /// Stop the device's DMA and hand back the region and the registers. Clear `RCTL.EN` and
    /// `TCTL.EN`, set `CTRL.GIO_MASTER_DISABLE` and wait, up to 80 milliseconds, for
    /// `STATUS.GIO_MASTER_ENABLE` to clear. The device is left with bus mastering disabled, and
    /// needs a reset before it is brought up again.
    ///
    /// # Errors
    ///
    /// [`StopError`], holding the registers, when the wait runs out. The region is leaked
    /// then, never returned: the device may still write it.
    ///
    /// # Dropping and leaking
    ///
    /// Dropping a data plane stops the device the same way, then drops the registers and, if the
    /// device stopped, the region; if it did not, the region is leaked rather than released under
    /// a device that may still write it. Leaking the data plane itself (`core::mem::forget`)
    /// leaks the region with it, which is sound for the same reason: the memory is never handed
    /// back, so nothing else can be given it while the device runs.
    pub fn stop(mut self) -> Result<(R, D), StopError<D>> {
        let Some(Owned { region, mut device }) = self.owned.take() else {
            unreachable!("taken only by stop and drop, which consume the data plane");
        };
        if stop_direct_memory_access(&mut device) {
            Ok((region, device))
        } else {
            core::mem::forget(region);
            Err(StopError { registers: device })
        }
    }

    /// A running count of the frames the device wrote that [`DataPlane::receive`] did not
    /// deliver to the caller, for any reason. It wraps at `u32::MAX`. A caller reads it to see
    /// loss that the receive path otherwise absorbs.
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Of [`DataPlane::dropped`], a running count of the frames that were good but longer than
    /// the room the caller gave that [`DataPlane::receive`] call. It wraps at `u32::MAX`. A
    /// caller reads it to tell a too-small buffer from a frame the device flagged as bad.
    pub fn dropped_for_lack_of_room(&self) -> u32 {
        self.dropped_for_lack_of_room
    }

    /// The receive descriptor the next [`DataPlane::receive`] looks at, for a caller that wants to
    /// peek at its status without consuming it.
    pub fn receive_cursor(&self) -> u16 {
        self.receive_next
    }

    /// **Start the rings over this region.** Refuse, writing nothing, when receive or transmit is
    /// already enabled or bus mastering is disabled. Otherwise post every receive buffer and clear
    /// the transmit ring, then program both rings' base, length, head and tail registers from the
    /// region's bus address (heads and transmit tail at zero), move the receive tail to the last
    /// slot, which gives the device every descriptor but one (a ring with head equal to tail is
    /// empty, so one slot always separates them), and set `RCTL.EN` and `TCTL.EN`, keeping the rest
    /// of both registers as the caller programmed them
    /// ([`receive_control_register_value`](crate::receive_control_register_value) and
    /// [`transmit_control_register_value`](crate::transmit_control_register_value)).
    ///
    /// A data plane starts once: after a start, receive and transmit are enabled, so a second call
    /// refuses with [`StartError::DeviceRunning`].
    ///
    /// # Errors
    ///
    /// [`StartError::DeviceRunning`] when `RCTL.EN` or `TCTL.EN` is set, and
    /// [`StartError::BusMasteringDisabled`] when `CTRL.GIO_MASTER_DISABLE` is set.
    pub fn start(&mut self) -> Result<(), StartError> {
        let bus_address = self.bus_address;
        let Owned { region, device } = self.owned_mut();
        let receive_control = device.read(registers::RECEIVE_CONTROL_REGISTER);
        let transmit_control = device.read(registers::TRANSMIT_CONTROL_REGISTER);
        if receive_control & control_registers::RECEIVE_CONTROL_ENABLE != 0
            || transmit_control & control_registers::TRANSMIT_CONTROL_ENABLE != 0
        {
            return Err(StartError::DeviceRunning);
        }
        if device.read(registers::DEVICE_CONTROL_REGISTER)
            & platform_controller_hub::reset::CTRL_GIO_MASTER_DISABLE
            != 0
        {
            return Err(StartError::BusMasteringDisabled);
        }
        for index in 0..RECEIVE_ENTRIES {
            let descriptor_offset = layout::receive_descriptor(index);
            region.write_u64(
                descriptor_offset,
                bus_address + layout::receive_buffer(index),
            );
            region.write_u64(descriptor_offset + 8, 0);
        }
        for index in 0..TRANSMIT_ENTRIES {
            let descriptor_offset = layout::transmit_descriptor(index);
            region.write_u64(descriptor_offset, 0);
            region.write_u64(descriptor_offset + 8, 0);
        }
        device.barrier();
        program_descriptor_rings(device, bus_address);
        device.set_receive_tail(u32::from(RECEIVE_ENTRIES - 1));
        device.write(
            registers::RECEIVE_CONTROL_REGISTER,
            receive_control | control_registers::RECEIVE_CONTROL_ENABLE,
        );
        device.write(
            registers::TRANSMIT_CONTROL_REGISTER,
            transmit_control | control_registers::TRANSMIT_CONTROL_ENABLE,
        );
        self.started = true;
        Ok(())
    }

    /// Take the next received frame into `out`, returning its length, or `None` when no frame was
    /// delivered by this call. A descriptor judged [`ReceiveVerdict::Drop`] is consumed and counted
    /// and the next one is tried, so one bad frame cannot stall the ring.
    ///
    /// A good frame longer than `out` is dropped, counted in [`DataPlane::dropped`] and in
    /// [`DataPlane::dropped_for_lack_of_room`], and never truncated.
    ///
    /// One call examines at most [`RECEIVE_ENTRIES`] descriptors, one lap of the ring, and returns
    /// `None` when that many were consumed without a frame to deliver. `None` therefore means
    /// either that the device has written nothing new or that this call reached its limit; a
    /// caller that wants every pending frame calls again, and [`DataPlane::receive_cursor`] names
    /// the descriptor the next call starts from. `None`, touching nothing, before a
    /// [`DataPlane::start`] has succeeded.
    pub fn receive(&mut self, out: &mut [u8]) -> Option<usize> {
        if !self.started {
            return None;
        }
        let bus_address = self.bus_address;
        let Some(Owned { region, device }) = &mut self.owned else {
            unreachable!("taken only by stop and drop, which consume the data plane")
        };
        for _ in 0..RECEIVE_ENTRIES {
            let descriptor_offset = layout::receive_descriptor(self.receive_next);
            let word = region.read_u64(descriptor_offset + 8);
            let verdict = receive_verdict(word, out.len());
            if verdict == ReceiveVerdict::NotYet {
                return None;
            }
            // The status was read before the bytes it covers, and nothing else stops a weakly
            // ordered CPU reading the buffer first.
            device.barrier();
            let got = match verdict {
                ReceiveVerdict::Frame(n) => {
                    region.read_bytes(layout::receive_buffer(self.receive_next), &mut out[..n]);
                    Some(n)
                }
                _ => {
                    self.dropped = self.dropped.wrapping_add(1);
                    // The same word with unlimited room: a frame that would have been delivered
                    // was dropped for the caller's buffer alone.
                    if matches!(receive_verdict(word, usize::MAX), ReceiveVerdict::Frame(_)) {
                        self.dropped_for_lack_of_room =
                            self.dropped_for_lack_of_room.wrapping_add(1);
                    }
                    None
                }
            };
            // Repost: the address again (a device may write back over it), the status cleared,
            // then hand the slot back by making it the tail.
            region.write_u64(
                descriptor_offset,
                bus_address + layout::receive_buffer(self.receive_next),
            );
            region.write_u64(descriptor_offset + 8, 0);
            device.barrier();
            device.set_receive_tail(u32::from(self.receive_next));
            self.receive_next = (self.receive_next + 1) % RECEIVE_ENTRIES;
            if got.is_some() {
                return got;
            }
        }
        None
    }

    /// Queue `frame` for transmission.
    ///
    /// # Errors
    ///
    /// - [`TransmitError::BadLength`] when `frame` is empty or longer than
    ///   [`MAXIMUM_FRAME_BYTES`].
    /// - [`TransmitError::Full`] when every transmit descriptor is still the device's, after
    ///   reclaiming those it has finished. Nothing is queued; the caller tries again later.
    /// - [`TransmitError::NotStarted`] before a [`DataPlane::start`] has succeeded.
    pub fn transmit(&mut self, frame: &[u8]) -> Result<(), TransmitError> {
        if !self.started {
            return Err(TransmitError::NotStarted);
        }
        if frame.is_empty() || frame.len() > MAXIMUM_FRAME_BYTES {
            return Err(TransmitError::BadLength);
        }
        self.reclaim();
        let next = (self.transmit_next + 1) % TRANSMIT_ENTRIES;
        if next == self.transmit_clean {
            return Err(TransmitError::Full);
        }
        let bus_address = self.bus_address;
        let transmit_next = self.transmit_next;
        let Owned { region, device } = self.owned_mut();
        region.write_bytes(layout::transmit_buffer(transmit_next), frame);
        let descriptor_offset = layout::transmit_descriptor(transmit_next);
        region.write_u64(
            descriptor_offset,
            bus_address + layout::transmit_buffer(transmit_next),
        );
        region.write_u64(
            descriptor_offset + 8,
            transmit_descriptor_command_word(frame.len() as u16),
        );
        device.barrier();
        self.transmit_next = next;
        self.owned_mut().device.set_transmit_tail(u32::from(next));
        Ok(())
    }

    /// Is there a free transmit descriptor right now? Reclaims first. `false` before a
    /// [`DataPlane::start`] has succeeded.
    pub fn can_transmit(&mut self) -> bool {
        if !self.started {
            return false;
        }
        self.reclaim();
        (self.transmit_next + 1) % TRANSMIT_ENTRIES != self.transmit_clean
    }

    /// Move the clean cursor past every descriptor the device has reported done. `RS` is set on
    /// every frame, so the device writes `DD` on each in order. The clean cursor never passes the
    /// next one, so a ring's worth of steps is always enough, and the bound makes that a limit
    /// the loop keeps rather than a property the cursor arithmetic has to hold.
    fn reclaim(&mut self) {
        for _ in 0..TRANSMIT_ENTRIES {
            if self.transmit_clean == self.transmit_next {
                break;
            }
            let word = self
                .owned()
                .region
                .read_u64(layout::transmit_descriptor(self.transmit_clean) + 8);
            if (word >> 32) as u8 & TRANSMIT_STATUS_DESCRIPTOR_DONE == 0 {
                break;
            }
            self.transmit_clean = (self.transmit_clean + 1) % TRANSMIT_ENTRIES;
        }
    }
}

impl<R: DirectMemoryAccessRegion, D: Tails + Hardware> Drop for DataPlane<R, D> {
    /// Stop the device's DMA, as [`DataPlane::stop`] does, before the region is released; leak the
    /// region if the device did not stop.
    fn drop(&mut self) {
        if let Some(Owned { region, mut device }) = self.owned.take()
            && !stop_direct_memory_access(&mut device)
        {
            core::mem::forget(region);
        }
    }
}
