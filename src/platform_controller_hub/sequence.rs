//! **The I219 bring-up, in FreeBSD's order.**
//!
//! A driver calls three passes in this order: [`initialize_physical_layer_device_workarounds`] at
//! attach, [`global_reset`] after its descriptor-ring flush, and [`initialize_hardware`] before the
//! rings are programmed, with [`transmit_errata`] once transmit is on. Only FreeBSD's
//! `e1000_pch_spt` branches are carried ([`super::is_platform_controller_hub_device`]), and each function names the FreeBSD
//! function it follows.
//!
//! # Departures from FreeBSD
//!
//! Besides flow control and the master or slave setting ([`setup_copper_link`]), the port leaves
//! out four steps of its source, and no pass here performs them. A driver that wants FreeBSD's
//! behavior performs them itself:
//!
//! - `e1000_init_hw_ich8lan` ends with `e1000_set_pcie_no_snoop_generic`, a read-modify-write of
//!   the PCI Express control register (`GCR`, offset `0x5B00`) that clears the no-snoop bits.
//! - `em_reset` writes zero to the wake-up filter control register (`WUFC`) after the global reset.
//! - `em_reset` writes the virtual local area network (VLAN) ethertype, `0x8100`, to `VET` after `e1000_init_hw`.
//! - `em_reset` writes the packet buffer allocation (`PBA`) before its descriptor-ring flush.
//!   [`global_reset`] writes it at its start, so after the flush that precedes it.
//!
//! The effect of each on silicon is unmeasured.

//! ```text
//! SPDX-License-Identifier: BSD-3-Clause
//!
//! Copyright (c) 2001-2020, Intel Corporation
//! All rights reserved.
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions are met:
//!
//!  1. Redistributions of source code must retain the above copyright notice,
//!     this list of conditions and the following disclaimer.
//!
//!  2. Redistributions in binary form must reproduce the above copyright
//!     notice, this list of conditions and the following disclaimer in the
//!     documentation and/or other materials provided with the distribution.
//!
//!  3. Neither the name of the Intel Corporation nor the names of its
//!     contributors may be used to endorse or promote products derived from
//!     this software without specific prior written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
//! AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
//! IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
//! ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE
//! LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
//! CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
//! SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
//! INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
//! CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
//! ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
//! POSSIBILITY OF SUCH DAMAGE.
//! ```

use super::physical_layer_device::{self, SoftwareFlag};
use super::{
    Hardware, delay_milliseconds, flush_writes, non_volatile_memory, registers, reset,
    ultra_low_power,
};
use crate::registers as mac;

/// Why the bring-up stopped. Each is a line on the bench boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A PHY access failed.
    PhysicalLayerDevice(physical_layer_device::Error),
    /// An NVM read failed, or no bank is valid (`"EEPROM not present"` in FreeBSD).
    NonVolatileMemory(non_volatile_memory::Error),
    /// The PHY did not answer after the `SMBus` force, the `LANPHYPC` power cycle and the unforce.
    PhysicalLayerDeviceInaccessible,
    /// The PHY did not answer and firmware blocks the `LANPHYPC` toggle that would have reset it.
    #[doc(alias = "lanphypc")]
    PhysicalLayerDevicePowerCycleBlocked,
    /// Firmware began blocking PHY access after the PHY reset.
    BlockedAfterPhysicalLayerDeviceReset,
    /// `CTRL.RST` did not self-clear.
    ResetTimeout,
    /// The latency the receive buffer tolerates does not encode in the latency tolerance reporting
    /// value's scale, or the buffer flush high water mark it gives is outside 0 to 31 KiB
    /// (`-E1000_ERR_CONFIG` in FreeBSD's `e1000_platform_pm_pch_lpt`).
    LatencyToleranceOutOfRange,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::PhysicalLayerDevice(error) => {
                write!(f, "physical layer device access failed: {error}")
            }
            Error::NonVolatileMemory(error) => {
                write!(f, "non-volatile memory read failed: {error}")
            }
            Error::PhysicalLayerDeviceInaccessible => {
                f.write_str("the physical layer device did not answer after the power cycle")
            }
            Error::PhysicalLayerDevicePowerCycleBlocked => f.write_str(
                "the physical layer device did not answer and firmware blocks the power cycle",
            ),
            Error::BlockedAfterPhysicalLayerDeviceReset => {
                f.write_str("firmware began blocking physical layer device access after its reset")
            }
            Error::ResetTimeout => f.write_str("the global reset did not self-clear"),
            Error::LatencyToleranceOutOfRange => {
                f.write_str("the receive buffer's latency tolerance is out of range")
            }
        }
    }
}

impl core::error::Error for Error {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Error::PhysicalLayerDevice(error) => Some(error),
            Error::NonVolatileMemory(error) => Some(error),
            _ => None,
        }
    }
}

impl From<physical_layer_device::Error> for Error {
    fn from(error: physical_layer_device::Error) -> Self {
        Error::PhysicalLayerDevice(error)
    }
}

impl From<non_volatile_memory::Error> for Error {
    fn from(error: non_volatile_memory::Error) -> Self {
        Error::NonVolatileMemory(error)
    }
}

/// Where the PHY was first seen to answer, in [`initialize_physical_layer_device_workarounds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AccessPath {
    /// At once: the interconnect was already `PCIe`.
    Directly,
    /// After forcing the MAC into System Management Bus (`SMBus`) mode.
    #[doc(alias = "smbus")]
    InSystemManagementBus,
    /// After the `LANPHYPC` power cycle.
    #[doc(alias = "lanphypc")]
    AfterPhysicalLayerDevicePowerCycle,
    /// After the power cycle and unforcing `SMBus` in the MAC.
    AfterUnforce,
}

/// What the bring-up observed that the bench boot should print. None of it changes what runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BringUpObservation {
    /// The Management Engine was asked to leave ULP; `cleared` says whether it finished in time.
    #[doc(alias = "ulp")]
    ManagementEngineUltraLowPowerExit {
        /// `FWSM.ULP_CFG_DONE` cleared before [`ultra_low_power::MANAGEMENT_ENGINE_WAIT_MILLISECONDS`].
        cleared: bool,
    },
    /// There is no Management Engine; ULP was left by PHY registers, with this outcome.
    #[doc(alias = "ulp")]
    SoftwareUltraLowPowerExit(Result<(), Error>),
    /// The PHY answered, with this identifier (revision masked off).
    PhysicalLayerDeviceReached {
        /// Where.
        at: AccessPath,
        /// `PHY_ID1:PHY_ID2`, revision nibble cleared.
        id: u32,
    },
    /// Firmware blocks PHY resets, so FreeBSD's PHY reset was skipped.
    PhysicalLayerDeviceResetBlocked,
    /// The local area network initialization done bit (`STATUS.LAN_INIT_DONE`) did not rise in
    /// 150 ms after a reset.
    #[doc(alias = "LAN_INIT_DONE")]
    LocalAreaNetworkInitializationTimeout,
    /// `STATUS.PHYRA` was not set after a PHY reset (FreeBSD: "needs delay").
    PhysicalLayerDeviceResetNotAsserted,
    /// The semaphore could not be taken before the global reset; FreeBSD resets anyway.
    #[doc(alias = "swflag")]
    SoftwareFlagBeforeReset(physical_layer_device::Error),
    /// Master requests were still pending when the reset went ahead.
    MasterRequestsPending,
    /// The NVM's extended configuration region was replayed into the local area network connected
    /// device (Intel's `LAN Connected Device`, `LCD`, the PHY beside a PCH): this many words.
    #[doc(alias = "lcd")]
    LocalAreaNetworkConnectedDeviceConfigured {
        /// (value, register) pairs written.
        pairs: u32,
    },
    /// No extended configuration to replay into the local area network connected device
    /// (`FEXTNVM.SW_CONFIG` clear, or a zero size).
    #[doc(alias = "lcd")]
    LocalAreaNetworkConnectedDeviceNotConfigured,
    /// `STRAP` names a System Management Bus (`SMBus`) frequency of zero, which FreeBSD declines to
    /// program.
    #[doc(alias = "smbus")]
    SystemManagementBusFrequencyUnsupported,
    /// The host wakeup bit could not be read after the reset, so it was left as it was.
    HostWakeupUnread(physical_layer_device::Error),
    /// The link check told the platform this latency tolerance
    /// ([`super::link::check_for_copper_link`]).
    LatencyToleranceReported {
        /// The latency tolerance reporting value's 13-bit encoding (scale in bits 12:10, value in
        /// bits 9:0), sent as both the snoop and the no-snoop latency. Zero with no link.
        encoded: u16,
        /// The optimized buffer flush/fill high water mark, in KiB of receive buffer.
        high_water_mark_kibibytes: u32,
    },
    /// The link check raised the PHY's pointer gap to `0x18` at 1000 Mbit/s, from the value in `previous`.
    PointerGapRaised {
        /// Bits 11:2 of page 776, register 20, as found.
        previous: u16,
    },
    /// A PHY access FreeBSD's link check makes without checking its result failed, at this paged
    /// offset; a failed read skips the write that would have followed.
    LinkPhysicalLayerDeviceAccessFailed {
        /// The paged offset ([`physical_layer_device::paged_offset`]).
        offset: u32,
        /// Why.
        source: physical_layer_device::Error,
    },
    /// Energy efficient ethernet could not be turned off after link up. The link is up anyway, as
    /// FreeBSD's `em` reports it.
    EnergyEfficientEthernetNotDisabled(Error),
}

