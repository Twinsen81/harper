//! Low-frequency macOS resource samples. No command-line arguments or environment values
//! are collected. CPU is measured over the sample interval, with 100% meaning one core.

use std::collections::{BTreeSet, HashMap};
use std::mem::MaybeUninit;
use std::process::Command;
use std::time::Instant;

use serde::Serialize;
use serde_json::{Value, json};

#[derive(Default, Clone, Serialize)]
pub struct RequestActivity {
    queued: u64,
    started: u64,
    finished: u64,
    active: BTreeSet<u64>,
}

impl RequestActivity {
    pub fn observe(&mut self, stage: &str, data: &Value) {
        let Some(id) = data.get("request_id").and_then(Value::as_u64) else {
            return;
        };
        match stage {
            "request_queued" => self.queued += 1,
            "request_started" => {
                self.started += 1;
                self.active.insert(id);
            }
            "request_finished" | "request_failed" => {
                self.finished += 1;
                self.active.remove(&id);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct Process {
    pid: i32,
    parent: i32,
    executable: String,
    group: String,
    cpu_seconds: f64,
    cpu_percent: Option<f64>,
    start_ticks: Option<u64>,
    resident_bytes: Option<u64>,
    footprint_bytes: Option<u64>,
    pageins: Option<u64>,
}

#[derive(Default)]
pub struct ResourceSampler {
    previous: Option<(Instant, HashMap<i32, Process>, RequestActivity)>,
}

impl ResourceSampler {
    pub fn reset(&mut self) {
        self.previous = None;
    }

    pub fn sample(&mut self, activity: RequestActivity) -> Result<Value, String> {
        let sampling = Instant::now();
        let output = Command::new("/bin/ps")
            .args(["-axo", "pid=,ppid=,time=,comm="])
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err("process inventory failed".to_owned());
        }
        let now = Instant::now();
        let interval = self
            .previous
            .as_ref()
            .map(|(at, _, _)| now.duration_since(*at).as_secs_f64());
        let mut processes = process_inventory(&String::from_utf8_lossy(&output.stdout));
        assign_groups(&mut processes);
        processes.retain(|process| !process.group.is_empty());
        for process in &mut processes {
            fill_memory(process);
            if let Some((_, previous, _)) = &self.previous
                && let Some(old) = previous.get(&process.pid)
                && old.start_ticks.is_some()
                && old.start_ticks == process.start_ticks
            {
                process.cpu_percent = cpu_percent(
                    old.cpu_seconds,
                    process.cpu_seconds,
                    interval.unwrap_or(0.0),
                );
            }
        }
        let system = system_sample();
        let logical_cpus = system["logical_cpus"].as_u64().filter(|cores| *cores > 0);
        let groups: Vec<Value> = ["harper", "lm_studio"].into_iter().map(|group| {
            let members: Vec<_> = processes.iter().filter(|process| process.group == group).collect();
            let cpu: f64 = members.iter().filter_map(|process| process.cpu_percent).sum();
            json!({"group": group, "processes": members.len(), "cpu_percent": cpu,
                "cpu_host_percent": logical_cpus.map(|cores| cpu / cores as f64),
                "cpu_samples": members.iter().filter(|process| process.cpu_percent.is_some()).count(),
                "memory_samples": members.iter().filter(|process| process.footprint_bytes.is_some()).count(),
                "resident_bytes": members.iter().filter_map(|process| process.resident_bytes).sum::<u64>(),
                "footprint_bytes": members.iter().filter_map(|process| process.footprint_bytes).sum::<u64>(),
            })
        }).collect();
        let (starts, finishes, was_active) =
            self.previous.as_ref().map_or((0, 0, false), |(_, _, old)| {
                (
                    activity.started.saturating_sub(old.started),
                    activity.finished.saturating_sub(old.finished),
                    !old.active.is_empty(),
                )
            });
        let value = json!({"interval_seconds": interval, "sampling_us": sampling.elapsed().as_micros(),
            "request_activity": activity, "requests_started_since_sample": starts,
            "requests_finished_since_sample": finishes,
            "request_window": was_active || !activity.active.is_empty() || starts > 0 || finishes > 0,
            "system": system, "groups": groups, "processes": processes,
        });
        self.previous = Some((
            now,
            processes
                .into_iter()
                .map(|process| (process.pid, process))
                .collect(),
            activity,
        ));
        Ok(value)
    }
}

fn cpu_percent(old: f64, new: f64, seconds: f64) -> Option<f64> {
    (seconds > 0.0 && new >= old).then(|| (new - old) / seconds * 100.0)
}

/// ps TIME can be MM:SS.cc, HH:MM:SS.cc or DD-HH:MM:SS.cc.
fn cpu_seconds(text: &str) -> Option<f64> {
    let (days, clock) = text
        .split_once('-')
        .map_or(Some((0.0, text)), |(days, clock)| {
            Some((days.parse::<f64>().ok()?, clock))
        })?;
    let mut seconds = 0.0;
    for component in clock.split(':') {
        seconds = seconds * 60.0 + component.parse::<f64>().ok()?;
    }
    Some(days * 86400.0 + seconds)
}

fn process_inventory(output: &str) -> Vec<Process> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            let cpu_seconds = cpu_seconds(fields.next()?)?;
            let executable = fields.collect::<Vec<_>>().join(" ");
            (!executable.is_empty()).then_some(Process {
                pid,
                parent,
                executable,
                group: String::new(),
                cpu_seconds,
                cpu_percent: None,
                start_ticks: None,
                resident_bytes: None,
                footprint_bytes: None,
                pageins: None,
            })
        })
        .collect()
}

