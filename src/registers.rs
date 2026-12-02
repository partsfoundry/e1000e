//! Each offset is bytes from the start of BAR0, as OpenBSD's `sys/dev/pci/if_em_hw.h` defines it
//! (FreeBSD's `e1000_regs.h` carries the same `E1000_*` macros).

/// **Device Control** (OpenBSD's `E1000_CTRL`, `sys/dev/pci/if_em_hw.h`).
#[doc(alias = "device control")]
#[doc(alias = "E1000_CTRL")]
#[doc(alias = "CTRL")]
pub const DEVICE_CONTROL_REGISTER: u32 = 0x0_0000;
/// **Device Status** (OpenBSD's `E1000_STATUS`, `sys/dev/pci/if_em_hw.h`). Read only.
#[doc(alias = "device status")]
#[doc(alias = "E1000_STATUS")]
#[doc(alias = "STATUS")]
pub const DEVICE_STATUS_REGISTER: u32 = 0x0_0008;
/// **Extended Device Control** (OpenBSD's `E1000_CTRL_EXT`, `sys/dev/pci/if_em_hw.h`).
#[doc(alias = "extended device control")]
#[doc(alias = "E1000_CTRL_EXT")]
#[doc(alias = "CTRL_EXT")]
pub const EXTENDED_DEVICE_CONTROL_REGISTER: u32 = 0x0_0018;
/// **Interrupt Cause Read** (OpenBSD's `E1000_ICR`, `sys/dev/pci/if_em_hw.h`). Reading it clears it.
#[doc(alias = "interrupt cause read")]
#[doc(alias = "E1000_ICR")]
#[doc(alias = "ICR")]
pub const INTERRUPT_CAUSE_READ_REGISTER: u32 = 0x0_00c0;
/// **Interrupt Throttling** (OpenBSD's `E1000_ITR`, `sys/dev/pci/if_em_hw.h`). The minimum interval
/// between interrupts, in 256-nanosecond units.
#[doc(alias = "interrupt throttling")]
#[doc(alias = "E1000_ITR")]
#[doc(alias = "ITR")]
pub const INTERRUPT_THROTTLING_REGISTER: u32 = 0x0_00c4;
/// **Interrupt Mask Set and Read** (OpenBSD's `E1000_IMS`, `sys/dev/pci/if_em_hw.h`). Writing a one
/// enables that cause; the bits are [`super::INTERRUPT_CAUSE_TRANSMIT_DESCRIPTOR_WRITTEN_BACK`] and
/// its neighbors.
#[doc(alias = "interrupt mask set")]
#[doc(alias = "E1000_IMS")]
#[doc(alias = "IMS")]
pub const INTERRUPT_SET_MASK_REGISTER: u32 = 0x0_00d0;
/// **Interrupt Mask Clear** (OpenBSD's `E1000_IMC`, `sys/dev/pci/if_em_hw.h`). Write only.
#[doc(alias = "interrupt mask clear")]
#[doc(alias = "E1000_IMC")]
#[doc(alias = "IMC")]
pub const INTERRUPT_CLEAR_MASK_REGISTER: u32 = 0x0_00d8;
/// **Receive Control** (OpenBSD's `E1000_RCTL`, `sys/dev/pci/if_em_hw.h`).
#[doc(alias = "receive control")]
#[doc(alias = "E1000_RCTL")]
#[doc(alias = "RCTL")]
pub const RECEIVE_CONTROL_REGISTER: u32 = 0x0_0100;
/// **Transmit Control** (OpenBSD's `E1000_TCTL`, `sys/dev/pci/if_em_hw.h`).
#[doc(alias = "transmit control")]
#[doc(alias = "E1000_TCTL")]
#[doc(alias = "TCTL")]
pub const TRANSMIT_CONTROL_REGISTER: u32 = 0x0_0400;
/// **Transmit Inter-Packet Gap** (OpenBSD's `E1000_TIPG`, `sys/dev/pci/if_em_hw.h`).
#[doc(alias = "transmit inter-packet gap")]
#[doc(alias = "E1000_TIPG")]
#[doc(alias = "TIPG")]
pub const TRANSMIT_INTER_PACKET_GAP_REGISTER: u32 = 0x0_0410;
/// **Receive Descriptor Base Address Low** (OpenBSD's `E1000_RDBAL(0)`, `sys/dev/pci/if_em_hw.h`). The low 32 bits,
/// queue 0.
#[doc(alias = "receive descriptor base address low")]
#[doc(alias = "E1000_RDBAL")]
#[doc(alias = "RDBAL")]
pub const RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER: u32 = 0x0_2800;
/// **Receive Descriptor Base Address High** (OpenBSD's `E1000_RDBAH(0)`, `sys/dev/pci/if_em_hw.h`). The high 32 bits.
#[doc(alias = "receive descriptor base address high")]
#[doc(alias = "E1000_RDBAH")]
#[doc(alias = "RDBAH")]
pub const RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER: u32 = 0x0_2804;
/// **Receive Descriptor Length** (OpenBSD's `E1000_RDLEN(0)`, `sys/dev/pci/if_em_hw.h`). The ring length in bytes, a
/// multiple of 128.
#[doc(alias = "receive descriptor length")]
#[doc(alias = "E1000_RDLEN")]
#[doc(alias = "RDLEN")]
pub const RECEIVE_DESCRIPTOR_LENGTH_BYTES_REGISTER: u32 = 0x0_2808;
/// **Receive Descriptor Head** (OpenBSD's `E1000_RDH(0)`, `sys/dev/pci/if_em_hw.h`). The device's cursor.
#[doc(alias = "receive descriptor head")]
#[doc(alias = "E1000_RDH")]
#[doc(alias = "RDH")]
pub const RECEIVE_DESCRIPTOR_HEAD_REGISTER: u32 = 0x0_2810;
/// **Receive Descriptor Tail** (OpenBSD's `E1000_RDT(0)`, `sys/dev/pci/if_em_hw.h`). The driver's cursor. **The same
/// 4 KiB page as [`RECEIVE_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER`].**
#[doc(alias = "receive descriptor tail")]
#[doc(alias = "E1000_RDT")]
#[doc(alias = "RDT")]
pub const RECEIVE_DESCRIPTOR_TAIL_REGISTER: u32 = 0x0_2818;
/// **Receive Delay Timer** (OpenBSD's `E1000_RDTR`, `sys/dev/pci/if_em_hw.h`). How long, in
/// 1.024-microsecond units, the receive timer cause waits for a quiet wire after a frame; 0 raises
/// it at once. The same 4 KiB page as [`RECEIVE_DESCRIPTOR_TAIL_REGISTER`].
#[doc(alias = "receive delay timer")]
#[doc(alias = "E1000_RDTR")]
#[doc(alias = "RDTR")]
pub const RECEIVE_DELAY_TIMER_REGISTER: u32 = 0x0_2820;
/// **Receive Interrupt Absolute Delay Timer** (OpenBSD's `E1000_RADV`, `sys/dev/pci/if_em_hw.h`).
/// The longest, in 1.024-microsecond units, that [`RECEIVE_DELAY_TIMER_REGISTER`] may hold the
/// receive timer cause back after the first frame; it acts only while that timer is nonzero. The
/// same 4 KiB page as [`RECEIVE_DESCRIPTOR_TAIL_REGISTER`].
#[doc(alias = "receive absolute delay timer")]
#[doc(alias = "E1000_RADV")]
#[doc(alias = "RADV")]
pub const RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER: u32 = 0x0_282c;
/// **Transmit Descriptor Base Address Low** (OpenBSD's `E1000_TDBAL(0)`, `sys/dev/pci/if_em_hw.h`). The low 32 bits,
/// queue 0.
#[doc(alias = "transmit descriptor base address low")]
#[doc(alias = "E1000_TDBAL")]
#[doc(alias = "TDBAL")]
pub const TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER: u32 = 0x0_3800;
/// **Transmit Descriptor Base Address High** (OpenBSD's `E1000_TDBAH(0)`, `sys/dev/pci/if_em_hw.h`). The high 32
/// bits.
#[doc(alias = "transmit descriptor base address high")]
#[doc(alias = "E1000_TDBAH")]
#[doc(alias = "TDBAH")]
pub const TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_HIGH_REGISTER: u32 = 0x0_3804;
/// **Transmit Descriptor Length** (OpenBSD's `E1000_TDLEN(0)`, `sys/dev/pci/if_em_hw.h`). The ring length in bytes.
#[doc(alias = "transmit descriptor length")]
#[doc(alias = "E1000_TDLEN")]
#[doc(alias = "TDLEN")]
pub const TRANSMIT_DESCRIPTOR_LENGTH_BYTES_REGISTER: u32 = 0x0_3808;
/// **Transmit Descriptor Head** (OpenBSD's `E1000_TDH(0)`, `sys/dev/pci/if_em_hw.h`).
#[doc(alias = "transmit descriptor head")]
#[doc(alias = "E1000_TDH")]
#[doc(alias = "TDH")]
pub const TRANSMIT_DESCRIPTOR_HEAD_REGISTER: u32 = 0x0_3810;
/// **Transmit Descriptor Tail** (OpenBSD's `E1000_TDT(0)`, `sys/dev/pci/if_em_hw.h`). **The same 4 KiB page as
/// [`TRANSMIT_DESCRIPTOR_BASE_PHYSICAL_ADDRESS_LOW_REGISTER`].**
#[doc(alias = "transmit descriptor tail")]
#[doc(alias = "E1000_TDT")]
#[doc(alias = "TDT")]
pub const TRANSMIT_DESCRIPTOR_TAIL_REGISTER: u32 = 0x0_3818;
/// **Receive Filter Control** (OpenBSD's `E1000_RFCTL`, `sys/dev/pci/if_em_hw.h`). `EXTEN` selects extended
/// descriptors.
#[doc(alias = "receive filter control")]
#[doc(alias = "E1000_RFCTL")]
#[doc(alias = "RFCTL")]
pub const RECEIVE_FILTER_CONTROL_REGISTER: u32 = 0x0_5008;
/// **Multicast Table Array** (OpenBSD's `E1000_MTA`, `sys/dev/pci/if_em_hw.h`). 128 32-bit entries, the doublewords of
/// Intel's documentation.
#[doc(alias = "multicast table array")]
#[doc(alias = "E1000_MTA")]
#[doc(alias = "MTA")]
pub const MULTICAST_TABLE_ARRAY_REGISTER: u32 = 0x0_5200;
/// How many 32-bit entries [`MULTICAST_TABLE_ARRAY_REGISTER`] has (OpenBSD's
/// `E1000_NUM_MTA_REGISTERS`, `sys/dev/pci/if_em_hw.h`).
#[doc(alias = "E1000_NUM_MTA_REGISTERS")]
#[doc(alias = "MTA_ENTRIES")]
#[doc(alias = "dwords")]
pub const MULTICAST_TABLE_ARRAY_ENTRIES: u64 = 1 << 7;
/// **Receive Address Low** (FreeBSD's `E1000_RAL(0)`, `sys/dev/e1000/e1000_regs.h`; OpenBSD's `E1000_RA`,
/// `sys/dev/pci/if_em_hw.h`, is the array it starts). Entry 0: the MAC address's first
/// four octets.
#[doc(alias = "receive address low")]
#[doc(alias = "E1000_RAL")]
#[doc(alias = "RAL0")]
pub const RECEIVE_MAC_ADDRESS_0_LOW_REGISTER: u32 = 0x0_5400;
/// **Receive Address High** (FreeBSD's `E1000_RAH(0)`, `sys/dev/e1000/e1000_regs.h`; four bytes past
/// OpenBSD's `E1000_RA`). Entry 0: the last two octets, and
/// [`super::RECEIVE_MAC_ADDRESS_HIGH_VALID`].
#[doc(alias = "receive address high")]
#[doc(alias = "E1000_RAH")]
#[doc(alias = "RAH0")]
pub const RECEIVE_MAC_ADDRESS_0_HIGH_REGISTER: u32 = 0x0_5404;
/// **Cyclic Redundancy Check (CRC) Error Count** (OpenBSD's `E1000_CRCERRS`,
/// `sys/dev/pci/if_em_hw.h`). Received frames whose CRC was wrong. Read only, 32 bits, and reading
/// it clears it.
#[doc(alias = "CRC error count")]
#[doc(alias = "E1000_CRCERRS")]
#[doc(alias = "CRCERRS")]
pub const CYCLIC_REDUNDANCY_CHECK_ERROR_COUNT_REGISTER: u32 = 0x0_4000;
/// **Missed Packet Count** (OpenBSD's `E1000_MPC`, `sys/dev/pci/if_em_hw.h`). Read only, 32 bits,
/// and reading it clears it.
#[doc(alias = "missed packet count")]
#[doc(alias = "E1000_MPC")]
#[doc(alias = "MPC")]
pub const MISSED_PACKET_COUNT_REGISTER: u32 = 0x0_4010;
/// **Good Packets Received Count** (OpenBSD's `E1000_GPRC`, `sys/dev/pci/if_em_hw.h`). Read only,
/// 32 bits, and reading it clears it.
#[doc(alias = "good packets received count")]
#[doc(alias = "E1000_GPRC")]
#[doc(alias = "GPRC")]
pub const GOOD_PACKETS_RECEIVED_COUNT_REGISTER: u32 = 0x0_4074;
/// **Good Packets Transmitted Count** (OpenBSD's `E1000_GPTC`, `sys/dev/pci/if_em_hw.h`). Read
/// only, 32 bits, and reading it clears it.
#[doc(alias = "good packets transmitted count")]
#[doc(alias = "E1000_GPTC")]
#[doc(alias = "GPTC")]
pub const GOOD_PACKETS_TRANSMITTED_COUNT_REGISTER: u32 = 0x0_4080;