// `CTRL` bits.
const CTRL_LANPHYPC_OVERRIDE: u32 = 0x0001_0000;
const CTRL_LANPHYPC_VALUE: u32 = 0x0002_0000;
const CTRL_PHYSICAL_LAYER_DEVICE_RESET: u32 = 0x8000_0000;
const CTRL_FRCSPD: u32 = 0x0000_0800;
const CTRL_FRCDPX: u32 = 0x0000_1000;
const CTRL_MEHE: u32 = 0x0008_0000;
// `CTRL_EXT` bits.
const CTRL_EXT_LPCD: u32 = 0x0000_0004;
const CTRL_EXT_FORCE_SMBUS: u32 = 0x0000_0800;
const CTRL_EXT_RO_DIS: u32 = 0x0002_0000;
const CTRL_EXT_PHYPDEN: u32 = 0x0010_0000;
// `STATUS` bits.
/// FreeBSD's `E1000_STATUS_LAN_INIT_DONE`: the local area network initialization is done.
#[doc(alias = "LAN_INIT_DONE")]
const STATUS_LOCAL_AREA_NETWORK_INITIALIZATION_DONE: u32 = 0x0000_0200;
const STATUS_PHYRA: u32 = 0x0000_0400;
// Others, each named for its FreeBSD define.
const EXTCNF_CTRL_GATE_PHYSICAL_LAYER_DEVICE_CONFIGURATION: u32 = 0x0000_0080;
const EXTCNF_CTRL_EXT_CNF_POINTER_MASK: u32 = 0x0fff_0000;
const EXTCNF_SIZE_EXT_PCI_EXPRESS_LENGTH_WORDS_MASK: u32 = 0x00ff_0000;
const FEXTNVM_SOFTWARE_CONFIGURATION_ICH8M: u32 = 1 << 27;
const FEXTNVM3_PHYSICAL_LAYER_DEVICE_CONFIGURATION_COUNTER_MASK: u32 = 0x0c00_0000;
const FEXTNVM3_PHYSICAL_LAYER_DEVICE_CONFIGURATION_COUNTER_50_MILLISECONDS: u32 = 0x0800_0000;
const FEXTNVM7_DISABLE_SMB_PERST: u32 = 0x0000_0020;
const PHYSICAL_LAYER_DEVICE_CTRL_GBE_DISABLE: u32 = 0x0000_0040;
const PHYSICAL_LAYER_DEVICE_CTRL_D0A_LPLU: u32 = 0x0000_0002;
const STRAP_SYSTEM_MANAGEMENT_BUS_ADDRESS_MASK: u32 = 0x00fe_0000;
const STRAP_SYSTEM_MANAGEMENT_BUS_ADDRESS_SHIFT: u32 = 17;
const STRAP_SMT_FREQ_MASK: u32 = 0x0000_3000;
const STRAP_SMT_FREQ_SHIFT: u32 = 12;
const TRANSMIT_CONTROL_PAD_SHORT_PACKETS: u32 = 0x0000_0008;
const TCTL_MULR: u32 = 0x1000_0000;
const RFCTL_NFSW_DIS: u32 = 0x0000_0040;
const RFCTL_NFSR_DIS: u32 = 0x0000_0080;
const PBECCSTS_ECC_ENABLE: u32 = 0x0001_0000;
const PBA_26K: u32 = 0x001a;
const TXDCTL_WTHRESH: u32 = 0x003f_0000;
const TXDCTL_PTHRESH: u32 = 0x0000_003f;
const TXDCTL_FULL_TRANSMIT_DESCRIPTOR_WRITE_BACK: u32 = 0x0101_0000;
const TXDCTL_MAXIMUM_TRANSMIT_DESCRIPTOR_PREFETCH: u32 = 0x0100_001f;
const RCTL_RDMTS_HEX: u32 = 0x0001_0000;
const TARC0_CB_MULTIQ_3_REQ: u32 = 0x3000_0000;
const TARC0_CB_MULTIQ_2_REQ: u32 = 0x2000_0000;
// PHY register bits.
const CV_SMB_CTRL_FORCE_SMBUS: u16 = 0x0001;
/// The K1 enable bit of the Power Management Control register (`HV_PM_CTRL_K1_ENABLE`, from
/// FreeBSD's `HV_PM_CTRL` in `e1000_ich8lan.h`).
#[doc(alias = "HV_PM_CTRL_K1_ENABLE")]
const POWER_MANAGEMENT_CONTROL_K1_ENABLE: u16 = 1 << 14;
const I218_ULTRA_LOW_POWER_CONFIGURATION1_START: u16 = 0x0001;
const ULTRA_LOW_POWER_CONFIGURATION1_CLEARED: u16 = 0x0004 // IND
    | 0x0010 // STICKY_ULP
    | 0x0100 // RESET_TO_SMBUS
    | 0x0040 // WOL_HOST
    | 0x0020 // INBAND_EXIT
    | 0x0400 // EN_ULP_LANPHYPC
    | 0x0800 // DIS_CLR_STICKY_ON_PERST
    | 0x1000; // DISABLE_SMB_PERST
// The chain above ORs single distinct bits, so | and ^ compose them identically; the compiler
// checks that here, so the constant's OR-to-XOR swaps are equivalent mutants.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(
    ULTRA_LOW_POWER_CONFIGURATION1_CLEARED
        == 0x0004 ^ 0x0010 ^ 0x0100 ^ 0x0040 ^ 0x0020 ^ 0x0400 ^ 0x0800 ^ 0x1000
);
const BM_WUC_HOST_WU_BIT: u16 = 1 << 4;
/// The address field of the System Management Bus Address register (`HV_SMB_ADDR_MASK`).
#[doc(alias = "HV_SMB_ADDR_MASK")]
const SYSTEM_MANAGEMENT_BUS_ADDRESS_MASK: u16 = 0x007f;
/// The packet error checking enable bit of the same register (`HV_SMB_ADDR_PEC_EN`).
#[doc(alias = "HV_SMB_ADDR_PEC_EN")]
const SYSTEM_MANAGEMENT_BUS_ADDRESS_PACKET_ERROR_CHECKING_ENABLE: u16 = 1 << 9;
/// The address valid bit of the same register (`HV_SMB_ADDR_VALID`).
#[doc(alias = "HV_SMB_ADDR_VALID")]
const SYSTEM_MANAGEMENT_BUS_ADDRESS_VALID: u16 = 1 << 7;
/// The two bus frequency bits of the same register, at the shifts below (`HV_SMB_ADDR_FREQ_MASK`).
#[doc(alias = "HV_SMB_ADDR_FREQ_MASK")]
const SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_MASK: u16 = (1
    << SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_LOW_SHIFT)
    | (1 << SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_HIGH_SHIFT);
/// The low frequency bit's position (`HV_SMB_ADDR_FREQ_LOW_SHIFT`).
#[doc(alias = "HV_SMB_ADDR_FREQ_LOW_SHIFT")]
const SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_LOW_SHIFT: u16 = 8;
/// The high frequency bit's position (`HV_SMB_ADDR_FREQ_HIGH_SHIFT`).
#[doc(alias = "HV_SMB_ADDR_FREQ_HIGH_SHIFT")]
const SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_HIGH_SHIFT: u16 = 12;
/// The gigabit disable bit of the OEM Bits register (`HV_OEM_BITS_GBE_DIS`).
#[doc(alias = "HV_OEM_BITS_GBE_DIS")]
const OEM_BITS_GIGABIT_DISABLE: u16 = 1 << 6;
/// The low power link up bit of the same register (`HV_OEM_BITS_LPLU`).
#[doc(alias = "HV_OEM_BITS_LPLU")]
const OEM_BITS_LOW_POWER_LINK_UP: u16 = 1 << 2;
/// The restart autonegotiation bit of the same register (`HV_OEM_BITS_RESTART_AN`).
#[doc(alias = "HV_OEM_BITS_RESTART_AN")]
const OEM_BITS_RESTART_AUTONEGOTIATION: u16 = 1 << 10;
const I82577_CONFIGURATION_ASSERT_CRS_ON_TRANSMIT: u16 = 1 << 15;
const I82577_CFG_ENABLE_DOWNSHIFT: u16 = 3 << 10;
const I82577_PHYSICAL_LAYER_DEVICE_CTRL2_MDIX_CONFIGURATION_MASK: u16 = 0x0600;
const I82577_PHYSICAL_LAYER_DEVICE_CTRL2_AUTO_MDI_MDIX: u16 = 0x0400;
const MII_CR_AUTO_NEG_EN: u16 = 0x1000;
const MII_CR_RESTART_AUTO_NEG: u16 = 0x0200;
const NWAY_AR_10_MEGABITS_HALF_DUPLEX_CAPABILITY: u16 = 0x0020;
const NWAY_AR_10_MEGABITS_FULL_DUPLEX_CAPABILITY: u16 = 0x0040;
const NWAY_AR_100_MEGABITS_HALF_DUPLEX_CAPABILITY: u16 = 0x0080;
const NWAY_AR_100_MEGABITS_FULL_DUPLEX_CAPABILITY: u16 = 0x0100;
const NWAY_AR_PAUSE: u16 = 0x0400;
const NWAY_AR_ASYMMETRIC_PAUSE_DIRECTION: u16 = 0x0800;
const CR_1000_MEGABITS_HALF_DUPLEX_CAPABILITY: u16 = 0x0100;
const CR_1000_MEGABITS_FULL_DUPLEX_CAPABILITY: u16 = 0x0200;
/// Both duplex bits of the 1000BASE-T control register, which [`setup_copper_link`] clears before
/// it sets the advertised one.
const CR_1000_MEGABITS_CAPABILITIES: u16 =
    CR_1000_MEGABITS_HALF_DUPLEX_CAPABILITY | CR_1000_MEGABITS_FULL_DUPLEX_CAPABILITY;
/// The four 10 and 100 Mbit/s bits of the advertisement register, FreeBSD's
/// `NWAY_AR_10T_HD_CAPS` to `NWAY_AR_100TX_FD_CAPS`, which `e1000_phy_setup_autoneg` clears before
/// it sets the advertised ones.
const NWAY_AR_SPEED_CAPABILITIES: u16 = NWAY_AR_10_MEGABITS_HALF_DUPLEX_CAPABILITY
    | NWAY_AR_10_MEGABITS_FULL_DUPLEX_CAPABILITY
    | NWAY_AR_100_MEGABITS_HALF_DUPLEX_CAPABILITY
    | NWAY_AR_100_MEGABITS_FULL_DUPLEX_CAPABILITY;

/// **Which speeds [`setup_copper_link`] advertises to the link partner**, FreeBSD's
/// `phy.autoneg_advertised`. Autonegotiation stays on at every choice, so the partner settles on
/// the one speed offered and both ends agree on duplex. Forcing a speed with autonegotiation off
/// is not offered: a partner that still negotiates then falls back to half duplex.
///
/// A single speed is offered at both duplexes, as FreeBSD's `ADVERTISE_10_HALF | ADVERTISE_10_FULL`
/// would be, and the partner picks full duplex when it can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum AdvertisedSpeeds {
    /// 10 and 100 Mbit/s at either duplex and 1000 Mbit/s full duplex, FreeBSD's
    /// `E1000_ALL_SPEED_DUPLEX` less 1000 half duplex, which the I219 does not support.
    #[default]
    All,
    /// 100 Mbit/s alone, at either duplex.
    HundredMegabitsPerSecondOnly,
    /// 10 Mbit/s alone, at either duplex.
    TenMegabitsPerSecondOnly,
}

impl AdvertisedSpeeds {
    /// The advertisement register's speed bits, and the 1000BASE-T control register's
    /// gigabit bits.
    const fn capabilities(self) -> (u16, u16) {
        match self {
            AdvertisedSpeeds::All => (
                NWAY_AR_SPEED_CAPABILITIES,
                CR_1000_MEGABITS_FULL_DUPLEX_CAPABILITY,
            ),
            AdvertisedSpeeds::HundredMegabitsPerSecondOnly => (
                NWAY_AR_100_MEGABITS_HALF_DUPLEX_CAPABILITY
                    | NWAY_AR_100_MEGABITS_FULL_DUPLEX_CAPABILITY,
                0,
            ),
            AdvertisedSpeeds::TenMegabitsPerSecondOnly => (
                NWAY_AR_10_MEGABITS_HALF_DUPLEX_CAPABILITY
                    | NWAY_AR_10_MEGABITS_FULL_DUPLEX_CAPABILITY,
                0,
            ),
        }
    }
}

fn set(hardware: &mut impl Hardware, offset: u32, bits: u32) {
    let v = hardware.read(offset);
    hardware.write(offset, v | bits);
}

fn clear(hardware: &mut impl Hardware, offset: u32, bits: u32) {
    let v = hardware.read(offset);
    hardware.write(offset, v & !bits);
}

fn has_management_engine(hardware: &mut impl Hardware) -> bool {
    ultra_low_power::has_management_engine(hardware.read(registers::FIRMWARE_SEMAPHORE_REGISTER))
}

// ---------------------------------------------------------------------------------------------
// Pass 1: at attach.
// ---------------------------------------------------------------------------------------------

