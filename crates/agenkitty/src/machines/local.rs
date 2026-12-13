//! Local computer (`here`) hardware summary and battery/power state detection.
//!
//! Linux reads `/sys/class/power_supply`; macOS reads `pmset -g batt`. Both
//! parsers are pure functions covered by unit tests on recorded outputs.

use std::fs;
use std::path::Path;
use std::process::Command;

use agenkitty_core::{LocalPowerState, format_cores, format_memory, format_storage};

/// Hardware and power summary of this computer (`here`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalMachineInfo {
    /// Short label shown beside `this computer` (e.g. `laptop`, `workstation`, or hostname).
    pub host_label: String,
    pub cores: u32,
    pub memory_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    pub power: LocalPowerState,
}

impl LocalMachineInfo {
    /// Compact hardware summary matching Board Step A:
    /// `8 cores · 16 GB · 38 GB free`.
    pub fn summary(&self) -> String {
        let mut parts = vec![format_cores(self.cores)];
        if let Some(memory) = self.memory_bytes {
            parts.push(format_memory(memory));
        }
        if let Some(disk) = self.disk_free_bytes {
            parts.push(format!("{} free", format_storage(disk)));
        }
        parts.join(" · ")
    }
}

/// Source of this computer's power state, behind a trait so planner logic can
/// be tested without reading host hardware.
pub trait PowerReader: Send + Sync {
    fn power_state(&self) -> LocalPowerState;
}

/// Reads this computer's power state from the OS (`/sys/class/power_supply` on
/// Linux, `pmset -g batt` on macOS).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemPowerReader;

impl PowerReader for SystemPowerReader {
    fn power_state(&self) -> LocalPowerState {
        read_system_power_state()
    }
}

/// Probe this computer's specs and power state (read-only).
pub fn probe_local_machine(workspace: &Path) -> LocalMachineInfo {
    let cores = std::thread::available_parallelism()
        .map(|count| u32::try_from(count.get()).unwrap_or(u32::MAX))
        .unwrap_or(1);
    let memory_bytes = read_local_memory_bytes();
    let disk_free_bytes = read_free_disk_bytes(workspace);
    let power = read_system_power_state();
    let host_label = read_local_host_label(power);

    LocalMachineInfo {
        host_label,
        cores,
        memory_bytes,
        disk_free_bytes,
        power,
    }
}

/// Parse power supplies found under `/sys/class/power_supply`.
///
/// Each entry is `(supply_type, online_or_status)` where:
/// - `Mains` supplies report `online` (`"1"` = plugged in, `"0"` = unplugged)
/// - `Battery` supplies report `status` (`"Discharging"`, `"Charging"`, `"Full"`, `"Not charging"`)
pub fn parse_linux_power_supplies(
    entries: &[(&str, Option<&str>, Option<&str>)],
) -> LocalPowerState {
    let mut saw_mains_online = false;
    let mut saw_mains_offline = false;
    let mut saw_battery_discharging = false;
    let mut saw_battery_plugged = false;

    for &(kind, online, status) in entries {
        let kind = kind.trim();
        if kind.eq_ignore_ascii_case("Mains") || kind.eq_ignore_ascii_case("USB") {
            match online.map(str::trim) {
                Some("1") => saw_mains_online = true,
                Some("0") => saw_mains_offline = true,
                _ => {}
            }
        } else if kind.eq_ignore_ascii_case("Battery") {
            match status.map(str::trim) {
                Some(s) if s.eq_ignore_ascii_case("Discharging") => {
                    saw_battery_discharging = true;
                }
                Some(s)
                    if s.eq_ignore_ascii_case("Charging")
                        || s.eq_ignore_ascii_case("Full")
                        || s.eq_ignore_ascii_case("Not charging") =>
                {
                    saw_battery_plugged = true;
                }
                _ => {}
            }
        }
    }

    if saw_battery_discharging {
        LocalPowerState::OnBattery
    } else if saw_mains_online || saw_battery_plugged {
        LocalPowerState::OnPower
    } else if saw_mains_offline {
        LocalPowerState::OnBattery
    } else {
        LocalPowerState::Unknown
    }
}

/// Parse the output of macOS `pmset -g batt`.
pub fn parse_macos_pmset(output: &str) -> LocalPowerState {
    let lower = output.to_ascii_lowercase();
    if lower.contains("battery power") {
        LocalPowerState::OnBattery
    } else if lower.contains("ac power") {
        LocalPowerState::OnPower
    } else {
        LocalPowerState::Unknown
    }
}

/// Read Linux `/sys/class/power_supply` directory.
pub fn read_linux_power_supply_dir(dir: &Path) -> LocalPowerState {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return LocalPowerState::Unknown;
    };
    let mut owned: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(kind) = fs::read_to_string(path.join("type")) else {
            continue;
        };
        // A wireless mouse or headset reports its own battery with scope
        // `Device`; only the computer's supplies say how it is powered.
        if fs::read_to_string(path.join("scope"))
            .is_ok_and(|scope| scope.trim().eq_ignore_ascii_case("Device"))
        {
            continue;
        }
        let online = fs::read_to_string(path.join("online")).ok();
        let status = fs::read_to_string(path.join("status")).ok();
        owned.push((kind, online, status));
    }
    let refs: Vec<(&str, Option<&str>, Option<&str>)> = owned
        .iter()
        .map(|(k, o, s)| (k.as_str(), o.as_deref(), s.as_deref()))
        .collect();
    parse_linux_power_supplies(&refs)
}

