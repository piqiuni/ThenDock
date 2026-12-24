use std::sync::Arc;
use thendock_core::Timestamp;
use thendock_resource::ResourceSignals;

use crate::storage_budget::StorageBudgetMonitor;

pub(crate) trait ResourceSignalProbe: Send + Sync {
    fn sample(&self, now: Timestamp) -> ResourceSignals;
}

/// Maps Windows `QUERY_USER_NOTIFICATION_STATE` values to `(gaming, presentation)`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn classify_user_notification_state(state: i32) -> (bool, bool) {
    // Values from Win32 `QUERY_USER_NOTIFICATION_STATE`:
    // QUNS_BUSY = 2, QUNS_RUNNING_D3D_FULL_SCREEN = 3, QUNS_PRESENTATION_MODE = 4.
    match state {
        2 | 3 => (true, false),
        4 => (false, true),
        _ => (false, false),
    }
}

/// Computes CPU utilization percentage from two `(idle, kernel, user)` `FILETIME` samples.
/// On Windows `kernel` includes `idle`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn compute_cpu_load_pct(prev: (u64, u64, u64), curr: (u64, u64, u64)) -> f64 {
    let idle_delta = curr.0.saturating_sub(prev.0);
    let kernel_delta = curr.1.saturating_sub(prev.1);
    let user_delta = curr.2.saturating_sub(prev.2);
    let total = kernel_delta.saturating_add(user_delta);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(idle_delta);
    ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
}

#[cfg(windows)]
pub(crate) struct WindowsResourceSignalProbe {
    storage_budget: Arc<StorageBudgetMonitor>,
    prev_cpu_times: std::sync::Mutex<Option<(u64, u64, u64)>>,
}

#[cfg(windows)]
impl WindowsResourceSignalProbe {
    pub(crate) fn new(storage_budget: Arc<StorageBudgetMonitor>) -> Self {
        Self {
            storage_budget,
            prev_cpu_times: std::sync::Mutex::new(None),
        }
    }

    fn sample_cpu_pct(&self) -> f64 {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetSystemTimes;

        let mut idle = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if ok == 0 {
            return 0.0;
        }
        let curr = (
            filetime_to_u64(idle),
            filetime_to_u64(kernel),
            filetime_to_u64(user),
        );
        let mut prev_guard = self
            .prev_cpu_times
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let pct = match *prev_guard {
            Some(prev) => compute_cpu_load_pct(prev, curr),
            None => 0.0,
        };
        *prev_guard = Some(curr);
        pct
    }
}

#[cfg(windows)]
fn filetime_to_u64(ft: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

#[cfg(windows)]
fn sample_on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    let mut status = SYSTEM_POWER_STATUS {
        ACLineStatus: 255,
        BatteryFlag: 0,
        BatteryLifePercent: 0,
        SystemStatusFlag: 0,
        BatteryLifeTime: 0,
        BatteryFullLifeTime: 0,
    };
    let ok = unsafe { GetSystemPowerStatus(&mut status) };
    ok != 0 && status.ACLineStatus == 0
}

#[cfg(windows)]
fn sample_memory_pressure_pct() -> f64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 {
        f64::from(status.dwMemoryLoad).clamp(0.0, 100.0)
    } else {
        0.0
    }
}

#[cfg(windows)]
fn sample_notification_state() -> (bool, bool) {
    use windows_sys::Win32::UI::Shell::SHQueryUserNotificationState;

    let mut state: i32 = 0;
    let hr = unsafe { SHQueryUserNotificationState(&mut state) };
    if hr == 0 {
        classify_user_notification_state(state)
    } else {
        (false, false)
    }
}

#[cfg(windows)]
impl ResourceSignalProbe for WindowsResourceSignalProbe {
    fn sample(&self, now: Timestamp) -> ResourceSignals {
        let on_battery = sample_on_battery();
        let (gaming, presentation) = sample_notification_state();
        let memory_pressure_pct = sample_memory_pressure_pct();
        let cpu_load_pct = self.sample_cpu_pct();
        let storage = self.storage_budget.sample(now);
        ResourceSignals {
            at: now,
            on_battery,
            cpu_load_pct,
            memory_pressure_pct,
            gaming,
            presentation,
            disk_free_bytes: storage.disk_free_bytes,
            projected_monthly_storage_bytes: Some(storage.used_bytes),
        }
    }
}

#[cfg(not(windows))]
struct FallbackResourceSignalProbe;

#[cfg(not(windows))]
impl ResourceSignalProbe for FallbackResourceSignalProbe {
    fn sample(&self, now: Timestamp) -> ResourceSignals {
        ResourceSignals::healthy(now, u64::MAX)
    }
}

pub(crate) fn default_signal_probe(
    storage_budget: Arc<StorageBudgetMonitor>,
) -> Arc<dyn ResourceSignalProbe> {
    #[cfg(windows)]
    {
        Arc::new(WindowsResourceSignalProbe::new(storage_budget))
    }
    #[cfg(not(windows))]
    {
        let _ = storage_budget;
        Arc::new(FallbackResourceSignalProbe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_state_maps_all_windows_values() {
        assert_eq!(classify_user_notification_state(1), (false, false));
        assert_eq!(classify_user_notification_state(2), (true, false));
        assert_eq!(classify_user_notification_state(3), (true, false));
        assert_eq!(classify_user_notification_state(4), (false, true));
        assert_eq!(classify_user_notification_state(5), (false, false));
        assert_eq!(classify_user_notification_state(6), (false, false));
        assert_eq!(classify_user_notification_state(7), (false, false));
        assert_eq!(classify_user_notification_state(99), (false, false));
    }

    #[test]
    fn cpu_load_pct_handles_normal_idle_full_and_zero_deltas() {
        assert_eq!(compute_cpu_load_pct((10, 20, 30), (10, 20, 30)), 0.0);
        // total = 100 kernel (incl. 75 idle) + 0 user => 25% busy.
        assert!((compute_cpu_load_pct((0, 0, 0), (75, 100, 0)) - 25.0).abs() < 1e-6);
        // total = 50 kernel (incl. 0 idle) + 50 user => 100% busy.
        assert!((compute_cpu_load_pct((100, 200, 300), (100, 250, 350)) - 100.0).abs() < 1e-6);
        // Backwards counter saturates cleanly to 0%.
        assert_eq!(compute_cpu_load_pct((100, 200, 300), (50, 150, 250)), 0.0);
    }

    #[cfg(windows)]
    #[test]
    fn windows_signal_probe_returns_bounded_read_only_values() {
        use thendock_core::Clock;
        let temp = tempfile::tempdir().expect("temp dir");
        let budget = Arc::new(StorageBudgetMonitor::new(
            temp.path(),
            &thendock_resource::ResourcePolicy::balanced().budgets,
        ));
        let probe = WindowsResourceSignalProbe::new(budget);
        let first = probe.sample(thendock_core::SystemClock.now());
        let second = probe.sample(thendock_core::SystemClock.now());
        assert!(first.cpu_load_pct.is_finite() && (0.0..=100.0).contains(&first.cpu_load_pct));
        assert!(second.cpu_load_pct.is_finite() && (0.0..=100.0).contains(&second.cpu_load_pct));
        assert!(
            second.memory_pressure_pct.is_finite()
                && (0.0..=100.0).contains(&second.memory_pressure_pct)
        );
        assert!(second.projected_monthly_storage_bytes.is_some());
    }
}