/// **`e1000_init_phy_workarounds_pchlan`**, the SPT path, at attach. Returns the PHY's identifier.
///
/// It gates the hardware's automatic PHY configuration and forces the PHY out of ultra-low-power:
/// through the Management Engine if there is one, through PHY registers if not. It makes sure the
/// MAC-PHY interconnect is `PCIe` rather than `SMBus`. If the PHY does not answer, it forces `SMBus`,
/// and if the PHY still does not answer, it power-cycles the PHY with `LANPHYPC`. Then it resets
/// the PHY so it starts from a known state, unless firmware blocks PHY resets: then it skips the
/// reset, notes [`BringUpObservation::PhysicalLayerDeviceResetBlocked`] and returns the identifier.
///
/// # Errors
///
/// - [`Error::PhysicalLayerDevicePowerCycleBlocked`] when the PHY does not answer and firmware
///   blocks the power cycle that would reset it.
/// - [`Error::PhysicalLayerDeviceInaccessible`] when the PHY never answers.
/// - [`Error::BlockedAfterPhysicalLayerDeviceReset`] when firmware takes the PHY after its reset.
/// - [`Error::PhysicalLayerDevice`] when the semaphore cannot be taken.
/// - [`Error::NonVolatileMemory`] when no NVM bank is valid after the reset.
pub fn initialize_physical_layer_device_workarounds(
    hardware: &mut impl Hardware,
) -> Result<u32, Error> {
    // Gate automatic PHY configuration by hardware; this driver configures it in `global_reset`.
    set(
        hardware,
        registers::EXTENDED_CONFIGURATION_CONTROL_REGISTER,
        EXTCNF_CTRL_GATE_PHYSICAL_LAYER_DEVICE_CONFIGURATION,
    );

    // "It is not possible to be certain of the current state of ULP so forcibly disable it."
    // FreeBSD reports a failure here and carries on; so does this.
    leave_ultra_low_power(hardware);

    let f = SoftwareFlag::acquire(hardware)?;
    let mut id = 0;
    let reached = (|| {
        if is_accessible(hardware, &f, &mut id) {
            return Ok(AccessPath::Directly);
        }
        // Before toggling LANPHYPC, see whether forcing the MAC into SMBus mode is enough.
        set(
            hardware,
            mac::EXTENDED_DEVICE_CONTROL_REGISTER,
            CTRL_EXT_FORCE_SMBUS,
        );
        // "Wait 50 milliseconds for MAC to finish any retries that it might be trying to
        // perform from previous attempts to acknowledge any phy read requests."
        delay_milliseconds(hardware, 50);
        if is_accessible(hardware, &f, &mut id) {
            return Ok(AccessPath::InSystemManagementBus);
        }
        if physical_layer_device::is_reset_blocked(hardware) {
            return Err(Error::PhysicalLayerDevicePowerCycleBlocked);
        }
        toggle_lanphypc(hardware);
        if is_accessible(hardware, &f, &mut id) {
            return Ok(AccessPath::AfterPhysicalLayerDevicePowerCycle);
        }
        // Toggling LANPHYPC brings the PHY out of SMBus mode, so take the MAC out too.
        clear(
            hardware,
            mac::EXTENDED_DEVICE_CONTROL_REGISTER,
            CTRL_EXT_FORCE_SMBUS,
        );
        if is_accessible(hardware, &f, &mut id) {
            return Ok(AccessPath::AfterUnforce);
        }
        Err(Error::PhysicalLayerDeviceInaccessible)
    })();
    f.release(hardware);
    let at = reached?;
    hardware.note(BringUpObservation::PhysicalLayerDeviceReached { at, id });

    if physical_layer_device::is_reset_blocked(hardware) {
        // FreeBSD: ERROR_REPORT("Reset blocked by ME") and success.
        hardware.note(BringUpObservation::PhysicalLayerDeviceResetBlocked);
        return Ok(id);
    }
    // "Reset the PHY before any access to it. Doing so, ensures that the PHY is in a known good
    // state before we read/write PHY registers."
    physical_layer_device_reset_generic(hardware)?;
    if physical_layer_device::is_reset_blocked(hardware) {
        return Err(Error::BlockedAfterPhysicalLayerDeviceReset);
    }
    Ok(id)
}

/// **`e1000_disable_ulp_lpt_lp` with `force`.** Through the Management Engine when there is one; by PHY registers
/// when not. Reports rather than returns, as its caller does.
fn leave_ultra_low_power(hardware: &mut impl Hardware) {
    if has_management_engine(hardware) {
        let h = hardware.read(registers::HOST_TO_MANAGEMENT_ENGINE_REGISTER);
        hardware.write(
            registers::HOST_TO_MANAGEMENT_ENGINE_REGISTER,
            ultra_low_power::register_value_requesting_exit(h),
        );
        let mut cleared = false;
        for i in 0..=ultra_low_power::MANAGEMENT_ENGINE_WAIT_MILLISECONDS / 10 {
            if ultra_low_power::is_configuration_done(
                hardware.read(registers::FIRMWARE_SEMAPHORE_REGISTER),
            ) {
                cleared = true;
                break;
            }
            if i < ultra_low_power::MANAGEMENT_ENGINE_WAIT_MILLISECONDS / 10 {
                delay_milliseconds(hardware, 10);
            }
        }
        if cleared {
            let h = hardware.read(registers::HOST_TO_MANAGEMENT_ENGINE_REGISTER);
            hardware.write(
                registers::HOST_TO_MANAGEMENT_ENGINE_REGISTER,
                ultra_low_power::register_value_releasing_request(h),
            );
        }
        hardware.note(BringUpObservation::ManagementEngineUltraLowPowerExit { cleared });
        return;
    }
    let outcome = leave_ultra_low_power_by_physical_layer_device(hardware);
    hardware.note(BringUpObservation::SoftwareUltraLowPowerExit(outcome));
}

/// The software branch of `e1000_disable_ulp_lpt_lp`.
fn leave_ultra_low_power_by_physical_layer_device(
    hardware: &mut impl Hardware,
) -> Result<(), Error> {
    let f = SoftwareFlag::acquire(hardware)?;
    toggle_lanphypc(hardware);
    let done = (|| -> Result<(), physical_layer_device::Error> {
        // Unforce SMBus mode in the PHY. If the MAC is in PCIe mode the read fails, so force the
        // MAC to SMBus long enough to reach the PHY.
        let v = match physical_layer_device::read(
            hardware,
            &f,
            physical_layer_device::registers::CV_SYSTEM_MANAGEMENT_BUS_CONTROL_REGISTER,
        ) {
            Ok(v) => v,
            Err(_) => {
                set(
                    hardware,
                    mac::EXTENDED_DEVICE_CONTROL_REGISTER,
                    CTRL_EXT_FORCE_SMBUS,
                );
                delay_milliseconds(hardware, 50);
                physical_layer_device::read(
                    hardware,
                    &f,
                    physical_layer_device::registers::CV_SYSTEM_MANAGEMENT_BUS_CONTROL_REGISTER,
                )?
            }
        };
        // FreeBSD ignores the result of these writes; so does this.
        let _ = physical_layer_device::write(
            hardware,
            &f,
            physical_layer_device::registers::CV_SYSTEM_MANAGEMENT_BUS_CONTROL_REGISTER,
            v & !CV_SMB_CTRL_FORCE_SMBUS,
        );
        clear(
            hardware,
            mac::EXTENDED_DEVICE_CONTROL_REGISTER,
            CTRL_EXT_FORCE_SMBUS,
        );
        // "When ULP mode was previously entered, K1 was disabled by the hardware. Re-Enable K1
        // in the PHY when exiting ULP."
        let pm = physical_layer_device::read(
            hardware,
            &f,
            physical_layer_device::registers::POWER_MANAGEMENT_CONTROL_REGISTER,
        )?;
        let _ = physical_layer_device::write(
            hardware,
            &f,
            physical_layer_device::registers::POWER_MANAGEMENT_CONTROL_REGISTER,
            pm | POWER_MANAGEMENT_CONTROL_K1_ENABLE,
        );
        // Clear the ULP configuration, then commit it by starting auto ULP configuration.
        let u = physical_layer_device::read(
            hardware,
            &f,
            physical_layer_device::registers::I218_ULTRA_LOW_POWER_CONFIGURATION_1_REGISTER,
        )? & !ULTRA_LOW_POWER_CONFIGURATION1_CLEARED;
        let _ = physical_layer_device::write(
            hardware,
            &f,
            physical_layer_device::registers::I218_ULTRA_LOW_POWER_CONFIGURATION_1_REGISTER,
            u,
        );
        let _ = physical_layer_device::write(
            hardware,
            &f,
            physical_layer_device::registers::I218_ULTRA_LOW_POWER_CONFIGURATION_1_REGISTER,
            u | I218_ULTRA_LOW_POWER_CONFIGURATION1_START,
        );
        clear(
            hardware,
            registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_7_REGISTER,
            FEXTNVM7_DISABLE_SMB_PERST,
        );
        Ok(())
    })();
    f.release(hardware);
    // With `force`, FreeBSD resets the PHY whatever happened above, and waits 50 ms.
    let reset = physical_layer_device_reset_ich8lan(hardware);
    delay_milliseconds(hardware, 50);
    done?;
    reset
}

// The high identifier word sits at bit 16 and the low one is a u16, so | and ^ compose the word
// identically; the compiler checks that here, so the function's
// OR-to-XOR swap is an equivalent mutant.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(((u16::MAX as u32) << 16) & (u16::MAX as u32) == 0);

/// **`e1000_phy_is_accessible_pchlan`**, for parts at Lynx Point and later. Two tries at the
/// identifier; on success, and only without a Management Engine, unforce `SMBus` in the PHY and the MAC.
///
/// FreeBSD's quirk is kept: an identifier that reads as `0xffff` without an `MDIC` error counts as
/// accessible on a first probe (its `ret_val` is zero), so does this.
pub(super) fn is_accessible(
    hardware: &mut impl Hardware,
    flag: &SoftwareFlag,
    id: &mut u32,
) -> bool {
    let mut seen = 0u32;
    let mut last = Ok(0);
    for _ in 0..2 {
        last = physical_layer_device::read(
            hardware,
            flag,
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_IDENTIFIER_WORD_1_REGISTER,
        );
        let Ok(high) = last else { continue };
        if high == 0xffff {
            continue;
        }
        last = physical_layer_device::read(
            hardware,
            flag,
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_IDENTIFIER_WORD_2_REGISTER,
        );
        let Ok(low) = last else { continue };
        if low == 0xffff {
            continue;
        }
        seen = (u32::from(high) << 16 | u32::from(low))
            & physical_layer_device::PHYSICAL_LAYER_DEVICE_REVISION_MASK;
        break;
    }
    let known = *id != 0;
    let ok = if known {
        *id == seen || last.is_ok()
    } else if seen != 0 {
        *id = seen;
        true
    } else {
        last.is_ok()
    };
    if ok && !has_management_engine(hardware) {
        if let Ok(v) = physical_layer_device::read(
            hardware,
            flag,
            physical_layer_device::registers::CV_SYSTEM_MANAGEMENT_BUS_CONTROL_REGISTER,
        ) {
            let _ = physical_layer_device::write(
                hardware,
                flag,
                physical_layer_device::registers::CV_SYSTEM_MANAGEMENT_BUS_CONTROL_REGISTER,
                v & !CV_SMB_CTRL_FORCE_SMBUS,
            );
        }
        clear(
            hardware,
            mac::EXTENDED_DEVICE_CONTROL_REGISTER,
            CTRL_EXT_FORCE_SMBUS,
        );
    }
    ok
}