fn read_system_power_state() -> LocalPowerState {
    #[cfg(target_os = "linux")]
    {
        read_linux_power_supply_dir(Path::new("/sys/class/power_supply"))
    }
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("/usr/bin/pmset")
            .args(["-g", "batt"])
            .env_clear()
            .output();
        match output {
            Ok(out) if out.status.success() => {
                parse_macos_pmset(&String::from_utf8_lossy(&out.stdout))
            }
            _ => LocalPowerState::Unknown,
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        LocalPowerState::Unknown
    }
}

fn read_local_host_label(power: LocalPowerState) -> String {
    if let Ok(name) = fs::read_to_string("/etc/hostname") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Ok(output) = Command::new("hostname").env_clear().output()
        && output.status.success()
    {
        let trimmed = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !trimmed.is_empty() {
            return trimmed.split('.').next().unwrap_or(&trimmed).to_owned();
        }
    }
    match power {
        LocalPowerState::OnBattery => "laptop".to_owned(),
        LocalPowerState::OnPower | LocalPowerState::Unknown => "local".to_owned(),
    }
}

fn read_local_memory_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = fs::read_to_string("/proc/meminfo").ok()?;
        parse_proc_meminfo_bytes(&text)
    }
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.memsize"])
            .env_clear()
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_meminfo_bytes(text: &str) -> Option<u64> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return kb.checked_mul(1024);
        }
    }
    None
}

fn read_free_disk_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let check_path = if path.exists() { path } else { Path::new(".") };
        let stat = rustix::fs::statvfs(check_path).ok()?;
        Some(stat.f_bavail.saturating_mul(stat.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_power_supply_states() {
        assert_eq!(
            parse_linux_power_supplies(&[
                ("Mains", Some("0\n"), None),
                ("Battery", None, Some("Discharging\n")),
            ]),
            LocalPowerState::OnBattery
        );
        assert_eq!(
            parse_linux_power_supplies(&[
                ("Mains", Some("1\n"), None),
                ("Battery", None, Some("Charging\n")),
            ]),
            LocalPowerState::OnPower
        );
        assert_eq!(
            parse_linux_power_supplies(&[("Mains", Some("1\n"), None)]),
            LocalPowerState::OnPower
        );
        assert_eq!(parse_linux_power_supplies(&[]), LocalPowerState::Unknown);
    }

    #[test]
    fn reads_linux_power_supply_fixture_directory() {
        let dir = tempfile::tempdir().unwrap();
        let ac = dir.path().join("AC");
        let bat = dir.path().join("BAT0");
        fs::create_dir_all(&ac).unwrap();
        fs::create_dir_all(&bat).unwrap();
        fs::write(ac.join("type"), "Mains\n").unwrap();
        fs::write(ac.join("online"), "0\n").unwrap();
        fs::write(bat.join("type"), "Battery\n").unwrap();
        fs::write(bat.join("status"), "Discharging\n").unwrap();
        assert_eq!(
            read_linux_power_supply_dir(dir.path()),
            LocalPowerState::OnBattery
        );
    }

    #[test]
    fn a_wireless_mouse_battery_does_not_put_a_desktop_on_battery() {
        let dir = tempfile::tempdir().unwrap();
        let ac = dir.path().join("AC");
        let mouse = dir.path().join("hidpp_battery_0");
        fs::create_dir_all(&ac).unwrap();
        fs::create_dir_all(&mouse).unwrap();
        fs::write(ac.join("type"), "Mains\n").unwrap();
        fs::write(ac.join("online"), "1\n").unwrap();
        fs::write(mouse.join("type"), "Battery\n").unwrap();
        fs::write(mouse.join("scope"), "Device\n").unwrap();
        fs::write(mouse.join("status"), "Discharging\n").unwrap();
        assert_eq!(
            read_linux_power_supply_dir(dir.path()),
            LocalPowerState::OnPower
        );
    }

    #[test]
    fn parses_macos_pmset_outputs() {
        let on_batt = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=123)\t82%; discharging; 5:10 remaining\n";
        assert_eq!(parse_macos_pmset(on_batt), LocalPowerState::OnBattery);

        let on_ac = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=123)\t100%; charged; 0:00 remaining\n";
        assert_eq!(parse_macos_pmset(on_ac), LocalPowerState::OnPower);

        assert_eq!(parse_macos_pmset(""), LocalPowerState::Unknown);
    }

    #[test]
    fn parses_proc_meminfo_and_formats_local_summary() {
        let meminfo = "MemTotal:       16777216 kB\nMemFree:         4000000 kB\n";
        let bytes = parse_proc_meminfo_bytes(meminfo).unwrap();
        assert_eq!(bytes, 16 * 1024 * 1024 * 1024);

        let info = LocalMachineInfo {
            host_label: "laptop".to_owned(),
            cores: 8,
            memory_bytes: Some(bytes),
            disk_free_bytes: Some(38 * 1024 * 1024 * 1024),
            power: LocalPowerState::OnPower,
        };
        assert_eq!(info.summary(), "8 cores · 16 GB · 38 GB free");
    }
}
