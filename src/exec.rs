//! Running one future to completion on one core, sleeping between polls.
//!
//! [`block_on`] is a minimal executor (in .NET terms, a synchronization
//! context with one task): it polls the future, and while nothing has woken
//! it, waits for an interrupt with `wfi` instead of polling again. Drivers
//! keep their task's waker in a [`WakerSlot`] and wake it from their
//! interrupt handler.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::future::Future;
use core::pin::pin;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

/// Set by the waker, cleared before each poll.
static WOKEN: AtomicBool = AtomicBool::new(false);
/// How many times [`block_on`] has polled.
static POLLS: AtomicU32 = AtomicU32::new(0);

/// How many times [`block_on`] has polled its future, for diagnostics: a
/// future that sleeps on interrupts polls about once per wake.
#[must_use]
pub fn polls() -> u32 {
    POLLS.load(Ordering::Relaxed)
}

const VTABLE: RawWakerVTable = RawWakerVTable::new(
    |_| RawWaker::new(core::ptr::null(), &VTABLE),
    |_| WOKEN.store(true, Ordering::Release),
    |_| WOKEN.store(true, Ordering::Release),
    |_| {},
);

/// Runs `future` to completion. Between polls the core sleeps until an
/// interrupt arrives, unless something woke the future meanwhile, so every
/// wait in it must end with a wake from an interrupt handler or from the
/// future itself.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    #[allow(unsafe_code)]
    // SAFETY: the vtable's functions ignore the data pointer and touch only
    // a static, so any copy of the waker is valid for as long as it lives.
    let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    loop {
        WOKEN.store(false, Ordering::Release);
        POLLS.fetch_add(1, Ordering::Relaxed);
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        // With interrupts masked, an interrupt that arrives after the check
        // still ends the wfi; its handler runs once they are unmasked.
        with_masked(|| {
            if !WOKEN.load(Ordering::Acquire) {
                #[allow(unsafe_code)]
                // SAFETY: waits for an interrupt; touches no memory.
                unsafe {
                    asm!("wfi", options(nomem, nostack));
                }
            }
        });
    }
}

/// Runs `f` with IRQ and FIQ masked on this core, then restores the mask.
fn with_masked<R>(f: impl FnOnce() -> R) -> R {
    let daif: u64;
    #[allow(unsafe_code)]
    // SAFETY: reads the interrupt mask, then masks IRQ and FIQ; touches no
    // memory.
    unsafe {
        asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif, options(nomem, nostack));
    }
    let r = f();
    #[allow(unsafe_code)]
    // SAFETY: restores the mask read above.
    unsafe {
        asm!("msr daif, {}", in(reg) daif, options(nomem, nostack));
    }
    r
}

/// One waker, shared between a driver's future and its interrupt handler.
pub struct WakerSlot(UnsafeCell<Option<Waker>>);

#[allow(unsafe_code)]
// SAFETY: the cell is only touched with interrupts masked, and the crate's
// programs run on one core.
unsafe impl Sync for WakerSlot {}

impl WakerSlot {
    /// An empty slot.
    #[must_use]
    pub const fn new() -> Self {
        Self(UnsafeCell::new(None))
    }

    /// Keeps `waker`, replacing the one held before.
    pub fn register(&self, waker: &Waker) {
        with_masked(|| {
            #[allow(unsafe_code)]
            // SAFETY: interrupts are masked, so nothing else holds the cell.
            let slot = unsafe { &mut *self.0.get() };
            match slot {
                Some(w) if w.will_wake(waker) => {}
                _ => *slot = Some(waker.clone()),
            }
        });
    }

    /// Wakes the waker held, if any, and empties the slot.
    pub fn wake(&self) {
        let waker = with_masked(|| {
            #[allow(unsafe_code)]
            // SAFETY: interrupts are masked, so nothing else holds the cell.
            unsafe {
                (*self.0.get()).take()
            }
        });
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl Default for WakerSlot {
    fn default() -> Self {
        Self::new()
    }
}
