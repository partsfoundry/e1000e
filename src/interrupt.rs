//! **Receive interrupts**: the causes a driver enables, how often the device may raise them, and
//! the read that acknowledges them. `ICR`, `ITR` and `IMS` sit on BAR0's page 0; the two receive
//! delay timers share [`crate::RECEIVE_QUEUE_PAGE`].

use crate::control_registers::{
    INTERRUPT_CAUSE_RECEIVE_DESCRIPTOR_MINIMUM_THRESHOLD, INTERRUPT_CAUSE_RECEIVE_OVERRUN,
    INTERRUPT_CAUSE_RECEIVE_TIMER,
};
use crate::platform_controller_hub::Hardware;
use crate::registers;

/// **The causes a driver enables in `IMS` to wait on receive**: a frame written back (`RXT0`), the
/// free descriptors fallen to the threshold (`RXDMT0`), and a frame dropped for want of one
/// (`RXO`). The last two wake a stack that has fallen behind, so it refills before it drops more.
/// Link status change stays masked: acting on it takes `CTRL` and the PHY, which a stack half does
/// not hold.
pub const RECEIVE_INTERRUPT_CAUSES: u32 = INTERRUPT_CAUSE_RECEIVE_TIMER
    | INTERRUPT_CAUSE_RECEIVE_DESCRIPTOR_MINIMUM_THRESHOLD
    | INTERRUPT_CAUSE_RECEIVE_OVERRUN;

// The three share no bit, so | and ^ compose the mask identically; the compiler checks that here,
// so the constant's OR-to-XOR swaps are equivalent mutants.
#[allow(clippy::eq_op, clippy::assertions_on_constants)] // the lint folds the constant comparison; it is the argument
const _: () = assert!(
    INTERRUPT_CAUSE_RECEIVE_TIMER
        ^ INTERRUPT_CAUSE_RECEIVE_DESCRIPTOR_MINIMUM_THRESHOLD
        ^ INTERRUPT_CAUSE_RECEIVE_OVERRUN
        == RECEIVE_INTERRUPT_CAUSES
);

/// **`ITR`, 488 units of 256 ns: at least 124.9 µs between interrupts, so at most 8,004 a
/// second.** OpenBSD's `DEFAULT_ITR` (`if_em.h`), which that header computes from a rate of 8,000
/// interrupts a second; FreeBSD's `EM_INTS_DEFAULT`.
///
/// - At 1000 Mbit/s a full-size frame takes 12.3 µs on the wire (1,538 bytes with preamble and
///   gap), so one interrupt covers about 10 frames and leaves 54 of the 64 receive descriptors
///   free.
/// - At 100 Mbit/s a full-size frame takes 123 µs, just under the interval, so back-to-back
///   full-size frames come about one to an interrupt, at most 8,004 a second.
/// - The latency it adds is at most 124.9 µs, and only to a frame that arrives within 124.9 µs of
///   the last interrupt. A frame after a quiet wire interrupts at once.
#[doc(alias = "DEFAULT_ITR")]
pub const INTERRUPT_THROTTLING_REGISTER_VALUE: u32 = 488;

/// **`RDTR`, 0: the receive timer cause rises as each frame is written back.** `ITR` alone bounds
/// the interrupt rate, so the packet timer would only add its own delay, up to 67 ms. OpenBSD's
/// and FreeBSD's `em` (`EM_RDTR`, `if_em.h`) both default to 0 and warn that a nonzero value can
/// hang the device. Adds no latency at 1000 or 100 Mbit/s.
#[doc(alias = "EM_RDTR")]
pub const RECEIVE_DELAY_TIMER_REGISTER_VALUE: u32 = 0;

/// **`RADV`, 0: inert**, because the absolute timer only caps a delay that
/// [`RECEIVE_DELAY_TIMER_REGISTER_VALUE`] starts, and that is 0 (OpenBSD's and FreeBSD's `EM_RADV`:
/// "Useful only if `EM_RDTR` is non-zero", `if_em.h`; OpenBSD skips the write when it is 0).
/// Writing 0 rather than an inert nonzero value says so on the register. Adds no latency or
/// interrupts at 1000 or 100 Mbit/s.
pub const RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER_VALUE: u32 = 0;

/// **Set the moderation registers, then unmask [`RECEIVE_INTERRUPT_CAUSES`].** Call it last in
/// bring-up, once the rings and `RCTL` are programmed, so the first interrupt finds a ring to read.
/// The mask write comes after the timers, so the first interrupt is already moderated by them.
pub fn enable_receive_interrupts(hardware: &mut impl Hardware) {
    hardware.write(
        registers::INTERRUPT_THROTTLING_REGISTER,
        INTERRUPT_THROTTLING_REGISTER_VALUE,
    );
    hardware.write(
        registers::RECEIVE_DELAY_TIMER_REGISTER,
        RECEIVE_DELAY_TIMER_REGISTER_VALUE,
    );
    hardware.write(
        registers::RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER,
        RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER_VALUE,
    );
    hardware.write(
        registers::INTERRUPT_SET_MASK_REGISTER,
        RECEIVE_INTERRUPT_CAUSES,
    );
}

