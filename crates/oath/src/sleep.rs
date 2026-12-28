//! `host:local.power=sleep` (R84): suspend to RAM and return on wake.
//! Before it sleeps, each keyboard and mouse is armed to wake the machine,
//! and put back as it was after (`net:net0.wake` arms the NIC, and the
//! power button always wakes it),
//! and NVIDIA's driver is suspended through its own interface, the only
//! way it keeps video memory (`NVreg_PreserveVideoMemoryAllocations=1`,
//! PID 1's default). After the wake, or when the kernel refuses, the
//! driver resumes.

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use oath_core::zram::{mem_available_bytes, mem_total_bytes, GIB, MIB};
use oath_core::{now_rfc3339, tel, Error, Result, Slept};
use serde_json::json;

const STATE: &str = "/sys/power/state";
const MEM_SLEEP: &str = "/sys/power/mem_sleep";
/// NVIDIA's closed modules take no kernel suspend notifiers, so whoever
/// suspends writes `suspend` here first and `resume` after (its README,
/// "Configuring Power Management Support").
const NVIDIA: &str = "/proc/driver/nvidia/suspend";
const NVIDIA_PARAMS: &str = "/proc/driver/nvidia/params";
const NVIDIA_SMI: &str = "/bin/nvidia-smi";
const NVIDIA_SMI_TIMEOUT: Duration = Duration::from_secs(2);

pub fn sleep() -> Result<Slept> {
    let sys = Path::new("/sys");
    let states = fs::read_to_string(STATE).unwrap_or_default();
    if !states.split_whitespace().any(|s| s == "mem") {
        return Err(Error::hint(
            format!("this machine offers no sleep: {STATE} is {:?}", states.trim()),
            format!("cat {STATE}"),
        ));
    }
    let state = chosen(&fs::read_to_string(MEM_SLEEP).unwrap_or_default());
    let nvidia = Path::new(NVIDIA).exists();
    if nvidia {
        preflight_nvidia_sleep()?;
    }
    let (armed, was) = arm_inputs(sys);
    let mut wake: Vec<String> = Vec::new();
    for (_, label) in &armed {
        if !wake.contains(label) {
            wake.push(label.clone());
        }
    }
    let net0 = fs::canonicalize(sys.join("class/net/net0/device")).ok();
    if net0.as_ref().is_some_and(|d| enabled(d)) {
        wake.push("net0".into());
    }
    let before = wake_counts(sys);
    if nvidia {
        if let Err(e) = fs::write(NVIDIA, "suspend") {
            let _ = fs::write(NVIDIA, "resume");
            disarm(&was);
            return Err(Error::hint(
                format!("could not sleep: NVIDIA's driver would not suspend ({e})"),
                "sudo dmesg | tail -n 30",
            ));
        }
    }
    let at = now_rfc3339();
    tel("oath", "sleep", json!({ "state": state, "wake": wake }));
    // Blocks until the machine wakes, or fails with no sleep.
    let slept = fs::write(STATE, "mem");
    let woke = now_rfc3339();
    let resumed = if nvidia { fs::write(NVIDIA, "resume") } else { Ok(()) };
    // Armed only for this sleep: left on, a USB controller can let a mouse
    // power the machine on after a later halt.
    disarm(&was);
    let mut woken_by: Vec<String> = Vec::new();
    for (dev, name, n) in wake_counts(sys) {
        let was = before.iter().find(|(d, w, _)| *d == dev && *w == name).map_or(0, |b| b.2);
        if n <= was {
            continue;
        }
        let label = if net0.as_ref() == Some(&dev) {
            "net0".to_string()
        } else {
            armed.iter().find(|(d, _)| *d == dev).map_or(name, |(_, l)| l.clone())
        };
        if !woken_by.contains(&label) {
            woken_by.push(label);
        }
    }
    tel(
        "oath",
        "woke",
        json!({ "ok": slept.is_ok(), "err": slept.as_ref().err().map(|e| e.to_string()), "woken_by": woken_by }),
    );
    if let Err(e) = slept {
        return Err(Error::hint(
            format!(
                "could not sleep: the kernel refused ({e}): a device would not suspend, or a \
                 wake came first"
            ),
            "sudo dmesg | tail -n 30",
        ));
    }
    if let Err(e) = resumed {
        return Err(Error::hint(
            format!("woke at {woke}, but NVIDIA's driver would not resume ({e})"),
            "sudo dmesg | tail -n 30",
        ));
    }
    Ok(Slept { state, at, woke, wake, woken_by })
}

