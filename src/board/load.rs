//! How busy the processor is, for measurements.

use std::collections::HashMap;
use std::ffi::CStr;

use esp_idf_svc::sys::*;

/// Running times of all tasks (microseconds) at one moment.
pub struct Load {
    time: i64,
    idle: [u32; 2],
    tasks: HashMap<u32, (String, u32)>,
}

impl Load {
    pub fn now() -> Self {
        // A few more, in case tasks are started in the meantime.
        let room = unsafe { uxTaskGetNumberOfTasks() } as usize + 8;
        let mut list: Vec<TaskStatus_t> = Vec::with_capacity(room);
        let mut total = 0;
        unsafe {
            let count = uxTaskGetSystemState(list.as_mut_ptr(), room as u32, &mut total);
            // SAFETY: the function has filled this many.
            list.set_len(count as usize);
        }
        let tasks = list.iter().map(|task| {
            let name = unsafe { CStr::from_ptr(task.pcTaskName) };
            let name = name.to_string_lossy().into_owned();
            (task.xTaskNumber, (name, task.ulRunTimeCounter))
        });
        Self {
            time: unsafe { esp_timer_get_time() },
            idle: [0, 1].map(|core| unsafe { ulTaskGetIdleRunTimeCounterForCore(core) }),
            tasks: tasks.collect(),
        }
    }

    /// Per cent of one core: both cores, then the busiest tasks.
    pub fn since(&self, before: &Self) -> String {
        let period = (self.time - before.time).max(1) as f32;
        let percent = |now: u32, before: u32| now.wrapping_sub(before) as f32 * 100.0 / period;
        let cores = [0, 1].map(|i| 100.0 - percent(self.idle[i], before.idle[i]));
        let mut tasks: Vec<(&str, f32)> = self
            .tasks
            .iter()
            .filter(|(_, (name, _))| !name.starts_with("IDLE"))
            .map(|(id, (name, time))| {
                let old = before.tasks.get(id).map_or(0, |(_, time)| *time);
                (name.as_str(), percent(*time, old))
            })
            .collect();
        tasks.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut line = format!("cores {:.0} % and {:.0} %", cores[0], cores[1]);
        for (name, percent) in tasks.iter().take(7) {
            line += &format!(", {name} {percent:.1}");
        }
        line
    }
}
