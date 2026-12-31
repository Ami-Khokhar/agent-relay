use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const CRITICAL_FREE_PERCENT: i64 = 4;
const CRITICAL_SWAP_PERCENT: i64 = 90;
const CRITICAL_SPEED_LIMIT: i64 = 40;
const WARN_FREE_PERCENT: i64 = 12;
const WARN_SWAP_PERCENT: i64 = 70;
const WARN_SPEED_LIMIT: i64 = 75;
const TEMPERATURE_REASON: &str =
    "macOS exposes no unprivileged CPU temperature; powermetrics needs root";
const READER_SILENT_REASON: &str = "the configured temperature reader did not answer";
const TRUSTED_SYSCTL: &[&str] = &["/usr/sbin/sysctl", "/sbin/sysctl", "/bin/sysctl"];
const TRUSTED_PMSET: &[&str] = &["/usr/bin/pmset", "/bin/pmset"];

fn env_first(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
    })
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .ok()
        .filter(|meta| meta.is_file())
        .and_then(|meta| meta.permissions().mode().checked_shr(0))
        .is_some_and(|mode| mode & 0o111 != 0)
}

fn probe_path(env_name: &str, trusted: &[&str]) -> Option<PathBuf> {
    if let Ok(override_path) = std::env::var(env_name) {
        let path = PathBuf::from(&override_path);
        return (path.is_absolute() && executable(&path)).then_some(path);
    }
    trusted
        .iter()
        .map(PathBuf::from)
        .find(|path| executable(path))
}

fn run(path: &Path, args: &[&str]) -> Option<String> {
    let mut child = Command::new(path)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return Some(out);
            }
            Ok(None) if started.elapsed() >= PROBE_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    }
}

fn sysctl(name: &str) -> Option<String> {
    let path = probe_path("AGENT_RELAY_SYSCTL", TRUSTED_SYSCTL)?;
    run(&path, &["-n", name]).map(|text| text.trim().to_string()).filter(|text| !text.is_empty())
}

fn parse_swap(text: &str) -> (Option<i64>, Option<i64>) {
    let re = regex::Regex::new(r"(total|used|free)\s*=\s*([\d.]+)([KMG])").unwrap();
    let mut total = None;
    let mut used = None;
    for cap in re.captures_iter(text) {
        let unit = match &cap[3] {
            "K" => 1024.0,
            "M" => 1024.0 * 1024.0,
            _ => 1024.0 * 1024.0 * 1024.0,
        };
        let value = cap[2].parse::<f64>().ok().map(|n| (n * unit) as i64);
        match &cap[1] {
            "total" => total = value,
            "used" => used = value,
            _ => {}
        }
    }
    (used, total)
}

fn parse_speed_limit(text: &str) -> Option<i64> {
    regex::Regex::new(r"CPU_Speed_Limit\s*=\s*(\d+)")
        .ok()?
        .captures(text)?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

fn temperature_reader() -> Result<Option<Vec<String>>, String> {
    let Some(raw) = env_first(&["AGENT_RELAY_TEMP_READER"]) else {
        return Ok(None);
    };
    let argv: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
    if argv.is_empty()
        || !Path::new(&argv[0]).is_absolute()
        || !executable(Path::new(&argv[0]))
    {
        return Err(
            "AGENT_RELAY_TEMP_READER must start with an absolute path to an executable file".into(),
        );
    }
    Ok(Some(argv))
}

fn parse_temperature(text: &str) -> Option<f64> {
    for line in text.lines() {
        let Ok(sample) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(value) = sample
            .get("temp")
            .and_then(|temp| temp.get("cpu_temp_avg"))
            .and_then(Value::as_f64)
        {
            return Some(value);
        }
    }
    None
}

fn temperature() -> (Option<f64>, Option<String>) {
    match temperature_reader() {
        Err(error) => (None, Some(error)),
        Ok(None) => (None, Some(TEMPERATURE_REASON.into())),
        Ok(Some(argv)) => {
            let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
            match run(Path::new(&argv[0]), &args).and_then(|text| parse_temperature(&text)) {
                Some(value) => (Some(value), None),
                None => (None, Some(READER_SILENT_REASON.into())),
            }
        }
    }
}

pub fn temperature_warn_c() -> Result<Option<f64>, String> {
    let Some(raw) = env_first(&["AGENT_RELAY_TEMP_WARN_C"]) else {
        return Ok(None);
    };
    raw.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Some)
        .ok_or_else(|| "AGENT_RELAY_TEMP_WARN_C must be a finite number".into())
}

