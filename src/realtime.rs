use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, AVRT_PRIORITY_CRITICAL, AvRevertMmThreadCharacteristics,
    AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
    CreateWaitableTimerExW, GetCurrentProcess, GetCurrentThread, HIGH_PRIORITY_CLASS, INFINITE,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    ProcessPowerThrottling, SetPriorityClass, SetProcessInformation, SetThreadPriority,
    SetWaitableTimerEx, THREAD_PRIORITY_TIME_CRITICAL, TIMER_ALL_ACCESS, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows_core::{PCWSTR, w};

pub fn configure_process_for_audio(high_priority: bool) {
    let process = unsafe { GetCurrentProcess() };
    disable_power_throttling(process);
    let priority = if high_priority { HIGH_PRIORITY_CLASS } else { ABOVE_NORMAL_PRIORITY_CLASS };
    let _ = unsafe { SetPriorityClass(process, priority) };
}

fn disable_power_throttling(process: HANDLE) {
    let masks = [
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    ];
    for control_mask in masks {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: control_mask,
            StateMask: 0,
        };
        let result = unsafe {
            SetProcessInformation(
                process,
                ProcessPowerThrottling,
                (&raw const state).cast(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        };
        if result.is_ok() {
            break;
        }
    }
}

/// Locks a mutex that other threads only hold for a moment, without ever blocking an audio
/// callback for long. Skipping a block over a tiny overlap would be audible.
pub fn lock_briefly<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    const LIMIT: Duration = Duration::from_micros(100);
    let mut started = None;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(_)) => return None,
            Err(TryLockError::WouldBlock) => {}
        }
        if started.get_or_insert_with(Instant::now).elapsed() >= LIMIT {
            return None;
        }
        std::hint::spin_loop();
    }
}

pub struct AudioThreadGuard {
    mmcss_handle: Option<HANDLE>,
}

impl AudioThreadGuard {
    pub fn enter() -> Self {
        let mut task_index = 0_u32;
        let mmcss_handle =
            unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index) }.ok();
        if let Some(handle) = mmcss_handle {
            let _ = unsafe { AvSetMmThreadPriority(handle, AVRT_PRIORITY_CRITICAL) };
        } else {
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
        }
        Self { mmcss_handle }
    }

    #[cfg(test)]
    fn has_mmcss(&self) -> bool {
        self.mmcss_handle.is_some()
    }
}

impl Drop for AudioThreadGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.mmcss_handle.take() {
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

pub struct HighResTimer {
    handle: Option<HANDLE>,
}

impl HighResTimer {
    pub fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok();
        Self { handle }
    }

    pub fn sleep(&self, duration: Duration) {
        self.sleep_or_event(duration, None);
    }

    pub fn sleep_or_event(&self, duration: Duration, event: Option<BorrowedHandle<'_>>) {
        if duration.is_zero() {
            return;
        }
        if let Some(handle) = self.handle {
            let intervals = (duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
            let due_time = -intervals;
            let armed =
                unsafe { SetWaitableTimerEx(handle, &due_time, 0, None, None, None, 0) }.is_ok();
            if armed {
                unsafe {
                    if let Some(event) = event {
                        WaitForMultipleObjects(
                            &[HANDLE(event.as_raw_handle()), handle],
                            false,
                            INFINITE,
                        );
                    } else {
                        WaitForSingleObject(handle, INFINITE);
                    }
                }
                return;
            }
        }
        std::thread::sleep(duration);
    }
}

impl Default for HighResTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = unsafe { CloseHandle(handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_lock_waits_out_an_overlap_but_never_a_long_hold() {
        let mutex = Mutex::new(1);
        assert_eq!(lock_briefly(&mutex).as_deref(), Some(&1));
        let held = mutex.lock().unwrap();
        let started = Instant::now();
        assert!(lock_briefly(&mutex).is_none());
        assert!(started.elapsed() >= Duration::from_micros(100));
        drop(held);
        assert!(lock_briefly(&mutex).is_some());
    }

    #[test]
    fn mmcss_audio_thread_guard_registers_and_reverts_cleanly() {
        let guard = AudioThreadGuard::enter();
        assert!(guard.has_mmcss());
        drop(guard);
    }

    #[test]
    fn high_res_timer_sleeps_near_requested_4ms_interval() {
        let timer = HighResTimer::new();
        assert!(timer.handle.is_some());
        let start = Instant::now();
        timer.sleep(Duration::from_millis(4));
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(2), "timer woke too early: {elapsed:?}");
    }

    #[test]
    fn process_audio_configuration_succeeds_without_panicking() {
        configure_process_for_audio(false);
    }
}