fn assign_groups(processes: &mut [Process]) {
    for process in processes.iter_mut() {
        if process.pid == std::process::id() as i32
            || process.executable == "/Applications/Harper.app/Contents/MacOS/harper-desktop"
        {
            process.group = "harper".to_owned();
        } else if process.executable.contains("/LM Studio.app/")
            || process.executable.contains("/.lmstudio/")
            || process.executable.ends_with("/llmster")
        {
            process.group = "lm_studio".to_owned();
        }
    }
    loop {
        let known: HashMap<_, _> = processes
            .iter()
            .filter(|process| !process.group.is_empty())
            .map(|process| (process.pid, process.group.clone()))
            .collect();
        let mut changed = false;
        for process in processes
            .iter_mut()
            .filter(|process| process.group.is_empty())
        {
            if let Some(group) = known.get(&process.parent) {
                process.group = group.clone();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Do not count the short-lived inventory process as Harper's own resident memory.
    for process in processes
        .iter_mut()
        .filter(|process| process.executable == "/bin/ps")
    {
        process.group.clear();
    }
}

fn fill_memory(process: &mut Process) {
    let mut info = MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // The SDK's rusage_info_t is void*. The API writes the selected version of the struct
    // into the caller's buffer; no task port or elevated permission is requested.
    let result = unsafe {
        libc::proc_pid_rusage(process.pid, libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast())
    };
    if result == 0 {
        let info = unsafe { info.assume_init() };
        process.start_ticks = Some(info.ri_proc_start_abstime);
        process.resident_bytes = Some(info.ri_resident_size);
        process.footprint_bytes = Some(info.ri_phys_footprint);
        process.pageins = Some(info.ri_pageins);
    }
}

fn memory_bytes(text: &str) -> Option<u64> {
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let number: f64 = text[..split].parse().ok()?;
    let factor = match text[split..].chars().next() {
        Some('K') => 1024.0,
        Some('M') => 1024.0_f64.powi(2),
        Some('G') => 1024.0_f64.powi(3),
        Some('T') => 1024.0_f64.powi(4),
        _ => 1.0,
    };
    Some((number * factor) as u64)
}

fn parse_system(output: &str) -> Value {
    let values: HashMap<_, _> = output
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key, value.trim()))
        .collect();
    let integer = |key| values.get(key).and_then(|value| value.parse::<u64>().ok());
    let swap = values
        .get("vm.swapusage")
        .and_then(|value| value.split_once("used ="))
        .and_then(|(_, value)| value.split_whitespace().next())
        .and_then(memory_bytes);
    let load: Vec<f64> = values
        .get("vm.loadavg")
        .into_iter()
        .flat_map(|value| value.split_whitespace())
        .filter_map(|part| part.parse().ok())
        .collect();
    json!({"physical_memory_bytes": integer("hw.memsize"), "logical_cpus": integer("hw.logicalcpu"),
        "memory_pressure_level": integer("kern.memorystatus_vm_pressure_level"), "swap_used_bytes": swap, "load_average": load})
}

fn system_sample() -> Value {
    match Command::new("/usr/sbin/sysctl")
        .args([
            "hw.memsize",
            "hw.logicalcpu",
            "vm.swapusage",
            "kern.memorystatus_vm_pressure_level",
            "vm.loadavg",
        ])
        .output()
    {
        Ok(output) => parse_system(&String::from_utf8_lossy(&output.stdout)),
        Err(error) => json!({"error": error.to_string()}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_time_and_multicore_percentages_use_sample_intervals() {
        assert_eq!(cpu_seconds("1:24.90"), Some(84.9));
        assert_eq!(cpu_seconds("01:02:03.5"), Some(3723.5));
        assert_eq!(cpu_seconds("2-01:02:03"), Some(176523.0));
        assert_eq!(cpu_seconds("bad"), None);
        assert_eq!(cpu_percent(10.0, 12.0, 1.0), Some(200.0));
        assert_eq!(cpu_percent(12.0, 10.0, 1.0), None);
        assert_eq!(cpu_percent(10.0, 10.0, 0.0), None);
    }

    #[test]
    fn model_worker_children_are_included_but_other_apps_are_not() {
        let mut processes = process_inventory(
            "10 1 1:00.01 /Applications/LM Studio.app/Contents/MacOS/LM Studio\n11 10 0:03.5 /custom/engine\n12 11 0:00.10 /custom/python\n13 1 4:00.0 /Applications/Other.app/binary",
        );
        assign_groups(&mut processes);
        assert_eq!(
            processes
                .iter()
                .filter(|process| process.group == "lm_studio")
                .count(),
            3
        );
        assert!(processes[3].group.is_empty());
    }

    #[test]
    fn memory_pressure_swap_and_core_count_are_parsed() {
        let value = parse_system(
            "hw.memsize: 51539607552\nhw.logicalcpu: 18\nvm.swapusage: total = 31744.00M used = 1024.00M free = 30720.00M\nkern.memorystatus_vm_pressure_level: 2\nvm.loadavg: { 10.25 20.5 30.75 }",
        );
        assert_eq!(value["swap_used_bytes"], 1073741824_u64);
        assert_eq!(value["memory_pressure_level"], 2);
        assert_eq!(value["logical_cpus"], 18);
        assert_eq!(value["load_average"][0], 10.25);
    }

    #[test]
    fn activity_survives_unknown_finishes_and_pairs_known_requests() {
        let mut activity = RequestActivity::default();
        activity.observe("request_started", &json!({"request_id": 2}));
        activity.observe("request_failed", &json!({"request_id": 1}));
        assert!(activity.active.contains(&2));
        activity.observe("request_finished", &json!({"request_id": 2}));
        assert!(activity.active.is_empty());
    }

    #[test]
    fn live_sample_includes_a_readable_own_process_footprint() {
        let mut sampler = ResourceSampler::default();
        let value = sampler.sample(RequestActivity::default()).unwrap();
        let own = value["processes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|process| process["pid"] == std::process::id())
            .unwrap();
        assert!(own["footprint_bytes"].as_u64().unwrap() > 0);
        assert!(own["cpu_percent"].is_null());
        sampler.reset();
        assert!(sampler.previous.is_none());
    }
}