/// **Read `ICR`, which clears every cause bit that is set, and return what it held.** The read
/// clears all of them at once, the masked causes and link status change among them, so a second
/// read returns zero for the causes the first one returned: whoever reads it is the one reader of
/// every cause, and handles or records what it returns before it reads again. With message
/// signaled interrupts the device sends no further message while an enabled cause stays latched,
/// so a driver reads this once per interrupt, before it unmasks the vector.
#[doc(alias = "ICR")]
pub fn read_and_clear_interrupt_causes(hardware: &mut impl Hardware) -> u32 {
    hardware.read(registers::INTERRUPT_CAUSE_READ_REGISTER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::INTERRUPT_CAUSE_LINK_STATUS_CHANGE;
    use crate::platform_controller_hub::simulator::{
        PhysicalLayerDeviceStartState, SimulatedHardware,
    };

    fn enabled() -> SimulatedHardware {
        let mut s = SimulatedHardware::new(PhysicalLayerDeviceStartState::Healthy, true);
        enable_receive_interrupts(&mut s);
        s
    }

    #[test]
    fn the_driver_acknowledges_every_cause_it_enables() {
        // RXT0, RXDMT0 and RXO. Without this an empty mask would pass the loop below having
        // checked nothing.
        assert_eq!(RECEIVE_INTERRUPT_CAUSES, 0xd0);
        for bit in 0..32 {
            let cause = 1u32 << bit;
            if cause & RECEIVE_INTERRUPT_CAUSES == 0 {
                continue;
            }
            let mut s = enabled();
            s.raise_interrupt_causes(cause);
            assert!(s.is_interrupt_asserted(), "{cause:#x} is enabled");
            assert_eq!(read_and_clear_interrupt_causes(&mut s), cause);
            assert!(!s.is_interrupt_asserted(), "{cause:#x} still latched");
        }
    }

    #[test]
    fn an_unacknowledged_cause_stays_latched_and_a_masked_one_asserts_nothing() {
        let mut s = enabled();
        s.raise_interrupt_causes(INTERRUPT_CAUSE_LINK_STATUS_CHANGE);
        assert!(!s.is_interrupt_asserted());
        s.raise_interrupt_causes(INTERRUPT_CAUSE_RECEIVE_TIMER);
        s.raise_interrupt_causes(INTERRUPT_CAUSE_RECEIVE_TIMER);
        assert!(s.is_interrupt_asserted());
        // The one read takes the masked link change with it, which is what makes the reader of
        // ICR the reader of every cause.
        assert_eq!(
            read_and_clear_interrupt_causes(&mut s),
            INTERRUPT_CAUSE_RECEIVE_TIMER | INTERRUPT_CAUSE_LINK_STATUS_CHANGE
        );
        assert_eq!(read_and_clear_interrupt_causes(&mut s), 0);
    }

    #[test]
    fn the_moderation_registers_are_written_before_the_mask() {
        let s = enabled();
        assert_eq!(
            s.writes,
            [
                (
                    registers::INTERRUPT_THROTTLING_REGISTER,
                    INTERRUPT_THROTTLING_REGISTER_VALUE
                ),
                (
                    registers::RECEIVE_DELAY_TIMER_REGISTER,
                    RECEIVE_DELAY_TIMER_REGISTER_VALUE
                ),
                (
                    registers::RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER,
                    RECEIVE_ABSOLUTE_DELAY_TIMER_REGISTER_VALUE
                ),
                (
                    registers::INTERRUPT_SET_MASK_REGISTER,
                    RECEIVE_INTERRUPT_CAUSES
                ),
            ]
        );
    }

    /// OpenBSD's `DEFAULT_ITR` is `1000000000/(MAX_INTS_PER_SEC * 256)` with `MAX_INTS_PER_SEC`
    /// 8,000 (`if_em.h`), in C's integer division: 488 units of 256 ns.
    #[test]
    fn the_throttle_is_openbsds_default_of_eight_thousand_a_second() {
        const MAXIMUM_INTERRUPTS_PER_SECOND: u32 = 8_000;
        assert_eq!(
            INTERRUPT_THROTTLING_REGISTER_VALUE,
            1_000_000_000 / (MAXIMUM_INTERRUPTS_PER_SECOND * 256)
        );
        assert_eq!(INTERRUPT_THROTTLING_REGISTER_VALUE, 488);
        // The interval is 124,928 ns, so the rate stays at or under 8,004 a second.
        assert_eq!(
            1_000_000_000 / (INTERRUPT_THROTTLING_REGISTER_VALUE * 256),
            8_004
        );
    }
}
