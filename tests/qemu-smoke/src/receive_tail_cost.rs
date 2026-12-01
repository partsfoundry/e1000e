//! **What one receive tail write per frame costs**, against a tail written once per burst.
//!
//! [`DataPlane::receive`] hands each descriptor back with its own tail write, and every write to
//! `RDT` is a register store the device acts on. This measures that cost under QEMU. Each round
//! sends a burst of ARP requests to the gateway, whose replies fill the receive ring, waits until
//! the device has written the last of them, and then times how long the data plane takes to drain
//! the burst. Even rounds store every receive tail the data plane passes, one tail write per
//! frame; odd rounds hold the tail back ([`ReceiveTail::HeldBack`]), keeping the newest value the
//! data plane asks for and writing it once when the burst is drained, as [`e1000e_ethernet::Tails`] allows. Both hand the device the same descriptors in the end. A last
//! step times single `RDT` stores of the value it already holds, which changes nothing on the
//! device and isolates the cost of the store itself.
//!
//! Times are time-stamp counter ticks, read with `rdtsc`.

use e1000e_ethernet::{DirectMemoryAccessRegion, MAXIMUM_FRAME_BYTES, layout, registers::*};

use crate::machine::Registers;
use crate::{ReceiveTail, SmokeDataPlane, gateway_lookup};

/// Frames per burst: every receive descriptor the data plane posts.
const BURST: u32 = e1000e_ethernet::RECEIVE_ENTRIES as u32 - 1;
/// Rounds of each kind.
const ROUNDS: usize = 32;
/// Single tail stores timed in the last step.
const STORES: u32 = 1000;
/// How many times a wait polls before the measurement fails.
const POLLS: u32 = 50_000_000;

fn ticks() -> u64 {
    // SAFETY: `rdtsc` reads the time-stamp counter and has no other effect.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Send a burst of requests and wait until the device has written a reply into the descriptor
/// `BURST - 1` after the cursor.
fn fill(data_plane: &mut SmokeDataPlane, station: [u8; 6]) {
    let frame = gateway_lookup::request(station);
    for _ in 0..BURST {
        let sent = (0..POLLS).any(|_| data_plane.transmit(&frame).is_ok());
        if !sent {
            crate::fail("measurement: the transmit ring never freed a descriptor");
        }
    }
    let last = (data_plane.receive_cursor() + BURST as u16 - 1) % e1000e_ethernet::RECEIVE_ENTRIES;
    let status_offset = layout::receive_descriptor(last) + 8;
    let written = (0..POLLS).any(|_| {
        (data_plane.region().read_u64(status_offset) >> 32) as u8
            & e1000e_ethernet::RECEIVE_STATUS_DESCRIPTOR_DONE
            != 0
    });
    if !written {
        crate::fail("measurement: the burst of replies never filled the ring");
    }
}

/// Receive `BURST` frames, returning the ticks it took.
fn drain(data_plane: &mut SmokeDataPlane) -> u64 {
    let mut buffer = [0; MAXIMUM_FRAME_BYTES];
    let start = ticks();
    let mut frames = 0;
    let mut polls = 0;
    while frames < BURST {
        if data_plane.receive(&mut buffer).is_some() {
            frames += 1;
        }
        polls += 1;
        if polls == POLLS {
            crate::fail("measurement: a burst never drained");
        }
    }
    ticks() - start
}

fn median(values: &mut [u64]) -> u64 {
    values.sort_unstable();
    values[values.len() / 2]
}

/// Run the rounds and print the medians.
pub fn measure(data_plane: &mut SmokeDataPlane, registers: &Registers, station: [u8; 6]) {
    let mut per_frame = [0u64; ROUNDS];
    let mut per_burst = [0u64; ROUNDS];
    let mut per_frame_writes = 0;
    let mut per_burst_writes = 0;
    for round in 0..2 * ROUNDS {
        fill(data_plane, station);
        let stores_before = data_plane.registers().receive_tail_stores;
        if round % 2 == 0 {
            data_plane.registers_mut().receive_tail = ReceiveTail::EveryValue;
            per_frame[round / 2] = drain(data_plane);
            per_frame_writes += data_plane.registers().receive_tail_stores - stores_before;
        } else {
            data_plane.registers_mut().receive_tail = ReceiveTail::HeldBack;
            let start = ticks();
            drain(data_plane);
            data_plane.registers_mut().store_held_receive_tail();
            per_burst[round / 2] = ticks() - start;
            per_burst_writes += data_plane.registers().receive_tail_stores - stores_before;
        }
    }
    data_plane.registers_mut().receive_tail = ReceiveTail::EveryValue;
    let tail = registers.read(RECEIVE_DESCRIPTOR_TAIL_REGISTER);
    let start = ticks();
    for _ in 0..STORES {
        registers.write(RECEIVE_DESCRIPTOR_TAIL_REGISTER, tail);
    }
    let per_store = (ticks() - start) / u64::from(STORES);
    let per_frame = median(&mut per_frame);
    let per_burst = median(&mut per_burst);
    say!(
        "measurement: {ROUNDS} bursts of {BURST} frames each way, median ticks per burst\n\
         measurement: one tail write per frame: {per_frame} ticks, {} per frame, {} tail writes\n\
         measurement: one tail write per burst: {per_burst} ticks, {} per frame, {} tail writes\n\
         measurement: one receive tail store: {per_store} ticks\n",
        per_frame / u64::from(BURST),
        per_frame_writes,
        per_burst / u64::from(BURST),
        per_burst_writes,
    );
}
