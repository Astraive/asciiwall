use std::os::windows::io::OwnedHandle;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use ascii_runtime::MemoryPermit;

use super::SectionError;
use crate::windows_job::wait_process;
use crate::{Error, OwnedHost};

const MAX_SECTIONS: usize = 32;
const REAP_INTERVAL: Duration = Duration::from_millis(50);

// The process, not a particular listener, owns retirement after an unsuccessful bounded wait.
// The worker is started before the first section can be exported and never spawns other workers.
static REAPER: Registry = Registry {
    state: Mutex::new(State {
        started: false,
        next_serial: 1,
        slots: [const { Slot::Vacant }; MAX_SECTIONS],
    }),
    changed: Condvar::new(),
};

struct Registry {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    started: bool,
    next_serial: u64,
    slots: [Slot; MAX_SECTIONS],
}

enum Slot {
    Vacant,
    Reserved(u64),
    Retiring(u64, RetiredSection),
}

struct RetiredSection {
    process: OwnedHandle,
    _charge: MemoryPermit,
}

impl Registry {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) {
        let mut state = self.lock();
        loop {
            let mut pending = false;
            for slot in &mut state.slots {
                // All process probes are zero-time. A failed probe is not evidence of exit.
                if let Slot::Retiring(_, retired) = slot {
                    if matches!(wait_process(&retired.process, Duration::ZERO), Ok(true)) {
                        *slot = Slot::Vacant;
                    } else {
                        pending = true;
                    }
                }
            }
            state = if pending {
                self.changed
                    .wait_timeout(state, REAP_INTERVAL)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            } else {
                self.changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner)
            };
        }
    }
}

/// Reserves cleanup capacity before creating or duplicating any section handle, so every
/// ambiguous transfer already has somewhere to keep its pinned process and exact charge.
pub(crate) struct RetirementReservation(Option<RetirementWatch>);

impl RetirementReservation {
    pub(super) fn reserve() -> Result<Self, SectionError> {
        let mut state = REAPER.lock();
        let index = state
            .slots
            .iter()
            .position(|slot| matches!(slot, Slot::Vacant))
            .ok_or(SectionError::RetirementCapacity)?;
        let serial = state.next_serial;
        let next = serial
            .checked_add(1)
            .ok_or(SectionError::RetirementCapacity)?;
        if !state.started {
            drop(
                thread::Builder::new()
                    .name("ascii-section-reaper".into())
                    .spawn(|| REAPER.run())
                    .map_err(Error::Io)?,
            );
            state.started = true;
        }
        state.next_serial = next;
        state.slots[index] = Slot::Reserved(serial);
        Ok(Self(Some(RetirementWatch { index, serial })))
    }

    pub(crate) fn retire(
        mut self,
        host: OwnedHost,
        charge: MemoryPermit,
        timeout: Duration,
    ) -> Result<(), (Error, RetirementWatch)> {
        let retired = RetiredSection {
            process: host.close_job(),
            _charge: charge,
        };
        let error = match wait_process(&retired.process, timeout) {
            Ok(true) => return Ok(()),
            Ok(false) => Error::TimedOut,
            Err(error) => error,
        };
        let watch = self
            .0
            .take()
            .expect("this reservation is consumed only once");
        REAPER.lock().slots[watch.index] = Slot::Retiring(watch.serial, retired);
        REAPER.changed.notify_one();
        Err((error, watch))
    }
}

impl Drop for RetirementReservation {
    fn drop(&mut self) {
        if let Some(watch) = self.0.take() {
            let mut state = REAPER.lock();
            let slot = &mut state.slots[watch.index];
            if matches!(slot, Slot::Reserved(serial) if *serial == watch.serial) {
                *slot = Slot::Vacant;
            }
        }
    }
}

/// Non-owning stamp that lets the original listener refuse reuse while its host exits. The
/// charge stays in the registry whether or not the listener keeps this stamp.
pub(crate) struct RetirementWatch {
    index: usize,
    serial: u64,
}

impl RetirementWatch {
    pub(crate) fn pending(&self) -> bool {
        matches!(&REAPER.lock().slots[self.index], Slot::Retiring(serial, _) if *serial == self.serial)
    }
}
