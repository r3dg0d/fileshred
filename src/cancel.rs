//! Ctrl+C handling.
//!
//! By default Ctrl+C ends the process at once with exit code 130; that is
//! safe while nothing is being modified (inspection, the confirmation
//! prompt). Operations that modify data switch to *cooperative* mode: the
//! first Ctrl+C only sets a flag that the overwrite loop checks between
//! chunks and the batch loop checks between files, so the operation can stop
//! at a safe point and report exactly what happened. A second Ctrl+C exits
//! immediately.

use std::sync::atomic::{AtomicBool, Ordering};

static CANCELLED: AtomicBool = AtomicBool::new(false);
static COOPERATIVE: AtomicBool = AtomicBool::new(false);

/// Install the process-wide handler. Call once from `main`.
pub fn install() -> anyhow::Result<()> {
    ctrlc::set_handler(|| {
        if COOPERATIVE.load(Ordering::SeqCst) && !CANCELLED.swap(true, Ordering::SeqCst) {
            eprintln!(
                "\ninterrupt received: stopping at the next safe point (press Ctrl+C again to exit immediately)"
            );
            return;
        }
        eprintln!("\ninterrupted");
        std::process::exit(crate::exit_codes::INTERRUPTED);
    })?;
    Ok(())
}

/// The flag checked by long-running loops.
pub fn flag() -> &'static AtomicBool {
    &CANCELLED
}

pub fn is_cancelled() -> bool {
    CANCELLED.load(Ordering::SeqCst)
}

/// While the guard lives, Ctrl+C requests a cooperative stop instead of
/// exiting.
pub struct Cooperative(());

impl Cooperative {
    pub fn enter() -> Self {
        COOPERATIVE.store(true, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for Cooperative {
    fn drop(&mut self) {
        COOPERATIVE.store(false, Ordering::SeqCst);
    }
}