// The 50 ms value sits inside the counter field the word before it just masked out, so | and ^
// compose the word identically; the compiler checks that here, so the function's OR-to-XOR swap
// is an equivalent mutant (the read join's swap is killed by
// the_lanphypc_toggle_moves_only_its_own_bits_and_waits_for_lpcd and stays mutated).
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(
    FEXTNVM3_PHYSICAL_LAYER_DEVICE_CONFIGURATION_COUNTER_50_MILLISECONDS
        & !FEXTNVM3_PHYSICAL_LAYER_DEVICE_CONFIGURATION_COUNTER_MASK
        == 0
);

/// **`e1000_toggle_lanphypc_pch_lpt`**: fully power-cycle the PHY by driving the `LANPHYPC` pin
/// low for a millisecond, then wait for the hardware's "`LCD` power cycle done".
fn toggle_lanphypc(hardware: &mut impl Hardware) {
    let n3 = hardware.read(registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_3_REGISTER);
    hardware.write(
        registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_3_REGISTER,
        (n3 & !FEXTNVM3_PHYSICAL_LAYER_DEVICE_CONFIGURATION_COUNTER_MASK)
            | FEXTNVM3_PHYSICAL_LAYER_DEVICE_CONFIGURATION_COUNTER_50_MILLISECONDS,
    );
    let device_control = (hardware.read(mac::DEVICE_CONTROL_REGISTER) | CTRL_LANPHYPC_OVERRIDE)
        & !CTRL_LANPHYPC_VALUE;
    hardware.write(mac::DEVICE_CONTROL_REGISTER, device_control);
    flush_writes(hardware);
    delay_milliseconds(hardware, 1);
    hardware.write(
        mac::DEVICE_CONTROL_REGISTER,
        device_control & !CTRL_LANPHYPC_OVERRIDE,
    );
    flush_writes(hardware);
    // FreeBSD: up to 21 polls of 5 ms for CTRL_EXT.LPCD, then 30 ms whatever it said.
    for _ in 0..=20 {
        delay_milliseconds(hardware, 5);
        if hardware.read(mac::EXTENDED_DEVICE_CONTROL_REGISTER) & CTRL_EXT_LPCD != 0 {
            break;
        }
    }
    delay_milliseconds(hardware, 30);
}

/// **`e1000_phy_hw_reset_generic`**: pulse `CTRL.PHY_RST` under the semaphore, then wait for the
/// configuration to finish.
fn physical_layer_device_reset_generic(hardware: &mut impl Hardware) -> Result<(), Error> {
    if physical_layer_device::is_reset_blocked(hardware) {
        return Ok(());
    }
    let f = SoftwareFlag::acquire(hardware)?;
    let device_control = hardware.read(mac::DEVICE_CONTROL_REGISTER);
    // CTRL.PHY_RST is clear on every entry: each pulse writes CTRL back without it and a global
    // reset returns CTRL to its defaults. On that caller claim `device_control | CTRL_PHYSICAL_LAYER_DEVICE_RESET` and
    // `device_control ^ CTRL_PHYSICAL_LAYER_DEVICE_RESET` agree; the triage row records it as a caller equivalence.
    hardware.write(
        mac::DEVICE_CONTROL_REGISTER,
        device_control | CTRL_PHYSICAL_LAYER_DEVICE_RESET,
    );
    flush_writes(hardware);
    // `phy->reset_delay_us`, 100 for every PCH part.
    hardware.delay_microseconds(100);
    hardware.write(mac::DEVICE_CONTROL_REGISTER, device_control);
    flush_writes(hardware);
    hardware.delay_microseconds(150);
    f.release(hardware);
    configuration_done(hardware)
}

/// **`e1000_phy_hw_reset_ich8lan`**: the generic reset and then the post-reset configuration (the
/// 82579 gating it begins with is not this class's).
fn physical_layer_device_reset_ich8lan(hardware: &mut impl Hardware) -> Result<(), Error> {
    physical_layer_device_reset_generic(hardware)?;
    post_physical_layer_device_reset(hardware)
}

/// **`e1000_get_cfg_done_ich8lan`**: 10 ms, then `LAN_INIT_DONE`, then clear `PHYRA`, then check
/// that an NVM bank is valid.
fn configuration_done(hardware: &mut impl Hardware) -> Result<(), Error> {
    delay_milliseconds(hardware, 10);
    // `e1000_lan_init_done_ich8lan`: up to 1500 polls of 100 µs.
    let mut done = false;
    for _ in 0..1500 {
        let s = hardware.read(mac::DEVICE_STATUS_REGISTER);
        hardware.delay_microseconds(100);
        if s & STATUS_LOCAL_AREA_NETWORK_INITIALIZATION_DONE != 0 {
            done = true;
            break;
        }
    }
    if !done {
        hardware.note(BringUpObservation::LocalAreaNetworkInitializationTimeout);
    }
    clear(
        hardware,
        mac::DEVICE_STATUS_REGISTER,
        STATUS_LOCAL_AREA_NETWORK_INITIALIZATION_DONE,
    );
    let s = hardware.read(mac::DEVICE_STATUS_REGISTER);
    if s & STATUS_PHYRA != 0 {
        hardware.write(mac::DEVICE_STATUS_REGISTER, s & !STATUS_PHYRA);
    } else {
        hardware.note(BringUpObservation::PhysicalLayerDeviceResetNotAsserted);
    }
    let g = non_volatile_memory::Geometry::read_from_hardware(hardware);
    non_volatile_memory::valid_bank(hardware, g)?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Pass 2: the global reset.
// ---------------------------------------------------------------------------------------------

/// **`e1000_reset_hw_ich8lan`** for the SPT class, preceded by `em_reset`'s packet-buffer
/// allocation and followed by nothing the kernel half does not already do for the 82574L.
///
/// The MAC and PHY reset together, unless firmware blocks PHY resets, in which case the MAC resets
/// alone. After a PHY reset the PHY is configured from the NVM: `configuration_done` waits for it and
/// checks a bank is valid, and `post_physical_layer_device_reset` replays the NVM's configuration
/// and the OEM bits.
///
/// One addition: FreeBSD does not wait for `CTRL.RST` to self-clear (its configuration-done wait
/// covers it); this waits up to `reset_wait_milliseconds` first, so a reset that never completes is reported
/// as that rather than as a PHY timeout.
///
/// # Errors
///
/// - [`Error::ResetTimeout`] when `CTRL.RST` does not self-clear within `reset_wait_milliseconds`.
/// - After a PHY reset: [`Error::NonVolatileMemory`] when no NVM bank is valid or an NVM read for
///   the PHY's configuration fails, and [`Error::PhysicalLayerDevice`] when the semaphore cannot be
///   taken or a PHY access in that configuration fails.
///
/// A semaphore that cannot be taken before the reset is not an error: the reset clears it, and the
/// refusal is noted as [`BringUpObservation::SoftwareFlagBeforeReset`].
pub fn global_reset(
    hardware: &mut impl Hardware,
    reset_wait_milliseconds: u64,
) -> Result<(), Error> {
    hardware.write(registers::PACKET_BUFFER_ALLOCATION_REGISTER, PBA_26K);

    // `e1000_disable_pcie_master_generic`: stop new bus-master requests, wait for pending ones.
    set(
        hardware,
        mac::DEVICE_CONTROL_REGISTER,
        reset::CTRL_GIO_MASTER_DISABLE,
    );
    let mut idle = false;
    for _ in 0..reset::MASTER_WAIT_MICROSECONDS / 100 {
        if hardware.read(mac::DEVICE_STATUS_REGISTER) & reset::STATUS_GIO_MASTER_ENABLE == 0 {
            idle = true;
            break;
        }
        hardware.delay_microseconds(100);
    }
    if !idle {
        hardware.note(BringUpObservation::MasterRequestsPending);
    }

    hardware.write(mac::INTERRUPT_CLEAR_MASK_REGISTER, u32::MAX);
    hardware.write(mac::RECEIVE_CONTROL_REGISTER, 0);
    hardware.write(
        mac::TRANSMIT_CONTROL_REGISTER,
        TRANSMIT_CONTROL_PAD_SHORT_PACKETS,
    );
    flush_writes(hardware);
    delay_milliseconds(hardware, 10);

    // "Full-chip reset requires MAC and PHY reset at the same time to make sure the interface
    // between MAC and the external PHY is reset."
    let mut device_control = hardware.read(mac::DEVICE_CONTROL_REGISTER);
    let with_physical_layer_device = !physical_layer_device::is_reset_blocked(hardware);
    if with_physical_layer_device {
        device_control |= CTRL_PHYSICAL_LAYER_DEVICE_RESET;
    }
    match SoftwareFlag::acquire(hardware) {
        Ok(f) => f.lost_to_reset(),
        Err(e) => hardware.note(BringUpObservation::SoftwareFlagBeforeReset(e)),
    }
    // "Configuration space access creates the needed delay." Written to the read-only STRAP so
    // the read happens before the reset, and again before any MAC access after it.
    let v = hardware.pci_vendor_id();
    hardware.write(registers::STRAP_REGISTER, u32::from(v));
    hardware.write(
        mac::DEVICE_CONTROL_REGISTER,
        device_control | crate::DEVICE_CONTROL_GLOBAL_RESET,
    );
    // "cannot issue a flush here because it hangs the hardware"
    delay_milliseconds(hardware, 20);
    let v = hardware.pci_vendor_id();
    hardware.write(registers::STRAP_REGISTER, u32::from(v));

    let mut cleared = false;
    for _ in 0..reset_wait_milliseconds {
        if hardware.read(mac::DEVICE_CONTROL_REGISTER) & crate::DEVICE_CONTROL_GLOBAL_RESET == 0 {
            cleared = true;
            break;
        }
        delay_milliseconds(hardware, 1);
    }
    if !cleared {
        return Err(Error::ResetTimeout);
    }

    if with_physical_layer_device {
        configuration_done(hardware)?;
        post_physical_layer_device_reset(hardware)?;
    }
    hardware.write(mac::INTERRUPT_CLEAR_MASK_REGISTER, u32::MAX);
    let _ = hardware.read(mac::INTERRUPT_CAUSE_READ_REGISTER);
    set(
        hardware,
        registers::ANALOG_FRONT_END_BAND_GAP_TRANSMIT_REFERENCE_DATA_REGISTER,
        reset::KABGTXD_BGSQLBIAS,
    );
    Ok(())
}

/// **`e1000_post_phy_reset_ich8lan`**, SPT: clear the host wakeup bit, replay the NVM's PHY
/// configuration, and apply the OEM bits.
fn post_physical_layer_device_reset(hardware: &mut impl Hardware) -> Result<(), Error> {
    if physical_layer_device::is_reset_blocked(hardware) {
        return Ok(());
    }
    // "Allow time for h/w to get to quiescent state after reset"
    delay_milliseconds(hardware, 10);
    {
        let f = SoftwareFlag::acquire(hardware)?;
        match physical_layer_device::read(
            hardware,
            &f,
            physical_layer_device::registers::BM_PORT_GENERAL_CONFIGURATION_REGISTER,
        ) {
            Ok(v) => {
                let _ = physical_layer_device::write(
                    hardware,
                    &f,
                    physical_layer_device::registers::BM_PORT_GENERAL_CONFIGURATION_REGISTER,
                    v & !BM_WUC_HOST_WU_BIT,
                );
            }
            Err(e) => hardware.note(BringUpObservation::HostWakeupUnread(e)),
        }
        f.release(hardware);
    }
    local_area_network_connected_device_configuration(hardware)?;
    oem_bits(hardware)
}

/// **`e1000_sw_lcd_config_ich8lan`**, the local area network connected device (Intel's
/// `LAN Connected Device`, `LCD`) configuration: when the NVM says software configures the PHY ("an issue
/// where the NVM configuration is not properly autoloaded after power transitions"), write the
/// `SMBus` address and LED configuration, then replay the extended configuration region's
/// (value, register) pairs into the PHY.
#[doc(alias = "lcd")]
fn local_area_network_connected_device_configuration(
    hardware: &mut impl Hardware,
) -> Result<(), Error> {
    let f = SoftwareFlag::acquire(hardware)?;
    let out = (|| {
        if hardware.read(registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_REGISTER)
            & FEXTNVM_SOFTWARE_CONFIGURATION_ICH8M
            == 0
        {
            return Ok(None);
        }
        let extended_control = hardware.read(registers::EXTENDED_CONFIGURATION_CONTROL_REGISTER);
        let size = (hardware.read(registers::EXTENDED_CONFIGURATION_SIZE_WORDS_REGISTER)
            & EXTCNF_SIZE_EXT_PCI_EXPRESS_LENGTH_WORDS_MASK)
            >> 16;
        if size == 0 {
            return Ok(None);
        }
        let base = (extended_control & EXTCNF_CTRL_EXT_CNF_POINTER_MASK) >> 16;
        // Past the 82578 generation the hardware leaves these to software.
        write_system_management_bus_address(hardware, &f)?;
        let led = hardware.read(registers::LED_CONTROL_REGISTER) as u16;
        physical_layer_device::write(
            hardware,
            &f,
            physical_layer_device::registers::LED_CONFIGURATION_REGISTER,
            led,
        )?;
        let g = non_volatile_memory::Geometry::read_from_hardware(hardware);
        let word = base << 1;
        let mut page: u32 = 0;
        for i in 0..size {
            let value = non_volatile_memory::read_word(hardware, g, word + i * 2)?;
            let at = u32::from(non_volatile_memory::read_word(
                hardware,
                g,
                word + i * 2 + 1,
            )?);
            if at == physical_layer_device::IGP01E1000_PHYSICAL_LAYER_DEVICE_PAGE_SELECT {
                // Save the page for the writes that follow; it is already `page << 5`.
                page = u32::from(value);
                continue;
            }
            physical_layer_device::write(
                hardware,
                &f,
                (at & physical_layer_device::MAXIMUM_PHYSICAL_LAYER_DEVICE_REGISTER_NUMBER) | page,
                value,
            )?;
        }
        Ok(Some(size))
    })();
    f.release(hardware);
    match out {
        Ok(Some(pairs)) => {
            hardware.note(BringUpObservation::LocalAreaNetworkConnectedDeviceConfigured { pairs });
        }
        Ok(None) => hardware.note(BringUpObservation::LocalAreaNetworkConnectedDeviceNotConfigured),
        Err(e) => return Err(e),
    }
    Ok(())
}

// The strap field the address comes from fits the SMB address field, and the two flags share no
// bit with it or each other, so in the OR chain every swapped XOR meets two operands that share
// no bit; the compiler checks that here, so the function's
// OR-to-XOR swaps are equivalent mutants.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(
    (STRAP_SYSTEM_MANAGEMENT_BUS_ADDRESS_MASK >> STRAP_SYSTEM_MANAGEMENT_BUS_ADDRESS_SHIFT)
        & !(SYSTEM_MANAGEMENT_BUS_ADDRESS_MASK as u32)
        == 0
        && SYSTEM_MANAGEMENT_BUS_ADDRESS_PACKET_ERROR_CHECKING_ENABLE
            & SYSTEM_MANAGEMENT_BUS_ADDRESS_VALID
            == 0
);