pub fn guard_enabled() -> bool {
    match env_first(&["AGENT_RELAY_PRESSURE_GUARD", "A2A_RELAY_PRESSURE_GUARD"]) {
        Some(value) => !matches!(value.to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        None => true,
    }
}

pub fn guard_hold_ms() -> Result<u64, String> {
    for name in ["AGENT_RELAY_PRESSURE_HOLD_MS", "A2A_RELAY_PRESSURE_HOLD_MS"] {
        if let Ok(value) = std::env::var(name) {
            if value.is_empty() {
                continue;
            }
            return value
                .parse::<u64>()
                .map_err(|_| format!("{name} must be a non-negative integer"));
        }
    }
    Ok(30_000)
}

pub fn admit_below() -> Result<&'static str, String> {
    match env_first(&["AGENT_RELAY_ADMIT_BELOW", "A2A_RELAY_ADMIT_BELOW"]) {
        Some(value) => match value.to_ascii_lowercase().as_str() {
            "ok" => Ok("ok"),
            "warn" => Ok("warn"),
            "critical" => Ok("critical"),
            _ => Err("AGENT_RELAY_ADMIT_BELOW must be one of ok, warn or critical".into()),
        },
        None => Ok("critical"),
    }
}

pub fn guard_interval_ms() -> Result<u64, String> {
    for name in ["AGENT_RELAY_PRESSURE_INTERVAL_MS", "A2A_RELAY_PRESSURE_INTERVAL_MS"] {
        if let Ok(value) = std::env::var(name) {
            if value.is_empty() {
                continue;
            }
            return value
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("{name} must be a positive integer"));
        }
    }
    Ok(5_000)
}

pub fn validate_settings() -> Result<(), String> {
    temperature_warn_c()?;
    guard_hold_ms()?;
    guard_interval_ms()?;
    admit_below()?;
    Ok(())
}

pub struct CriticalHold {
    hold_ms: u64,
    readings: Vec<Value>,
    started: Option<Instant>,
}

impl CriticalHold {
    pub fn new(hold_ms: u64) -> Self {
        Self { hold_ms, readings: Vec::new(), started: None }
    }
    pub fn reset(&mut self) {
        self.readings.clear();
        self.started = None;
    }
    pub fn sample(&mut self, reading: Value) {
        if reading["verdict"] != "critical" {
            self.reset();
            return;
        }
        if self.readings.is_empty() {
            self.started = Some(Instant::now());
        }
        self.readings.push(reading);
    }
    pub fn should_stop(&self) -> bool {
        let Some(started) = self.started else { return false };
        if self.hold_ms > 0 && self.readings.len() < 2 {
            return false;
        }
        started.elapsed() >= Duration::from_millis(self.hold_ms)
    }
    pub fn message(&self) -> String {
        let held = self.started.map(|started| started.elapsed().as_secs_f64()).unwrap_or(0.0);
        let decided = self.readings.iter().map(|reading| {
            let reasons = reading["reasons"].as_array().cloned().unwrap_or_default()
                .into_iter().filter_map(|v| v.as_str().map(str::to_string)).collect::<Vec<_>>().join(", ");
            format!("{} {reasons}", reading["sampledAt"].as_str().unwrap_or(""))
        }).collect::<Vec<_>>().join(" | ");
        let count = self.readings.len();
        let plural = if count == 1 { "reading" } else { "readings" };
        format!("device_pressure: critical for {held:.1}s across {count} {plural}; decided by {decided}")
    }
}

pub fn start_guard() {
    if !guard_enabled() {
        return;
    }
    let Ok(hold_ms) = guard_hold_ms() else { return };
    let Ok(interval_ms) = guard_interval_ms() else { return };
    std::thread::spawn(move || {
        let mut hold = CriticalHold::new(hold_ms);
        loop {
            std::thread::sleep(Duration::from_millis(interval_ms));
            if crate::workflows::active_count() == 0 {
                hold.reset();
                continue;
            }
            hold.sample(snapshot());
            if !hold.should_stop() {
                continue;
            }
            let killed = crate::workflows::kill_all(&hold.message());
            hold.reset();
            if !killed.is_empty() {
                eprintln!("relay: device pressure critical: stopped {} workflow run(s)", killed.len());
            }
        }
    });
}

fn verdict_rank(verdict: &str) -> i32 {
    match verdict {
        "ok" => 0,
        "warn" => 1,
        _ => 2,
    }
}

pub(crate) fn exceeds_threshold(reading: &Value, max_pressure: &str) -> bool {
    let verdict = reading["verdict"].as_str().unwrap_or("ok");
    verdict_rank(verdict) > verdict_rank(max_pressure)
}

