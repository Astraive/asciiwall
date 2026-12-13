use std::{
    ffi::c_void,
    os::windows::io::OwnedHandle,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ascii_core::Error;
use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, WAIT_OBJECT_0},
    System::{
        JobObjects::TerminateJobObject,
        Threading::{
            CloseThreadpoolWait, CreateThreadpoolWait, CreateWaitableTimerW, PTP_WAIT,
            SetThreadpoolWait, SetWaitableTimer, TerminateProcess, WaitForSingleObject,
        },
    },
};

use crate::resources::{DecodePermit, MemoryPermit};

use super::{
    process::{UNAVAILABLE, duplicate, own, raw},
    windows_sandbox::ObjectSecurity,
};

pub(super) struct Leases {
    pub(super) _snapshot: Arc<MemoryPermit>,
    pub(super) _memory: MemoryPermit,
    pub(super) _decode: DecodePermit,
}

struct ReapResources {
    process: Option<OwnedHandle>,
    _leases: Option<Leases>,
}

type ReapSlot = Mutex<Option<ReapResources>>;

pub(super) struct Reaper {
    resources: Option<ReapResources>,
    slot: Arc<ReapSlot>,
    wait: PTP_WAIT,
}

impl Reaper {
    pub(super) fn new(leases: Option<Leases>) -> Result<Self, Error> {
        let cookie = Arc::into_raw(Arc::<ReapSlot>::new(Mutex::new(None)));
        // Create the wait before launching a child. The unarmed wait only stores the
        // cookie; the Arc can move between threads without relocating its allocation.
        let wait =
            unsafe { CreateThreadpoolWait(Some(reaped), cookie.cast_mut().cast(), ptr::null()) };
        let slot = unsafe { Arc::from_raw(cookie) };
        if wait == 0 {
            return Err(UNAVAILABLE);
        }
        Ok(Self {
            resources: Some(ReapResources {
                process: None,
                _leases: leases,
            }),
            slot,
            wait,
        })
    }

    pub(super) fn retain_process(&mut self, process: OwnedHandle) {
        self.resources
            .as_mut()
            .expect("reaper is not yet armed")
            .process = Some(process);
    }

    pub(super) fn process(&self) -> &OwnedHandle {
        self.resources
            .as_ref()
            .and_then(|resources| resources.process.as_ref())
            .expect("worker process was retained")
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(process) = self
            .resources
            .as_ref()
            .and_then(|resources| resources.process.as_ref())
        {
            let handle = raw(process);
            if unsafe { WaitForSingleObject(handle, 0) } != WAIT_OBJECT_0 {
                // Publish both the retained handle and leases under the same lock. The
                // wait takes one strong reference and cannot consume the handoff before
                // registration returns, even if the process has already become signaled.
                let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
                *slot = self.resources.take();
                let _ = Arc::into_raw(Arc::clone(&self.slot));
                unsafe { SetThreadpoolWait(self.wait, handle, ptr::null()) };
                return;
            }
        }
        // The wait was never armed. Closing it leaves Rust as the only owner.
        unsafe { CloseThreadpoolWait(self.wait) };
    }
}

unsafe extern "system" fn reaped(_: isize, context: *mut c_void, wait: PTP_WAIT, _: u32) {
    // SAFETY: the one-shot, untimed wait was given exactly one strong reference before
    // arming. It can only fire when the retained process has become signaled.
    let slot = unsafe { Arc::from_raw(context.cast::<ReapSlot>()) };
    let resources = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    unsafe { CloseThreadpoolWait(wait) };
    drop(resources);
}

struct TimerGate {
    timer: OwnedHandle,
    registering: Mutex<()>,
    armed: AtomicBool,
}

struct TimerContext {
    gate: Arc<TimerGate>,
    job: OwnedHandle,
    process: OwnedHandle,
}

pub(super) struct WallClockTimer(Arc<TimerGate>);

impl WallClockTimer {
    pub(super) fn new(
        job: &OwnedHandle,
        process: &OwnedHandle,
        duration: Duration,
        security: &ObjectSecurity,
    ) -> Result<Self, Error> {
        let relative =
            -i64::try_from(duration.as_nanos().div_ceil(100).max(1)).map_err(|_| UNAVAILABLE)?;
        let timer = own(unsafe { CreateWaitableTimerW(&security.attributes(), 0, ptr::null()) })?;
        let gate = Arc::new(TimerGate {
            registering: Mutex::new(()),
            timer,
            armed: AtomicBool::new(true),
        });
        let context = Box::into_raw(Box::new(TimerContext {
            gate: Arc::clone(&gate),
            job: duplicate(job, 0, DUPLICATE_SAME_ACCESS)?,
            process: duplicate(process, 0, DUPLICATE_SAME_ACCESS)?,
        }));
        let wait = unsafe { CreateThreadpoolWait(Some(expired), context.cast(), ptr::null()) };
        if wait == 0 {
            unsafe { drop(Box::from_raw(context)) };
            return Err(UNAVAILABLE);
        }
        if !set_timer(&gate.timer, relative) {
            unsafe {
                CloseThreadpoolWait(wait);
                drop(Box::from_raw(context));
            }
            return Err(UNAVAILABLE);
        }
        {
            let _registering = gate.registering.lock().unwrap_or_else(|e| e.into_inner());
            unsafe { SetThreadpoolWait(wait, raw(&gate.timer), ptr::null()) };
        }
        Ok(Self(gate))
    }

    pub(super) fn disarm(&self) -> bool {
        if !self.0.armed.swap(false, Ordering::AcqRel) {
            return false;
        }
        // Wake the waiter to free its context asynchronously. If Windows refuses to move
        // the timer, its original due time will still eventually trigger that cleanup.
        set_timer(&self.0.timer, -1);
        true
    }
}

impl Drop for WallClockTimer {
    fn drop(&mut self) {
        self.disarm();
    }
}

fn set_timer(timer: &OwnedHandle, due: i64) -> bool {
    unsafe { SetWaitableTimer(raw(timer), &due, 0, None, ptr::null(), 0) != 0 }
}

unsafe extern "system" fn expired(_: isize, context: *mut c_void, wait: PTP_WAIT, _: u32) {
    // SAFETY: an armed, one-shot wait is the exclusive owner of this allocation.
    unsafe {
        let context = context.cast::<TimerContext>();
        let gate = &(*context).gate;
        drop(gate.registering.lock().unwrap_or_else(|e| e.into_inner()));
        CloseThreadpoolWait(wait);
        let context = Box::from_raw(context);
        if context.gate.armed.swap(false, Ordering::AcqRel) {
            terminate(&context.job, &context.process, 2);
        }
    }
}

pub(super) fn terminate(job: &OwnedHandle, process: &OwnedHandle, code: u32) {
    // The private job is assigned atomically at launch. Process termination is a fallback
    // and neither API requires a foreground wait for the process to become signaled.
    unsafe {
        if TerminateJobObject(raw(job), code) == 0 {
            TerminateProcess(raw(process), code);
        }
    }
}