// The frequency mask is bits 8 and 12 and no other, so the compiler checks that here and the
// mask's shift and OR swaps cannot compile.
#[allow(clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_MASK == 0x1100);

/// **`e1000_write_smbus_addr`**: the PHY's System Management Bus (`SMBus`) address, for the
/// I217-family PHY every I219 carries.
#[doc(alias = "smbus")]
fn write_system_management_bus_address(
    hardware: &mut impl Hardware,
    flag: &SoftwareFlag,
) -> Result<(), Error> {
    let strap = hardware.read(registers::STRAP_REGISTER);
    let freq = ((strap & STRAP_SMT_FREQ_MASK) >> STRAP_SMT_FREQ_SHIFT) as u16;
    let system_management_bus_address = ((strap & STRAP_SYSTEM_MANAGEMENT_BUS_ADDRESS_MASK)
        >> STRAP_SYSTEM_MANAGEMENT_BUS_ADDRESS_SHIFT)
        as u16;
    let mut v = physical_layer_device::read(
        hardware,
        flag,
        physical_layer_device::registers::SYSTEM_MANAGEMENT_BUS_ADDRESS_REGISTER,
    )?;
    v = (v & !SYSTEM_MANAGEMENT_BUS_ADDRESS_MASK)
        | system_management_bus_address
        | SYSTEM_MANAGEMENT_BUS_ADDRESS_PACKET_ERROR_CHECKING_ENABLE
        | SYSTEM_MANAGEMENT_BUS_ADDRESS_VALID;
    if freq != 0 {
        let fq = freq - 1;
        v &= !SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_MASK;
        v |= (fq & 1) << SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_LOW_SHIFT;
        v |= (fq & 2) << (SYSTEM_MANAGEMENT_BUS_ADDRESS_FREQUENCY_HIGH_SHIFT - 1);
    } else {
        hardware.note(BringUpObservation::SystemManagementBusFrequencyUnsupported);
    }
    physical_layer_device::write(
        hardware,
        flag,
        physical_layer_device::registers::SYSTEM_MANAGEMENT_BUS_ADDRESS_REGISTER,
        v,
    )?;
    Ok(())
}

// The two OEM bits share no bit, so the mask's | and ^ compose it identically; the compiler
// checks that here, so the function's OR-to-XOR swap is an equivalent mutant.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(OEM_BITS_GIGABIT_DISABLE & OEM_BITS_LOW_POWER_LINK_UP == 0);

/// **`e1000_oem_bits_config_ich8lan`** for D0: carry the MAC's gigabit-disable and `LPLU` settings
/// into the PHY's OEM bits and restart autonegotiation to apply them.
fn oem_bits(hardware: &mut impl Hardware) -> Result<(), Error> {
    let f = SoftwareFlag::acquire(hardware)?;
    let out = (|| {
        if hardware.read(registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_REGISTER)
            & FEXTNVM_SOFTWARE_CONFIGURATION_ICH8M
            == 0
        {
            return Ok(());
        }
        let pc = hardware.read(registers::PHYSICAL_LAYER_DEVICE_CONTROL_REGISTER);
        let mut v = physical_layer_device::read(
            hardware,
            &f,
            physical_layer_device::registers::OEM_BITS_REGISTER,
        )? & !(OEM_BITS_GIGABIT_DISABLE | OEM_BITS_LOW_POWER_LINK_UP);
        if pc & PHYSICAL_LAYER_DEVICE_CTRL_GBE_DISABLE != 0 {
            v |= OEM_BITS_GIGABIT_DISABLE;
        }
        if pc & PHYSICAL_LAYER_DEVICE_CTRL_D0A_LPLU != 0 {
            v |= OEM_BITS_LOW_POWER_LINK_UP;
        }
        if !physical_layer_device::is_reset_blocked(hardware) {
            v |= OEM_BITS_RESTART_AUTONEGOTIATION;
        }
        physical_layer_device::write(
            hardware,
            &f,
            physical_layer_device::registers::OEM_BITS_REGISTER,
            v,
        )
    })();
    f.release(hardware);
    Ok(out?)
}

// ---------------------------------------------------------------------------------------------
// Pass 3: hardware bits and the copper link.
// ---------------------------------------------------------------------------------------------

// Every OR in initialize_hardware joins operands that share no bit, and FULL_TX_DESC_WB sets
// nothing outside the WTHRESH field it follows except bit 24, which the next line's prefetch
// constant sets again, so each OR-to-XOR swap composes identical words; the compiler checks that
// here, so the function's OR-to-XOR swaps are equivalent mutants (the
// TARC1 read join and the prefetch join are killed by
// initialize_hardware_writes_freebsds_values_over_bits_already_set and stay mutated).
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(
    (1 << 22) & CTRL_EXT_PHYPDEN == 0
        && (1 << 23) & (1 << 24) == 0
        && (1 << 23) & (1 << 26) == 0
        && (1 << 23) & (1 << 27) == 0
        && (1 << 24) & (1 << 26) == 0
        && (1 << 24) & (1 << 27) == 0
        && (1 << 26) & (1 << 27) == 0
        && (1 << 26) & (1 << 30) == 0
        && RFCTL_NFSW_DIS & RFCTL_NFSR_DIS == 0
        && TXDCTL_FULL_TRANSMIT_DESCRIPTOR_WRITE_BACK & !TXDCTL_WTHRESH
            == TXDCTL_MAXIMUM_TRANSMIT_DESCRIPTOR_PREFETCH & !TXDCTL_PTHRESH
);