pub fn snapshot() -> Value {
    let level = match sysctl("vm.memory_pressure").and_then(|text| text.parse::<i64>().ok()) {
        Some(0) => Some("normal"),
        Some(1) => Some("warning"),
        Some(2) => Some("critical"),
        _ => None,
    };
    let free_percent = sysctl("kern.memorystatus_level").and_then(|text| text.parse::<i64>().ok());
    let swap_text = probe_path("AGENT_RELAY_SYSCTL", TRUSTED_SYSCTL)
        .and_then(|path| run(&path, &["-n", "vm.swapusage"]));
    let (used, total) = parse_swap(swap_text.as_deref().unwrap_or(""));
    let speed_limit = probe_path("AGENT_RELAY_PMSET", TRUSTED_PMSET)
        .and_then(|path| run(&path, &["-g", "therm"]))
        .and_then(|text| parse_speed_limit(&text));
    let (temperature, temperature_reason) = temperature();
    let temp_warn = temperature_warn_c().ok().flatten();
    let swap_percent = match (used, total) {
        (Some(used), Some(total)) if total > 0 => Some(((used * 100) as f64 / total as f64).round() as i64),
        _ => None,
    };

    let mut critical = Vec::new();
    let mut warn = Vec::new();
    match level {
        Some("critical") => critical.push("the kernel reports critical memory pressure".into()),
        Some("warning") => warn.push("the kernel reports memory pressure warning".into()),
        _ => {}
    }
    if let Some(free) = free_percent {
        if free < CRITICAL_FREE_PERCENT {
            critical.push(format!("{free}% of memory is free"));
        } else if free < WARN_FREE_PERCENT {
            warn.push(format!("{free}% of memory is free"));
        }
    }
    if let Some(swap) = swap_percent {
        if swap >= CRITICAL_SWAP_PERCENT {
            critical.push(format!("swap is {swap}% used"));
        } else if swap >= WARN_SWAP_PERCENT {
            warn.push(format!("swap is {swap}% used"));
        }
    }
    if let Some(speed) = speed_limit {
        if speed < CRITICAL_SPEED_LIMIT {
            critical.push(format!("CPU is throttled to {speed}% of its speed"));
        } else if speed < WARN_SPEED_LIMIT {
            warn.push(format!("CPU is throttled to {speed}% of its speed"));
        }
    }
    if let (Some(temp), Some(limit)) = (temperature, temp_warn) {
        if temp >= limit {
            warn.push(format!("CPU temperature is {temp}C"));
        }
    }
    let verdict = if !critical.is_empty() {
        "critical"
    } else if !warn.is_empty() {
        "warn"
    } else {
        "ok"
    };
    json!({
        "verdict": verdict,
        "reasons": if critical.is_empty() { warn } else { critical },
        "admitBelow": admit_below().unwrap_or("critical"),
        "memory": {"pressureLevel": level, "freePercent": free_percent},
        "swap": {"usedBytes": used, "totalBytes": total, "usedPercent": swap_percent},
        "thermal": {"speedLimitPercent": speed_limit},
        "temperatureC": temperature,
        "temperatureReason": temperature_reason,
        "sampledAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "guard": {
            "enabled": guard_enabled(),
            "stopsAt": "critical",
            "holdMs": guard_hold_ms().unwrap_or(30_000),
        },
    })
}

pub fn should_refuse(reading: &Value) -> Option<Value> {
    let verdict = reading["verdict"].as_str().unwrap_or("ok");
    let admit = reading["admitBelow"].as_str().unwrap_or("critical");
    if verdict_rank(verdict) < verdict_rank(admit) {
        return None;
    }
    let reasons = reading["reasons"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect::<Vec<_>>();
    let message = if reasons.is_empty() {
        format!(
            "The admission line (AGENT_RELAY_ADMIT_BELOW or A2A_RELAY_ADMIT_BELOW) is {admit}, so no workflow starts while the verdict is {verdict}; raise it to warn or critical to admit work. GET /v1/pressure shows the current reading."
        )
    } else {
        format!(
            "This machine is under {verdict} pressure, so no workflow was started: {}. Address the readings above and retry; GET /v1/pressure shows the current reading.",
            reasons.join("; ")
        )
    };
    Some(json!({"error":"device_pressure","message":message,"pressure":reading}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")] // macOS has these probes, so this would read the real machine
    fn linux_snapshot_reports_absent_probes_as_ok() {
        let reading = snapshot();
        assert_eq!(reading["verdict"], "ok");
        assert_eq!(reading["admitBelow"], "critical");
        assert!(reading["memory"]["pressureLevel"].is_null());
        assert_eq!(reading["guard"]["stopsAt"], "critical");
    }

    #[test]
    fn critical_hold_requires_two_readings_unless_hold_is_zero() {
        let reading = json!({"verdict":"critical","reasons":["the kernel reports critical memory pressure"],"sampledAt":"now"});
        let mut hold = CriticalHold::new(0);
        hold.sample(reading.clone());
        assert!(hold.should_stop());
        let mut hold = CriticalHold::new(10_000);
        hold.sample(reading.clone());
        assert!(!hold.should_stop());
        hold.sample(reading);
        assert!(!hold.should_stop());
        hold.sample(json!({"verdict":"ok"}));
        assert!(!hold.should_stop());
    }

    #[test]
    fn swap_and_thermal_parsers_read_python_fixture_text() {
        let (used, total) = parse_swap("total = 2048.00M  used = 100.00M  free = 1948.00M  (encrypted)");
        assert_eq!(used, Some(100 * 1024 * 1024));
        assert_eq!(total, Some(2048 * 1024 * 1024));
        assert_eq!(parse_speed_limit("CPU_Speed_Limit\t= 40"), Some(40));
        assert_eq!(parse_speed_limit("Note: No thermal warning level has been recorded"), None);
    }
}