/// Preflight NVIDIA suspend (R84): with `PreserveVideoMemoryAllocations=1`,
/// NVIDIA copies used VRAM into its backing directory (`/tmp` by default, a
/// tmpfs). Refuse cleanly before arming devices or suspending when either the
/// backing filesystem or `MemAvailable` (for tmpfs) lacks room for used VRAM
/// plus a safety margin, so suspend does not trip `svc:oom` mid-sleep.
/// Fails open with a warning/telemetry if `nvidia-smi` is missing, malformed,
/// or times out.
fn preflight_nvidia_sleep() -> Result<()> {
    let vram_used = match query_nvidia_vram_used() {
        Ok(b) => b,
        Err(why) => {
            eprintln!("oath: sleep preflight skipped: {why}");
            tel("oath", "sleep_preflight", json!({ "ok": true, "skipped": why }));
            return Ok(());
        }
    };
    let backing = fs::read_to_string(NVIDIA_PARAMS)
        .ok()
        .and_then(|s| nvidia_temp_path(&s))
        .unwrap_or_else(|| "/tmp".to_string());
    let (fs_avail, is_tmpfs) = match fs_space(&backing) {
        Ok(v) => v,
        Err(why) => {
            eprintln!("oath: sleep preflight skipped: {backing}: {why}");
            tel("oath", "sleep_preflight", json!({ "ok": true, "skipped": why }));
            return Ok(());
        }
    };
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let (Some(mem_total), Some(mem_avail)) =
        (mem_total_bytes(&meminfo), mem_available_bytes(&meminfo))
    else {
        return Ok(());
    };
    check_nvidia_headroom(&backing, vram_used, fs_avail, is_tmpfs, mem_total, mem_avail)
}

fn check_nvidia_headroom(
    backing: &str,
    vram_used: u64,
    fs_avail: u64,
    is_tmpfs: bool,
    mem_total: u64,
    mem_avail: u64,
) -> Result<()> {
    let margin = (mem_total / 20).clamp(256 * MIB, 2 * GIB);
    let needed = vram_used.saturating_add(margin);
    if fs_avail < needed {
        tel(
            "oath",
            "sleep_preflight",
            json!({
                "ok": false,
                "reason": "backing_fs",
                "backing": backing,
                "vram_used": vram_used,
                "needed": needed,
                "fs_avail": fs_avail,
            }),
        );
        return Err(Error::hint(
            format!(
                "could not sleep: NVIDIA needs {} MiB in {backing} to preserve {} MiB of GPU \
                 memory (with {} MiB margin), but only {} MiB is free",
                needed / MIB,
                vram_used / MIB,
                margin / MIB,
                fs_avail / MIB,
            ),
            "close GPU-heavy apps or free space in the backing directory, then try again",
        ));
    }
    if is_tmpfs && mem_avail < needed {
        tel(
            "oath",
            "sleep_preflight",
            json!({
                "ok": false,
                "reason": "mem_available",
                "backing": backing,
                "vram_used": vram_used,
                "needed": needed,
                "mem_avail": mem_avail,
            }),
        );
        return Err(Error::hint(
            format!(
                "could not sleep: NVIDIA needs {} MiB of RAM for {backing} (tmpfs) to preserve \
                 {} MiB of GPU memory (with {} MiB margin), but only {} MiB is available",
                needed / MIB,
                vram_used / MIB,
                margin / MIB,
                mem_avail / MIB,
            ),
            "close GPU-heavy or memory-heavy apps, then try again",
        ));
    }
    Ok(())
}