/// **`e1000_init_hw_ich8lan`**, the parts that are not already the kernel half's (it programs the
/// receive address and clears the multicast table itself): `e1000_initialize_hw_bits_ich8lan`, the
/// link setup (advertising `advertised`; a driver passes [`AdvertisedSpeeds::All`]), the transmit
/// write-back policy and relaxed-ordering disable. Statistics are not cleared; nothing reads them.
///
/// # Errors
///
/// Those of [`setup_copper_link`], which runs only when firmware does not block PHY resets.
///
/// # Examples
///
/// The bring-up order for an I219, as `docs/bring-up.md` lists it. The 82574L steps between the
/// passes (the interrupt mask, the receive and transmit controls) are the caller's and are marked
/// where they go. The ring registers are the data plane's: [`crate::DataPlane::start`] writes them.
///
/// ```no_run
/// use e1000e_ethernet::platform_controller_hub::flush::{self, FlushSupport};
/// use e1000e_ethernet::platform_controller_hub::sequence::{self, Error};
/// use e1000e_ethernet::{DirectMemoryAccessRegion, Hardware};
///
/// /// `region`: the DMA region an earlier data plane programmed, before a new `DataPlane` owns it.
/// fn bring_up(
///     hardware: &mut impl Hardware,
///     rings: &mut impl FlushSupport,
///     region: &mut impl DirectMemoryAccessRegion,
/// ) -> Result<u32, Error> {
///     // At attach: reach the PHY, and learn which one it is.
///     let identifier = sequence::initialize_physical_layer_device_workarounds(hardware)?;
///     // Before any reset: empty the rings if the device asks, or the reset may hang it.
///     let _ = flush::empty_descriptor_rings(hardware, rings, region);
///     sequence::global_reset(hardware, 1000)?;
///     // Here: mask interrupts, tell firmware a driver has the device, read the station address
///     // and clear the multicast table.
///     sequence::initialize_hardware(hardware, sequence::AdvertisedSpeeds::All)?;
///     // Here: the receive and transmit controls, still disabled. Then `DataPlane::new` and
///     // `start`, which programs the rings and enables both; `is_link_up` waits after this.
///     sequence::transmit_errata(hardware);
///     Ok(identifier)
/// }
/// ```
pub fn initialize_hardware(
    hardware: &mut impl Hardware,
    advertised: AdvertisedSpeeds,
) -> Result<(), Error> {
    // `e1000_initialize_hw_bits_ich8lan`. Bit 22 of CTRL_EXT, TXDCTL and the TARC bits are
    // unnamed in FreeBSD too; they are Intel's.
    set(
        hardware,
        mac::EXTENDED_DEVICE_CONTROL_REGISTER,
        1 << 22 | CTRL_EXT_PHYPDEN,
    );
    set(
        hardware,
        registers::TRANSMIT_DESCRIPTOR_CONTROL_0_REGISTER,
        1 << 22,
    );
    set(
        hardware,
        registers::TRANSMIT_DESCRIPTOR_CONTROL_1_REGISTER,
        1 << 22,
    );
    set(
        hardware,
        registers::TRANSMIT_ARBITRATION_COUNT_0_REGISTER,
        1 << 23 | 1 << 24 | 1 << 26 | 1 << 27,
    );
    let mut t1 = hardware.read(registers::TRANSMIT_ARBITRATION_COUNT_1_REGISTER);
    if hardware.read(mac::TRANSMIT_CONTROL_REGISTER) & TCTL_MULR != 0 {
        t1 &= !(1 << 28);
    } else {
        t1 |= 1 << 28;
    }
    hardware.write(
        registers::TRANSMIT_ARBITRATION_COUNT_1_REGISTER,
        t1 | 1 << 24 | 1 << 26 | 1 << 30,
    );
    // "work-around descriptor data corruption issue during nfs v2 udp traffic"
    set(
        hardware,
        mac::RECEIVE_FILTER_CONTROL_REGISTER,
        RFCTL_NFSW_DIS | RFCTL_NFSR_DIS,
    );
    // "Enable ECC on Lynxpoint"
    set(
        hardware,
        registers::PACKET_BUFFER_ERROR_CORRECTING_CODE_STATUS_REGISTER,
        PBECCSTS_ECC_ENABLE,
    );
    set(hardware, mac::DEVICE_CONTROL_REGISTER, CTRL_MEHE);

    // `e1000_setup_link_ich8lan`: the copper link, unless firmware blocks the PHY.
    if !physical_layer_device::is_reset_blocked(hardware) {
        setup_copper_link(hardware, advertised)?;
    }

    for q in [
        registers::TRANSMIT_DESCRIPTOR_CONTROL_0_REGISTER,
        registers::TRANSMIT_DESCRIPTOR_CONTROL_1_REGISTER,
    ] {
        let t = hardware.read(q);
        let t = (t & !TXDCTL_WTHRESH) | TXDCTL_FULL_TRANSMIT_DESCRIPTOR_WRITE_BACK;
        hardware.write(
            q,
            (t & !TXDCTL_PTHRESH) | TXDCTL_MAXIMUM_TRANSMIT_DESCRIPTOR_PREFETCH,
        );
    }
    set(
        hardware,
        mac::EXTENDED_DEVICE_CONTROL_REGISTER,
        CTRL_EXT_RO_DIS,
    );
    Ok(())
}

// Every OR in setup_copper_link and AdvertisedSpeeds::capabilities that joins two constants joins
// two that share no bit, and AUTO_MDI_MDIX, like each choice's capability bits, lands inside the
// field its word just masked out, so each such OR-to-XOR swap composes identical words; the
// compiler checks that here, so those OR-to-XOR swaps are equivalent mutants. The joins on a
// register's own unmasked value (SLU into CTRL, the 82577 configuration bits) are killed by
// initialize_hardware_writes_freebsds_values_over_bits_already_set and stay mutated.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(
    CTRL_FRCSPD & CTRL_FRCDPX == 0
        && I82577_CONFIGURATION_ASSERT_CRS_ON_TRANSMIT & I82577_CFG_ENABLE_DOWNSHIFT == 0
        && I82577_PHYSICAL_LAYER_DEVICE_CTRL2_AUTO_MDI_MDIX
            & !I82577_PHYSICAL_LAYER_DEVICE_CTRL2_MDIX_CONFIGURATION_MASK
            == 0
        && NWAY_AR_ASYMMETRIC_PAUSE_DIRECTION & NWAY_AR_PAUSE == 0
        && NWAY_AR_10_MEGABITS_HALF_DUPLEX_CAPABILITY & NWAY_AR_10_MEGABITS_FULL_DUPLEX_CAPABILITY
            == 0
        && NWAY_AR_10_MEGABITS_HALF_DUPLEX_CAPABILITY & NWAY_AR_100_MEGABITS_HALF_DUPLEX_CAPABILITY
            == 0
        && NWAY_AR_10_MEGABITS_HALF_DUPLEX_CAPABILITY & NWAY_AR_100_MEGABITS_FULL_DUPLEX_CAPABILITY
            == 0
        && NWAY_AR_10_MEGABITS_FULL_DUPLEX_CAPABILITY & NWAY_AR_100_MEGABITS_HALF_DUPLEX_CAPABILITY
            == 0
        && NWAY_AR_10_MEGABITS_FULL_DUPLEX_CAPABILITY & NWAY_AR_100_MEGABITS_FULL_DUPLEX_CAPABILITY
            == 0
        && NWAY_AR_100_MEGABITS_HALF_DUPLEX_CAPABILITY
            & NWAY_AR_100_MEGABITS_FULL_DUPLEX_CAPABILITY
            == 0
        && MII_CR_AUTO_NEG_EN & MII_CR_RESTART_AUTO_NEG == 0
        && CR_1000_MEGABITS_HALF_DUPLEX_CAPABILITY & CR_1000_MEGABITS_FULL_DUPLEX_CAPABILITY == 0
        && (NWAY_AR_ASYMMETRIC_PAUSE_DIRECTION | NWAY_AR_PAUSE) & NWAY_AR_SPEED_CAPABILITIES == 0
        && AdvertisedSpeeds::All.capabilities().0 & !NWAY_AR_SPEED_CAPABILITIES == 0
        && AdvertisedSpeeds::All.capabilities().1 & !CR_1000_MEGABITS_CAPABILITIES == 0
        && AdvertisedSpeeds::HundredMegabitsPerSecondOnly
            .capabilities()
            .0
            & !NWAY_AR_SPEED_CAPABILITIES
            == 0
        && AdvertisedSpeeds::HundredMegabitsPerSecondOnly
            .capabilities()
            .1
            & !CR_1000_MEGABITS_CAPABILITIES
            == 0
        && AdvertisedSpeeds::TenMegabitsPerSecondOnly.capabilities().0
            & !NWAY_AR_SPEED_CAPABILITIES
            == 0
        && AdvertisedSpeeds::TenMegabitsPerSecondOnly.capabilities().1
            & !CR_1000_MEGABITS_CAPABILITIES
            == 0
);

/// **`e1000_setup_copper_link_pch_lpt`**: set link up with speed and duplex unforced, configure the
/// 82577-family PHY (`e1000_copper_link_setup_82577`: carrier sense on transmit, downshift, auto
/// MDI/MDI-X), advertise the speeds `advertised` names and no others, and restart autonegotiation
/// (`e1000_copper_link_autoneg`, `e1000_phy_setup_autoneg`).
///
/// Two departures. The pause bits are advertised clear, because this driver programs no flow
/// control watermarks (the module's `BUGS`); FreeBSD advertises full flow control. And
/// `e1000_set_master_slave_mode` is left out: FreeBSD's `em` runs it with `e1000_ms_hw_default`,
/// which writes `PHY_1000T_CTRL` back unchanged. FreeBSD's short wait for link afterwards is the
/// kernel half's own `STATUS.LU` wait.
///
/// # Errors
///
/// [`Error::PhysicalLayerDevice`] when the semaphore cannot be taken
/// ([`SoftwareFlag::acquire`]) or a PHY access fails ([`physical_layer_device::update`]). The
/// semaphore, once taken, is released either way.
pub fn setup_copper_link(
    hardware: &mut impl Hardware,
    advertised: AdvertisedSpeeds,
) -> Result<(), Error> {
    let (speeds, gigabit) = advertised.capabilities();
    let c = (hardware.read(mac::DEVICE_CONTROL_REGISTER) | crate::DEVICE_CONTROL_SET_LINK_UP)
        & !(CTRL_FRCSPD | CTRL_FRCDPX);
    hardware.write(mac::DEVICE_CONTROL_REGISTER, c);
    let f = SoftwareFlag::acquire(hardware)?;
    let out = (|| {
        physical_layer_device::update(
            hardware,
            &f,
            physical_layer_device::registers::I82577_CONFIGURATION_REGISTER,
            |v| v | I82577_CONFIGURATION_ASSERT_CRS_ON_TRANSMIT | I82577_CFG_ENABLE_DOWNSHIFT,
        )?;
        physical_layer_device::update(
            hardware,
            &f,
            physical_layer_device::registers::I82577_PHYSICAL_LAYER_DEVICE_CONTROL_2_REGISTER,
            |v| {
                (v & !I82577_PHYSICAL_LAYER_DEVICE_CTRL2_MDIX_CONFIGURATION_MASK)
                    | I82577_PHYSICAL_LAYER_DEVICE_CTRL2_AUTO_MDI_MDIX
            },
        )?;
        physical_layer_device::update(
            hardware,
            &f,
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_AUTONEGOTIATION_ADVERTISEMENT_REGISTER,
            |v| {
                (v & !(NWAY_AR_ASYMMETRIC_PAUSE_DIRECTION
                    | NWAY_AR_PAUSE
                    | NWAY_AR_SPEED_CAPABILITIES))
                    | speeds
            },
        )?;
        physical_layer_device::update(
            hardware,
            &f,
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_1000BASE_T_CONTROL_REGISTER,
            |v| (v & !CR_1000_MEGABITS_CAPABILITIES) | gigabit,
        )?;
        physical_layer_device::update(
            hardware,
            &f,
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_CONTROL_REGISTER,
            |v| v | MII_CR_AUTO_NEG_EN | MII_CR_RESTART_AUTO_NEG,
        )
    })();
    f.release(hardware);
    Ok(out?)
}

// MULTIQ_2_REQ sits inside the MULTIQ_3_REQ field the word before it just masked out, so | and ^
// compose the word identically; the compiler checks that here, so the function's OR-to-XOR swap is an equivalent mutant.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(TARC0_CB_MULTIQ_2_REQ & !TARC0_CB_MULTIQ_3_REQ == 0);

