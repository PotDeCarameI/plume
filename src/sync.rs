//! Petites primitives Win32 : on dort sur des evenements noyau, jamais de boucle active.
use windows::core::{Result, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::*;

pub struct Event(pub HANDLE);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    /// Evenement a rearmement automatique.
    pub fn new() -> Result<Self> {
        Ok(Self(unsafe { CreateEventW(None, false, false, PCWSTR::null())? }))
    }
    pub fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Minuteur haute resolution (~0,5 ms) qui ne touche pas a l'horloge globale du systeme.
pub struct Timer(pub HANDLE);
impl Timer {
    pub fn new() -> Result<Self> {
        Ok(Self(unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?
        }))
    }
    pub fn arm(&self, d: std::time::Duration) {
        let due = -((d.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64);
        unsafe {
            let _ = SetWaitableTimer(self.0, &due, 0, None, None, false);
        }
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Ces threads ne font presque rien, mais doivent le faire a l'heure meme si un jeu sature le CPU.
pub fn boost() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

pub fn wait_any(handles: &[HANDLE]) {
    unsafe {
        WaitForMultipleObjects(handles, false, INFINITE);
    }
}