/// Extract `TemporaryFilePath` from `/proc/driver/nvidia/params` when set.
fn nvidia_temp_path(params: &str) -> Option<String> {
    for line in params.lines() {
        let Some(rest) = line.strip_prefix("TemporaryFilePath:") else { continue };
        let val = rest.trim().trim_matches('"');
        if !val.is_empty() && val != "(null)" {
            return Some(val.to_string());
        }
    }
    None
}

/// Parse `nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits`
/// (one integer MiB per GPU) into total bytes.
fn parse_nvidia_vram_mib(out: &str) -> std::result::Result<u64, String> {
    let mut total_mib: u64 = 0;
    let mut count = 0usize;
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mib: u64 = line
            .parse()
            .map_err(|_| format!("unexpected nvidia-smi memory.used line {line:?}"))?;
        total_mib = total_mib.checked_add(mib).ok_or_else(|| "VRAM sum overflow".to_string())?;
        count += 1;
    }
    if count == 0 {
        return Err("nvidia-smi reported no GPUs".into());
    }
    total_mib.checked_mul(MIB).ok_or_else(|| "VRAM bytes overflow".to_string())
}

fn query_nvidia_vram_used() -> std::result::Result<u64, String> {
    let mut child = Command::new(NVIDIA_SMI)
        .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn {NVIDIA_SMI}: {e}"))?;
    let deadline = Instant::now() + NVIDIA_SMI_TIMEOUT;
    loop {
        match child.try_wait().map_err(|e| format!("wait {NVIDIA_SMI}: {e}"))? {
            Some(status) => {
                if !status.success() {
                    return Err(format!("{NVIDIA_SMI} exited with {status}"));
                }
                let out = child
                    .wait_with_output()
                    .map_err(|e| format!("read {NVIDIA_SMI} output: {e}"))?;
                return parse_nvidia_vram_mib(&String::from_utf8_lossy(&out.stdout));
            }
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let reap_until = Instant::now() + Duration::from_millis(200);
                    while Instant::now() < reap_until {
                        if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    return Err(format!("{NVIDIA_SMI} timed out after 2 s"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Available bytes (`f_bavail * f_frsize`) and whether `path` is on tmpfs.
fn fs_space(path: &str) -> std::result::Result<(u64, bool), String> {
    let cpath = CString::new(path).map_err(|e| e.to_string())?;
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut vfs) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(cpath.as_ptr(), &mut sfs) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let avail = (vfs.f_bavail as u64).saturating_mul(vfs.f_frsize as u64);
    let is_tmpfs = sfs.f_type == libc::TMPFS_MAGIC;
    Ok((avail, is_tmpfs))
}

/// The bracketed choice in `/sys/power/mem_sleep` (`s2idle [deep]`).
fn chosen(mem_sleep: &str) -> String {
    mem_sleep
        .split_whitespace()
        .find_map(|w| w.strip_prefix('[')?.strip_suffix(']'))
        .unwrap_or("s2idle")
        .to_string()
}

/// Each `power/wakeup` [`arm_inputs`] changed, with what it held before.
type Was = Vec<(PathBuf, String)>;

/// Arm each keyboard and mouse on USB or a PS/2 port to wake the machine,
/// as Windows does: `power/wakeup` on the device and on each one above it
/// (hubs, the controller), up to and including the first PCI device. A
/// pad, a pen or a Bluetooth device is left as it is. Returns each armed
/// device with its name (the USB product, else the input's), and what
/// [`disarm`] puts back.
fn arm_inputs(sys: &Path) -> (Vec<(PathBuf, String)>, Was) {
    let mut armed: Vec<(PathBuf, String)> = Vec::new();
    let mut was: Was = Vec::new();
    let Ok(entries) = fs::read_dir(sys.join("class/input")) else { return (armed, was) };
    let mut inputs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("input"))
        .map(|e| e.path())
        .collect();
    inputs.sort();
    for input in inputs {
        let read = |f: &str| fs::read_to_string(input.join(f)).unwrap_or_default();
        // BUS_USB and BUS_I8042 (linux/input.h).
        if !matches!(read("id/bustype").trim(), "0003" | "0011") {
            continue;
        }
        let (key, rel) = (read("capabilities/key"), read("capabilities/rel"));
        if !keyboard(&key) && !mouse(&key, &rel) {
            continue;
        }
        let Ok(dev) = fs::canonicalize(&input) else { continue };
        let mut label = read("name").trim().to_string();
        let mut wakes: Option<PathBuf> = None;
        for up in dev.ancestors().skip(1) {
            if up == sys.join("devices") || !up.starts_with(sys.join("devices")) {
                break;
            }
            if wakes.is_none() {
                if let Ok(p) = fs::read_to_string(up.join("product")) {
                    label = p.trim().to_string();
                }
            }
            let file = up.join("power/wakeup");
            if let Ok(old) = fs::read_to_string(&file) {
                let old = old.trim().to_string();
                if old != "enabled" && fs::write(&file, "enabled").is_ok() {
                    was.push((file, old));
                }
                wakes.get_or_insert_with(|| up.to_path_buf());
            }
            let pci = fs::read_link(up.join("subsystem"))
                .is_ok_and(|s| s.file_name().is_some_and(|n| n == "pci"));
            if pci {
                break;
            }
        }
        if let Some(w) = wakes {
            if !armed.iter().any(|(d, _)| *d == w) {
                armed.push((w, label));
            }
        }
    }
    (armed, was)
}

/// Put back what [`arm_inputs`] changed.
fn disarm(was: &Was) {
    for (file, old) in was {
        let _ = fs::write(file, old);
    }
}

/// Bit `n` of a sysfs capability bitmap: hex words, the highest first.
fn bit(bitmap: &str, n: usize) -> bool {
    let words: Vec<&str> = bitmap.split_whitespace().rev().collect();
    words
        .get(n / 64)
        .and_then(|w| u64::from_str_radix(w, 16).ok())
        .is_some_and(|w| w >> (n % 64) & 1 == 1)
}

/// Escape, the digits and Q to D, as udev's `input_id` tells a keyboard.
fn keyboard(key: &str) -> bool {
    (1..32).all(|k| bit(key, k))
}

/// REL_X, REL_Y and BTN_LEFT.
fn mouse(key: &str, rel: &str) -> bool {
    bit(rel, 0) && bit(rel, 1) && bit(key, 0x110)
}

fn enabled(dev: &Path) -> bool {
    fs::read_to_string(dev.join("power/wakeup")).is_ok_and(|w| w.trim() == "enabled")
}

/// Each wakeup source's device, name and wake count.
fn wake_counts(sys: &Path) -> Vec<(PathBuf, String, u64)> {
    let Ok(entries) = fs::read_dir(sys.join("class/wakeup")) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let dev = fs::canonicalize(p.join("device")).ok()?;
            let name = fs::read_to_string(p.join("name")).ok()?.trim().to_string();
            let n = fs::read_to_string(p.join("wakeup_count")).ok()?.trim().parse().ok()?;
            Some((dev, name, n))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bracketed_state_is_the_one_used() {
        assert_eq!(chosen("s2idle [deep]\n"), "deep");
        assert_eq!(chosen("[s2idle]\n"), "s2idle");
    }

    #[test]
    fn nvidia_sleep_preflight_parses_and_checks_headroom() {
        assert_eq!(parse_nvidia_vram_mib("16106\n"), Ok(16106 * MIB));
        assert_eq!(parse_nvidia_vram_mib("1000\n2500\n"), Ok(3500 * MIB));
        assert!(parse_nvidia_vram_mib("").is_err());
        assert!(parse_nvidia_vram_mib("N/A\n").is_err());

        assert_eq!(nvidia_temp_path("TemporaryFilePath: \"\"\n"), None);
        assert_eq!(nvidia_temp_path("TemporaryFilePath: \"/var/tmp\"\n"), Some("/var/tmp".into()));

        // novus-like: 128 GiB RAM -> margin 2 GiB; 16106 MiB VRAM -> needs 18154 MiB
        let ram = 128 * GIB;
        let vram = 16106 * MIB;
        assert!(check_nvidia_headroom("/tmp", vram, 63 * GIB, true, ram, 75 * GIB).is_ok());
        // Low /tmp space refuses
        let e = check_nvidia_headroom("/tmp", vram, 10 * GIB, true, ram, 75 * GIB).unwrap_err();
        assert!(e.to_string().contains("in /tmp"), "{e}");
        // Low MemAvailable on tmpfs refuses
        let e = check_nvidia_headroom("/tmp", vram, 63 * GIB, true, ram, 12 * GIB).unwrap_err();
        assert!(e.to_string().contains("of RAM for /tmp"), "{e}");
        // Non-tmpfs backing does not fail on MemAvailable
        assert!(check_nvidia_headroom("/var/tmp", vram, 63 * GIB, false, ram, 12 * GIB).is_ok());
    }

    #[test]
    fn keyboards_and_mice_by_their_capabilities() {
        // A USB keyboard (Lamzu receiver's interface 0) and a mouse, as
        // sysfs prints them on x86_64.
        let kbd = "1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe";
        assert!(keyboard(kbd));
        let (mkey, mrel) = ("1f0000 0 0 0 0", "1943");
        assert!(mouse(mkey, mrel) && !keyboard(mkey));
        // A pad: buttons but no REL_X, no letters.
        assert!(!mouse("7fdb000000000000 0 0 0 0", "0") && !keyboard("7fdb000000000000 0 0 0 0"));
        assert!(!keyboard("") && !mouse("", ""));
    }

    #[test]
    fn arms_a_usb_mouse_and_its_hub_and_controller_only() {
        let t = std::env::temp_dir().join(format!("oath-sleep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        let sys = t.join("sys");
        let ctl = sys.join("devices/pci0000:00/0000:00:14.0");
        let root_port = sys.join("devices/pci0000:00");
        let usb = ctl.join("usb1/1-4");
        let input = usb.join("1-4:1.0/0003:3554:F510.0001/input/input7");
        for d in [&root_port, &ctl, &ctl.join("usb1"), &usb, &input] {
            fs::create_dir_all(d.join("power")).unwrap();
            fs::write(d.join("power/wakeup"), "disabled\n").unwrap();
        }
        fs::create_dir_all(input.join("id")).unwrap();
        fs::create_dir_all(input.join("capabilities")).unwrap();
        fs::write(input.join("id/bustype"), "0003\n").unwrap();
        fs::write(input.join("capabilities/key"), "1f0000 0 0 0 0\n").unwrap();
        fs::write(input.join("capabilities/rel"), "1943\n").unwrap();
        fs::write(input.join("name"), "Lamzu Mouse\n").unwrap();
        fs::write(usb.join("product"), "Lamzu 4K Receiver\n").unwrap();
        fs::create_dir_all(sys.join("bus/pci")).unwrap();
        std::os::unix::fs::symlink(sys.join("bus/pci"), ctl.join("subsystem")).unwrap();
        fs::create_dir_all(sys.join("class/input")).unwrap();
        std::os::unix::fs::symlink(&input, sys.join("class/input/input7")).unwrap();

        let (armed, was) = arm_inputs(&sys);
        assert_eq!(armed, [(fs::canonicalize(&usb).unwrap(), "Lamzu 4K Receiver".to_string())]);
        let state = |d: &Path| fs::read_to_string(d.join("power/wakeup")).unwrap();
        for d in [&usb, &ctl.join("usb1"), &ctl] {
            assert_eq!(state(d), "enabled", "{}", d.display());
        }
        // The input node itself has no wake of its own to arm here, and
        // nothing above the controller is touched.
        assert_eq!(state(&root_port), "disabled\n");
        // After the sleep each is as it was.
        assert_eq!(was.len(), 3);
        disarm(&was);
        for d in [&usb, &ctl.join("usb1"), &ctl] {
            assert_eq!(state(d), "disabled", "{}", d.display());
        }
        let _ = fs::remove_dir_all(&t);
    }
}