/// **`em_initialize_transmit_unit`'s "SPT and `KBL` errata workarounds"**, after `TCTL` is written:
/// multiple outstanding requests on, `IOSFPC`'s receive threshold, and `TARC0`'s request count
/// (Intel's "i218-i219 Specification Update 1.5.4.5", cited by FreeBSD, not read here).
pub fn transmit_errata(hardware: &mut impl Hardware) {
    set(hardware, mac::TRANSMIT_CONTROL_REGISTER, TCTL_MULR);
    set(
        hardware,
        registers::IOSF_POWER_CONTROL_REGISTER,
        RCTL_RDMTS_HEX,
    );
    let t = hardware.read(registers::TRANSMIT_ARBITRATION_COUNT_0_REGISTER);
    hardware.write(
        registers::TRANSMIT_ARBITRATION_COUNT_0_REGISTER,
        (t & !TARC0_CB_MULTIQ_3_REQ) | TARC0_CB_MULTIQ_2_REQ,
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::vec::Vec;

    use super::super::simulator::{PhysicalLayerDeviceStartState, SimulatedHardware};
    use super::*;

    /// **Registers that hold what is written and do nothing else**: no self-clearing reset, no PHY
    /// behind `MDIC`, no flash, no `LCD power cycle done`. What each step does when the device
    /// never answers, which the simulated I219 (always answering) cannot show.
    #[derive(Default)]
    struct Inert {
        registers: HashMap<u32, u32>,
        reads: Vec<u32>,
        writes: Vec<(u32, u32)>,
        elapsed_microseconds: u64,
        notes: Vec<BringUpObservation>,
    }

    impl Hardware for Inert {
        fn read(&mut self, offset: u32) -> u32 {
            self.reads.push(offset);
            *self.registers.get(&offset).unwrap_or(&0)
        }
        fn write(&mut self, offset: u32, value: u32) {
            self.writes.push((offset, value));
            self.registers.insert(offset, value);
        }
        fn read_flash_status(&mut self, offset: u32) -> u16 {
            self.read(offset) as u16
        }
        fn delay_microseconds(&mut self, microseconds: u64) {
            self.elapsed_microseconds += microseconds;
        }
        fn pci_vendor_id(&mut self) -> u16 {
            0x8086
        }
        fn note(&mut self, note: BringUpObservation) {
            self.notes.push(note);
        }
    }

    impl Inert {
        fn written(&self, offset: u32) -> Vec<u32> {
            self.writes
                .iter()
                .filter(|w| w.0 == offset)
                .map(|w| w.1)
                .collect()
        }
    }

    fn mac(simulator: &SimulatedHardware, offset: u32) -> u32 {
        *simulator.mac.get(&offset).unwrap_or(&0)
    }

    /// **A Management Engine that never finishes is given FreeBSD's whole 2.5 s** (250 waits of 10 ms over 251
    /// polls, none after the last, and no polls past them), and the request is left standing. One
    /// that is already done costs nothing and has its request released.
    #[test]
    fn the_management_engine_gets_two_and_a_half_seconds_to_leave_ulp() {
        let mut hardware = Inert::default();
        hardware.registers.insert(
            registers::FIRMWARE_SEMAPHORE_REGISTER,
            ultra_low_power::ICH_FWSM_FW_VALID | ultra_low_power::FWSM_ULP_CFG_DONE,
        );
        leave_ultra_low_power(&mut hardware);
        assert_eq!(hardware.elapsed_microseconds, 2_500_000);
        // One read to ask whether there is an ME, then the 251 polls.
        assert_eq!(
            hardware
                .reads
                .iter()
                .filter(|&&o| o == registers::FIRMWARE_SEMAPHORE_REGISTER)
                .count(),
            1 + 251
        );
        assert_eq!(
            hardware.notes,
            [BringUpObservation::ManagementEngineUltraLowPowerExit { cleared: false }]
        );
        assert_eq!(
            hardware.registers[&registers::HOST_TO_MANAGEMENT_ENGINE_REGISTER],
            ultra_low_power::H2ME_ENFORCE_SETTINGS
        );

        let mut hardware = Inert::default();
        hardware.registers.insert(
            registers::FIRMWARE_SEMAPHORE_REGISTER,
            ultra_low_power::ICH_FWSM_FW_VALID,
        );
        leave_ultra_low_power(&mut hardware);
        assert_eq!(hardware.elapsed_microseconds, 0);
        assert_eq!(
            hardware.notes,
            [BringUpObservation::ManagementEngineUltraLowPowerExit { cleared: true }]
        );
        assert_eq!(
            hardware.written(registers::HOST_TO_MANAGEMENT_ENGINE_REGISTER),
            [ultra_low_power::H2ME_ENFORCE_SETTINGS, 0]
        );
    }

    /// **`LANPHYPC` is driven low and released, and nothing else in `CTRL` moves**: the override
    /// set with the value bit low, then the override cleared, from whatever `CTRL` held. The PHY
    /// configuration counter is set to 50 ms in `FEXTNVM3` with the register's other bits kept.
    /// The wait is 1 ms low, then 5 ms polls for `LPCD`, then 30 ms: 36 ms when the power cycle
    /// is reported at once, 136 ms when it never is.
    #[test]
    fn the_lanphypc_toggle_moves_only_its_own_bits_and_waits_for_lpcd() {
        let mut hardware = Inert::default();
        hardware.registers.insert(
            registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_3_REGISTER,
            0x0c00_00ff,
        );
        // SLU, with the override and the value bit both left set by someone else.
        hardware
            .registers
            .insert(mac::DEVICE_CONTROL_REGISTER, 0x0003_0040);
        toggle_lanphypc(&mut hardware);
        assert_eq!(
            hardware.registers[&registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_3_REGISTER],
            0x0800_00ff
        );
        assert_eq!(
            hardware.written(mac::DEVICE_CONTROL_REGISTER),
            [0x0001_0040, 0x0000_0040]
        );
        assert_eq!(hardware.elapsed_microseconds, 136_000, "LPCD never rose");

        let mut s = SimulatedHardware::new(PhysicalLayerDeviceStartState::Dead, true);
        toggle_lanphypc(&mut s);
        assert_eq!(s.lanphypc_toggles, 1);
        assert_eq!(
            s.elapsed_microseconds, 36_000,
            "LPCD rose at the first poll"
        );
    }

    /// **A configuration that never completes is waited for 150 ms after the first 10 and
    /// reported**, and so is a PHY reset that `PHYRA` does not confirm.
    #[test]
    fn a_configuration_that_never_completes_is_reported_after_its_wait() {
        let mut hardware = Inert::default();
        assert_eq!(
            configuration_done(&mut hardware),
            Err(Error::NonVolatileMemory(
                non_volatile_memory::Error::NoDescriptor
            ))
        );
        assert_eq!(
            hardware.notes,
            [
                BringUpObservation::LocalAreaNetworkInitializationTimeout,
                BringUpObservation::PhysicalLayerDeviceResetNotAsserted
            ]
        );
        // 10 ms, 1500 polls of 100 us, and the bank probe's one microsecond before its flash
        // cycle (which fails at once: there is no flash descriptor).
        assert_eq!(hardware.elapsed_microseconds, 10_000 + 1500 * 100 + 1);

        // The simulated reset raises both, and nothing is reported.
        let mut s = SimulatedHardware::new(PhysicalLayerDeviceStartState::Healthy, true);
        global_reset(&mut s, 1000).unwrap();
        assert!(
            !s.notes
                .contains(&BringUpObservation::LocalAreaNetworkInitializationTimeout)
        );
        assert!(
            !s.notes
                .contains(&BringUpObservation::PhysicalLayerDeviceResetNotAsserted)
        );
        assert!(!s.notes.contains(&BringUpObservation::MasterRequestsPending));
    }

    /// **Pending bus-master requests are waited for 80 ms, then reported, and the reset goes
    /// ahead**; a reset that never self-clears is `ResetTimeout`, and a retry after one still asks
    /// for the reset.
    #[test]
    fn stuck_master_requests_are_waited_for_and_the_reset_still_goes_ahead() {
        let mut hardware = Inert::default();
        hardware.registers.insert(
            registers::FIRMWARE_SEMAPHORE_REGISTER,
            physical_layer_device::ICH_FWSM_RSPCIPHY,
        );
        hardware
            .registers
            .insert(mac::DEVICE_STATUS_REGISTER, reset::STATUS_GIO_MASTER_ENABLE);
        // The last reset never cleared.
        hardware.registers.insert(
            mac::DEVICE_CONTROL_REGISTER,
            crate::DEVICE_CONTROL_GLOBAL_RESET,
        );
        assert_eq!(global_reset(&mut hardware, 0), Err(Error::ResetTimeout));
        assert_eq!(hardware.notes, [BringUpObservation::MasterRequestsPending]);
        // 80 ms for the master requests, 10 ms after disabling receive and transmit, and 20 ms
        // after the reset.
        assert_eq!(hardware.elapsed_microseconds, 80_000 + 10_000 + 20_000);
        let last = *hardware
            .written(mac::DEVICE_CONTROL_REGISTER)
            .last()
            .unwrap();
        assert_ne!(last & crate::DEVICE_CONTROL_GLOBAL_RESET, 0);
        assert_ne!(
            last & CTRL_PHYSICAL_LAYER_DEVICE_RESET,
            0,
            "the PHY is reset with the MAC"
        );
    }

    /// **After a PHY reset the host wakeup bit is cleared and nothing else in the port
    /// configuration**, and no extended configuration is replayed unless the NVM says software
    /// does it, whatever size the hardware reports.
    #[test]
    fn the_post_reset_clears_host_wakeup_and_replays_only_when_asked() {
        let mut s = SimulatedHardware::new(PhysicalLayerDeviceStartState::Healthy, true);
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::BM_PORT_GENERAL_CONFIGURATION_REGISTER,
            0x0011,
        );
        s.mac.insert(
            registers::EXTENDED_CONFIGURATION_CONTROL_REGISTER,
            0x40 << 16,
        );
        s.mac.insert(
            registers::EXTENDED_CONFIGURATION_SIZE_WORDS_REGISTER,
            3 << 16,
        );
        global_reset(&mut s, 1000).unwrap();
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::BM_PORT_GENERAL_CONFIGURATION_REGISTER],
            0x0001
        );
        assert!(
            s.notes
                .contains(&BringUpObservation::LocalAreaNetworkConnectedDeviceNotConfigured)
        );
        assert!(!s.notes.iter().any(|n| matches!(
            n,
            BringUpObservation::LocalAreaNetworkConnectedDeviceConfigured { .. }
        )));
    }

    /// **The `SMBus` address word takes its address and frequency from `STRAP`** and keeps only
    /// the bits it does not own: the old address is replaced, the packet error checking (PEC) and valid bits are set even if they
    /// already were, and the frequency (minus one) lands in bits 8 and 12. A frequency of zero is
    /// left alone and reported, as FreeBSD declines to program it.
    #[test]
    fn the_system_management_bus_address_comes_from_strap() {
        let strap = |address: u32, freq: u32| address << 17 | freq << 12;
        for (freq, preset, want) in [
            (2, 0x02d5, 0x0382),
            (3, 0x02d5, 0x1282),
            (0, 0x1155, 0x1382),
        ] {
            let mut s = SimulatedHardware::new(PhysicalLayerDeviceStartState::Healthy, true);
            s.mac.insert(registers::STRAP_REGISTER, strap(2, freq));
            s.physical_layer_device_registers.insert(
                physical_layer_device::registers::SYSTEM_MANAGEMENT_BUS_ADDRESS_REGISTER,
                preset,
            );
            let f = SoftwareFlag::acquire(&mut s).unwrap();
            write_system_management_bus_address(&mut s, &f).unwrap();
            f.release(&mut s);
            assert_eq!(
                s.physical_layer_device_registers
                    [&physical_layer_device::registers::SYSTEM_MANAGEMENT_BUS_ADDRESS_REGISTER],
                want,
                "frequency field {freq}"
            );
            assert_eq!(
                s.notes
                    .contains(&BringUpObservation::SystemManagementBusFrequencyUnsupported),
                freq == 0
            );
        }
    }

    /// **The OEM bits carry the MAC's gigabit-disable and `LPLU` into the PHY**, clear them when the
    /// MAC does not ask, keep the PHY's other bits, and restart autonegotiation unless firmware
    /// blocks PHY resets. Without `SW_CONFIG` the PHY is not touched.
    #[test]
    fn the_oem_bits_follow_the_mac() {
        let sw = FEXTNVM_SOFTWARE_CONFIGURATION_ICH8M;
        let both = PHYSICAL_LAYER_DEVICE_CTRL_GBE_DISABLE | PHYSICAL_LAYER_DEVICE_CTRL_D0A_LPLU;
        // (FEXTNVM, PHYSICAL_LAYER_DEVICE_CONTROL_REGISTER, OEM_BITS_REGISTER before, firmware blocks resets, OEM_BITS_REGISTER after)
        for (fextnvm, pc, before, blocked, after) in [
            (sw, both, 0x0000, false, 0x0444),
            (sw | 1, 0, 0x8044, false, 0x8400),
            (0, both, 0x8044, false, 0x8044),
            (sw, 0, 0x0000, true, 0x0000),
        ] {
            let mut s = SimulatedHardware::new(PhysicalLayerDeviceStartState::Healthy, true);
            s.mac.insert(
                registers::FUTURE_EXTENDED_NON_VOLATILE_MEMORY_REGISTER,
                fextnvm,
            );
            s.mac
                .insert(registers::PHYSICAL_LAYER_DEVICE_CONTROL_REGISTER, pc);
            if blocked {
                s.mac.insert(registers::FIRMWARE_SEMAPHORE_REGISTER, 0);
            }
            s.physical_layer_device_registers
                .insert(physical_layer_device::registers::OEM_BITS_REGISTER, before);
            oem_bits(&mut s).unwrap();
            assert_eq!(
                s.physical_layer_device_registers
                    [&physical_layer_device::registers::OEM_BITS_REGISTER],
                after,
                "{fextnvm:#x} {pc:#x} {before:#x}"
            );
        }
    }

    /// **`initialize_hardware` writes FreeBSD's values** into a device that holds nothing.
    #[test]
    fn initialize_hardware_writes_freebsds_values_from_an_empty_device() {
        let mut s = SimulatedHardware::new(PhysicalLayerDeviceStartState::Healthy, true);
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_AUTONEGOTIATION_ADVERTISEMENT_REGISTER,
            0x0c01,
        );
        initialize_hardware(&mut s, AdvertisedSpeeds::All).unwrap();
        assert_eq!(
            mac(&s, mac::EXTENDED_DEVICE_CONTROL_REGISTER),
            0x0052_0000,
            "bit 22, PHYPDEN, RO_DIS"
        );
        assert_eq!(
            mac(&s, registers::TRANSMIT_DESCRIPTOR_CONTROL_0_REGISTER),
            0x0141_001f
        );
        assert_eq!(
            mac(&s, registers::TRANSMIT_DESCRIPTOR_CONTROL_1_REGISTER),
            0x0141_001f
        );
        assert_eq!(
            mac(&s, registers::TRANSMIT_ARBITRATION_COUNT_0_REGISTER),
            0x0d80_0000
        );
        assert_eq!(
            mac(&s, registers::TRANSMIT_ARBITRATION_COUNT_1_REGISTER),
            0x5500_0000,
            "MULR clear: bit 28 set"
        );
        assert_eq!(mac(&s, mac::RECEIVE_FILTER_CONTROL_REGISTER), 0x00c0);
        assert_eq!(
            mac(
                &s,
                registers::PACKET_BUFFER_ERROR_CORRECTING_CODE_STATUS_REGISTER
            ),
            0x0001_0000
        );
        assert_eq!(
            mac(&s, mac::DEVICE_CONTROL_REGISTER),
            0x0008_0040,
            "MEHE and SLU"
        );
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::I82577_CONFIGURATION_REGISTER],
            0x8c00
        );
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::I82577_PHYSICAL_LAYER_DEVICE_CONTROL_2_REGISTER],
            0x0400
        );
        assert_eq!(
            s.physical_layer_device_registers[&physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_AUTONEGOTIATION_ADVERTISEMENT_REGISTER],
            0x01e1
        );
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_1000BASE_T_CONTROL_REGISTER],
            0x0200
        );
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_CONTROL_REGISTER],
            0x1200
        );
    }

    /// **`initialize_hardware` writes FreeBSD's values** into a device whose registers already hold
    /// some of the bits. This case is what tells setting a bit from toggling it, and keeping a
    /// register's other bits from clearing them.
    #[test]
    fn initialize_hardware_writes_freebsds_values_over_bits_already_set() {
        let mut s = SimulatedHardware::new(PhysicalLayerDeviceStartState::Healthy, true);
        s.mac.insert(mac::TRANSMIT_CONTROL_REGISTER, TCTL_MULR);
        s.mac.insert(
            registers::TRANSMIT_ARBITRATION_COUNT_1_REGISTER,
            0x5500_00ff,
        );
        s.mac.insert(
            registers::TRANSMIT_DESCRIPTOR_CONTROL_0_REGISTER,
            0x013f_ff3f,
        );
        s.mac.insert(mac::RECEIVE_FILTER_CONTROL_REGISTER, 0x00c0);
        s.mac.insert(
            mac::DEVICE_CONTROL_REGISTER,
            crate::DEVICE_CONTROL_SET_LINK_UP | CTRL_FRCSPD | CTRL_FRCDPX,
        );
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::I82577_CONFIGURATION_REGISTER,
            0x8c01,
        );
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::I82577_PHYSICAL_LAYER_DEVICE_CONTROL_2_REGISTER,
            0x0601,
        );
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_AUTONEGOTIATION_ADVERTISEMENT_REGISTER,
            0x0de1,
        );
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_1000BASE_T_CONTROL_REGISTER,
            0x0300,
        );
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_CONTROL_REGISTER,
            0x1200,
        );
        initialize_hardware(&mut s, AdvertisedSpeeds::All).unwrap();
        assert_eq!(
            mac(&s, registers::TRANSMIT_ARBITRATION_COUNT_1_REGISTER),
            0x4500_00ff,
            "MULR set: bit 28 cleared"
        );
        assert_eq!(
            mac(&s, registers::TRANSMIT_DESCRIPTOR_CONTROL_0_REGISTER),
            0x0141_ff1f
        );
        assert_eq!(mac(&s, mac::RECEIVE_FILTER_CONTROL_REGISTER), 0x00c0);
        assert_eq!(
            mac(&s, mac::DEVICE_CONTROL_REGISTER),
            0x0008_0040,
            "speed and duplex unforced"
        );
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::I82577_CONFIGURATION_REGISTER],
            0x8c01
        );
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::I82577_PHYSICAL_LAYER_DEVICE_CONTROL_2_REGISTER],
            0x0401
        );
        assert_eq!(
            s.physical_layer_device_registers[&physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_AUTONEGOTIATION_ADVERTISEMENT_REGISTER],
            0x01e1
        );
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_1000BASE_T_CONTROL_REGISTER],
            0x0200
        );
        assert_eq!(
            s.physical_layer_device_registers
                [&physical_layer_device::registers::PHYSICAL_LAYER_DEVICE_CONTROL_REGISTER],
            0x1200
        );
    }

    /// **The SPT transmit errata**: `MULR` on, `IOSFPC`'s receive threshold, and `TARC0`'s
    /// request count set to two with the register's other bits kept.
    #[test]
    fn the_transmit_errata_set_freebsds_three_values() {
        let mut hardware = Inert::default();
        hardware.registers.insert(
            registers::TRANSMIT_ARBITRATION_COUNT_0_REGISTER,
            0x3000_00ff,
        );
        transmit_errata(&mut hardware);
        assert_eq!(
            hardware.registers[&mac::TRANSMIT_CONTROL_REGISTER],
            TCTL_MULR
        );
        assert_eq!(
            hardware.registers[&registers::IOSF_POWER_CONTROL_REGISTER],
            0x0001_0000
        );
        assert_eq!(
            hardware.registers[&registers::TRANSMIT_ARBITRATION_COUNT_0_REGISTER],
            0x2000_00ff
        );
    }

    /// **Without a Management Engine, every write to `CV_SMB_CTRL` clears only the force bit, and K1 and the
    /// ULP start bit are set even when already set.** The PHY is reset twice: once by the ULP exit
    /// and once by the attach that follows it.
    #[test]
    fn leaving_ulp_without_a_management_engine_changes_only_the_bits_it_names() {
        let mut s =
            SimulatedHardware::new(PhysicalLayerDeviceStartState::InSystemManagementBus, false);
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::CV_SYSTEM_MANAGEMENT_BUS_CONTROL_REGISTER,
            0x0101,
        );
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::POWER_MANAGEMENT_CONTROL_REGISTER,
            0x4001,
        );
        s.physical_layer_device_registers.insert(
            physical_layer_device::registers::I218_ULTRA_LOW_POWER_CONFIGURATION_1_REGISTER,
            0x1ff5,
        );
        assert!(initialize_physical_layer_device_workarounds(&mut s).is_ok());
        let to = |reg: u32| -> Vec<u16> {
            s.physical_layer_device_writes
                .iter()
                .filter(|w| w.0 == reg)
                .map(|w| w.1)
                .collect()
        };
        let smb = to(physical_layer_device::registers::CV_SYSTEM_MANAGEMENT_BUS_CONTROL_REGISTER);
        assert!(
            !smb.is_empty() && smb.iter().all(|&v| v == 0x0100),
            "{smb:x?}"
        );
        assert_eq!(
            to(physical_layer_device::registers::POWER_MANAGEMENT_CONTROL_REGISTER),
            [0x4001]
        );
        assert_eq!(
            to(physical_layer_device::registers::I218_ULTRA_LOW_POWER_CONFIGURATION_1_REGISTER),
            [0x0281, 0x0281]
        );
        assert_eq!(s.physical_layer_device_resets, 2);
    }

    /// The two errors that wrap another report it as their `source`, and every message says
    /// something: a `Display` that wrote nothing would hide a failed bring-up from a log.
    #[test]
    fn errors_say_what_failed_and_name_the_error_inside() {
        use core::error::Error as _;
        use std::string::ToString;

        let physical = Error::PhysicalLayerDevice(physical_layer_device::Error::NotReady);
        let memory = Error::NonVolatileMemory(non_volatile_memory::Error::NoValidBank);
        assert_eq!(
            physical.to_string(),
            "physical layer device access failed: nothing answered on the management data io bus"
        );
        assert_eq!(
            memory.to_string(),
            "non-volatile memory read failed: neither bank carries the valid signature"
        );
        assert_eq!(
            physical.source().map(ToString::to_string).as_deref(),
            Some("nothing answered on the management data io bus")
        );
        assert_eq!(
            memory.source().map(ToString::to_string).as_deref(),
            Some("neither bank carries the valid signature")
        );
        for plain in [
            Error::PhysicalLayerDeviceInaccessible,
            Error::PhysicalLayerDevicePowerCycleBlocked,
            Error::BlockedAfterPhysicalLayerDeviceReset,
            Error::ResetTimeout,
            Error::LatencyToleranceOutOfRange,
        ] {
            assert!(!plain.to_string().is_empty(), "{plain:?} has a message");
            assert!(plain.source().is_none(), "{plain:?} wraps nothing");
        }
    }
}
