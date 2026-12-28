//! `svc:oom`: Oath's early out-of-memory guard (`/oath/store/pkg/oath/live/lib/oath/oom`).
//!
//! Watches `/proc/meminfo` and Linux PSI (`/proc/pressure/memory`, falling
//! back to `/proc/vmstat` direct-reclaim stalls on kernels without PSI) and
//! terminates a single runaway process before page-cache thrashing freezes
//! the machine.
//!
//! Protection is catalog-driven, fail-closed, and process-level (never
//! cgroup-level):
//! - Hard-excluded: PID 1, `svc:oom` itself, kernel threads, processes with
//!   `oom_score_adj == -1000`, core infrastructure/seat service leaders
//!   (`sshd`, `login`, `serial`, `screen`, `seatd`, `rivulet`, `time`, `oom`),
//!   supervised `tmux` server leaders, and `net:net0`'s DHCP cgroup.
//! - Pass 1 prefers non-leader processes (apps, shells, agents, builds) so
//!   killing a service leader does not trigger PID 1's `cgroup.kill`.
//! - Pass 2 falls back to non-core service leaders only when Pass 1 has no
//!   substantial candidate (e.g. a single-process server daemon leaking RAM).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use oath_core::zram::{mem_available_bytes, mem_total_bytes, GIB, MIB};
use oath_core::{DEFAULT_ROOT, STATUS_DIR};

const PROC_ROOT: &str = "/proc";
const PSI_MEMORY: &str = "/proc/pressure/memory";
const CGROUP_OATH: &str = "/sys/fs/cgroup/oath";
const NET0_CGROUP_PROCS: &str = "/sys/fs/cgroup/oath/net-net0/cgroup.procs";

/// PSI wakeup trigger: 50 ms of `some` memory stall within any 500 ms window.
/// Wakes `poll()` immediately when reclaim begins (so fast allocators cannot
/// race a 1 s idle sleep), while kill decisions still measure `full` stalls.
const PSI_TRIGGER: &[u8] = b"some 50000 500000\0";
/// Sustained `full` stall rate (ms/s) required for normal intervention.
const PSI_STALL_THRESHOLD_MS_PER_S: u64 = 200;
/// Sustained stall duration (ms) below `low` before normal intervention.
const NORMAL_HOLD_MS: u64 = 2000;
/// Poll cadence (ms) when healthy vs under pressure.
const POLL_IDLE_MS: i32 = 1000;
const POLL_PRESSURE_MS: i32 = 250;
/// Grace window after SIGTERM before escalating to SIGKILL on normal kill.
const TERM_GRACE: Duration = Duration::from_secs(1);
/// Wait window after SIGKILL for the victim to release memory.
const KILL_WAIT: Duration = Duration::from_millis(500);
/// Hard minimum footprint for any kill: never sacrifice tiny innocent
/// processes when unreclaimable kernel or excluded memory causes pressure.
const MIN_VICTIM_BYTES: u64 = 16 * MIB;
/// Minimum `MemAvailable` gain after a kill to consider it productive;
/// consecutive unproductive kills back off up to `MAX_BACKOFF_MS`.
const RECOVERY_GAIN_BYTES: u64 = 16 * MIB;
const BASE_BACKOFF_MS: u64 = 1000;
const MAX_BACKOFF_MS: u64 = 8000;

/// Core system and seat services whose main PIDs are never killed.
const CORE_SERVICES: &[&str] = &[
    "sshd", "login", "serial", "screen", "seatd", "rivulet", "time", "oom",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Thresholds {
    mem_total: u64,
    low: u64,
    critical: u64,
    recover: u64,
}

impl Thresholds {
    fn from_mem_total(mem_total: u64) -> Self {
        let low = (mem_total / 20).clamp(64 * MIB, 2 * GIB);
        let critical = low / 2;
        let recover = low + low / 2;
        Self { mem_total, low, critical, recover }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    None,
    NormalKill,
    EmergencyKill,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    mem_avail: u64,
    psi_full_total_us: Option<u64>,
    psi_triggered: bool,
    direct_reclaim: u64,
    elapsed_ms: u64,
}

#[derive(Debug)]
struct PressureState {
    t: Thresholds,
    active: bool,
    prev_mem_avail: Option<u64>,
    prev_psi_total_us: Option<u64>,
    prev_direct_reclaim: Option<u64>,
    low_stall_ms: u64,
    last_psi_rate_ms_s: u64,
    no_recovery_streak: u32,
    backoff_remaining_ms: u64,
}

impl PressureState {
    fn new(t: Thresholds) -> Self {
        Self {
            t,
            active: false,
            prev_mem_avail: None,
            prev_psi_total_us: None,
            prev_direct_reclaim: None,
            low_stall_ms: 0,
            last_psi_rate_ms_s: 0,
            no_recovery_streak: 0,
            backoff_remaining_ms: 0,
        }
    }

    fn record_intervention_result(
        &mut self,
        before_avail: u64,
        after_avail: u64,
        psi_total_us: Option<u64>,
        direct_reclaim: u64,
        signaled: bool,
    ) {
        self.low_stall_ms = 0;
        self.prev_mem_avail = Some(after_avail);
        self.prev_psi_total_us = psi_total_us;
        self.prev_direct_reclaim = Some(direct_reclaim);
        if after_avail >= self.t.recover {
            self.active = false;
            self.no_recovery_streak = 0;
            self.backoff_remaining_ms = 0;
            return;
        }
        if after_avail >= self.t.low
            || after_avail >= before_avail.saturating_add(RECOVERY_GAIN_BYTES)
        {
            self.no_recovery_streak = 0;
            self.backoff_remaining_ms = 0;
            return;
        }
        if signaled {
            self.no_recovery_streak = self.no_recovery_streak.saturating_add(1);
            let shift = self.no_recovery_streak.saturating_sub(1).min(3);
            self.backoff_remaining_ms = (BASE_BACKOFF_MS << shift).min(MAX_BACKOFF_MS);
        }
    }

    fn update(&mut self, s: Sample) -> Action {
        let elapsed = s.elapsed_ms.max(1);
        let psi_delta_us = match (s.psi_full_total_us, self.prev_psi_total_us) {
            (Some(now), Some(prev)) => Some(now.saturating_sub(prev)),
            _ => None,
        };
        let psi_rate_ms_s = psi_delta_us.map(|d| d / elapsed).unwrap_or(0);
        self.last_psi_rate_ms_s = psi_rate_ms_s;

        let reclaim_delta = self
            .prev_direct_reclaim
            .map(|prev| s.direct_reclaim.saturating_sub(prev))
            .unwrap_or(0);
        let falling = self.prev_mem_avail.is_some_and(|prev| s.mem_avail < prev);

        self.prev_mem_avail = Some(s.mem_avail);
        self.prev_psi_total_us = s.psi_full_total_us;
        self.prev_direct_reclaim = Some(s.direct_reclaim);

        if s.mem_avail >= self.t.recover {
            self.active = false;
            self.low_stall_ms = 0;
            self.no_recovery_streak = 0;
            self.backoff_remaining_ms = 0;
            return Action::None;
        }
        if s.mem_avail >= self.t.low {
            // Hysteresis band [low, recover): stay alert, do not kill.
            self.low_stall_ms = 0;
            self.no_recovery_streak = 0;
            self.backoff_remaining_ms = 0;
            return Action::None;
        }

        self.active = true;

        if self.backoff_remaining_ms > 0 {
            self.backoff_remaining_ms = self.backoff_remaining_ms.saturating_sub(elapsed);
            if self.backoff_remaining_ms > 0 {
                return Action::None;
            }
        }

        // Emergency: below critical AND showing active distress (falling memory,
        // PSI stall, or direct reclaim). Flat steady memory with zero stalls
        // does not trigger cascading kills.
        if s.mem_avail < self.t.critical {
            let distressed = falling
                || s.psi_triggered
                || psi_delta_us.is_some_and(|d| d > 0)
                || reclaim_delta > 0;
            if distressed {
                self.low_stall_ms = 0;
                return Action::EmergencyKill;
            }
            return Action::None;
        }

        // Normal intervention below `low`:
        // - With PSI: sustained `full` stall >= 200 ms/s for >= 2 s.
        // - Without PSI (older kernel fallback): sustained direct reclaim stalls
        //   (`allocstall`) for >= 2 s.
        let stalling = if s.psi_full_total_us.is_some() {
            psi_rate_ms_s >= PSI_STALL_THRESHOLD_MS_PER_S
        } else {
            reclaim_delta > 0
        };
        if stalling {
            self.low_stall_ms = self.low_stall_ms.saturating_add(elapsed);
            if self.low_stall_ms >= NORMAL_HOLD_MS {
                self.low_stall_ms = 0;
                return Action::NormalKill;
            }
        } else {
            self.low_stall_ms = 0;
        }
        Action::None
    }

    fn poll_timeout_ms(&self) -> i32 {
        let alert = self.t.low.saturating_mul(3);
        if self.active || self.prev_mem_avail.is_some_and(|a| a < alert) {
            POLL_PRESSURE_MS
        } else {
            POLL_IDLE_MS
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    pid: i32,
    uid: u32,
    comm: String,
    service: Option<String>,
    oom_score: u64,
    oom_score_adj: i32,
    rss_anon: u64,
    vm_swap: u64,
    starttime: u64,
}

impl Candidate {
    fn footprint(&self) -> u64 {
        self.rss_anon.saturating_add(self.vm_swap)
    }
}

#[derive(Clone, Debug, Default)]
struct Protection {
    /// Never kill under any circumstance.
    hard_exclude: HashSet<i32>,
    /// Running non-core service leaders: skipped in Pass 1, eligible in Pass 2.
    service_leaders: HashMap<i32, String>,
}

/// Select one victim using two-pass leader protection and the global `/4`
/// substantial-footprint floor (never dropping below `MIN_VICTIM_BYTES`).
/// Returns `(victim, is_pass2_leader)`.
fn select_victim(candidates: &[Candidate], prot: &Protection) -> Option<(Candidate, bool)> {
    let eligible: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| c.pid > 1 && c.oom_score_adj > -1000 && !prot.hard_exclude.contains(&c.pid))
        .collect();
    let largest = eligible.iter().map(|c| c.footprint()).max().unwrap_or(0);
    if largest < MIN_VICTIM_BYTES {
        return None;
    }

    let floor = MIN_VICTIM_BYTES.max(largest / 4);
    let pass1 = eligible
        .iter()
        .copied()
        .filter(|c| !prot.service_leaders.contains_key(&c.pid) && c.footprint() >= floor)
        .max_by_key(|c| (c.oom_score, c.footprint(), c.pid));
    if let Some(v) = pass1 {
        return Some((v.clone(), false));
    }
    eligible
        .iter()
        .copied()
        .filter(|c| prot.service_leaders.contains_key(&c.pid) && c.footprint() >= floor)
        .max_by_key(|c| (c.oom_score, c.footprint(), c.pid))
        .map(|v| (v.clone(), true))
}

fn log(msg: &str) {
    let _ = writeln!(std::io::stderr(), "{msg}");
}

fn self_protect() {
    if let Err(e) = fs::write("/proc/self/oom_score_adj", "-1000\n") {
        log(&format!("oom: /proc/self/oom_score_adj: {e}"));
    }
    unsafe {
        if libc::setpriority(libc::PRIO_PROCESS, 0, -20) != 0 {
            log(&format!("oom: setpriority(-20): {}", std::io::Error::last_os_error()));
        }
        if libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) != 0 {
            log(&format!("oom: mlockall: {}", std::io::Error::last_os_error()));
        }
    }
}

/// Open `/proc/pressure/memory` and register the `full` stall trigger.
/// Returns `None` on kernels without `CONFIG_PSI`.
fn open_psi_trigger(path: &Path) -> Option<OwnedFd> {
    use std::ffi::CString;
    let cpath = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let n = unsafe {
        libc::write(fd.as_raw_fd(), PSI_TRIGGER.as_ptr().cast(), PSI_TRIGGER.len())
    };
    if n < 0 {
        log(&format!("oom: register PSI trigger: {}", std::io::Error::last_os_error()));
        return None;
    }
    Some(fd)
}

/// Parse `total=<us>` from the `full` line of `/proc/pressure/memory`.
fn parse_psi_full_total(text: &str) -> Option<u64> {
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("full ") else { continue };
        for tok in rest.split_whitespace() {
            if let Some(val) = tok.strip_prefix("total=") {
                return val.parse::<u64>().ok();
            }
        }
    }
    None
}

/// Sum `allocstall*` counters from `/proc/vmstat` (direct-reclaim stalls).
fn parse_direct_reclaim(vmstat: &str) -> u64 {
    let mut sum = 0u64;
    for line in vmstat.lines() {
        let mut cols = line.split_whitespace();
        let Some(k) = cols.next() else { continue };
        if k.starts_with("allocstall") {
            if let Some(v) = cols.next().and_then(|s| s.parse::<u64>().ok()) {
                sum = sum.saturating_add(v);
            }
        }
    }
    sum
}

/// Read `/proc/meminfo`, `/proc/pressure/memory`, and `/proc/vmstat`.
fn read_sample(psi_triggered: bool, elapsed_ms: u64) -> Option<Sample> {
    let meminfo = fs::read_to_string("/proc/meminfo").ok()?;
    let mem_avail = mem_available_bytes(&meminfo)?;
    let psi_full_total_us =
        fs::read_to_string(PSI_MEMORY).ok().and_then(|s| parse_psi_full_total(&s));
    let direct_reclaim =
        fs::read_to_string("/proc/vmstat").map(|s| parse_direct_reclaim(&s)).unwrap_or(0);
    Some(Sample { mem_avail, psi_full_total_us, psi_triggered, direct_reclaim, elapsed_ms })
}

/// Build the live protection sets from `/oath/status/svc/*.json`, applied specs,
/// and `/sys/fs/cgroup/oath/net-net0/cgroup.procs`. Fails closed if service
/// status cannot be read so a transient error never exposes protected leaders.
fn read_protection(
    oath_root: &Path,
    cgroup_oath: &Path,
    net0_procs: &Path,
    self_pid: i32,
) -> Result<Protection, String> {
    let mut prot = Protection::default();
    prot.hard_exclude.insert(1);
    prot.hard_exclude.insert(self_pid);

    if let Ok(text) = fs::read_to_string(net0_procs) {
        for tok in text.split_whitespace() {
            if let Ok(pid) = tok.parse::<i32>() {
                prot.hard_exclude.insert(pid);
            }
        }
    }

    let svc_status_dir = oath_root.join(STATUS_DIR).join("svc");
    let entries = fs::read_dir(&svc_status_dir)
        .map_err(|e| format!("read {}: {e}", svc_status_dir.display()))?;
    for entry in entries {
        let e = entry.map_err(|e| format!("read entry in {}: {e}", svc_status_dir.display()))?;
        let fname = e.file_name().to_string_lossy().into_owned();
        let Some(name) = fname.strip_suffix(".json") else { continue };
        let raw = match fs::read_to_string(e.path()) {
            Ok(s) => s,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("read {}: {err}", e.path().display())),
        };
        let v: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|err| format!("parse {}: {err}", e.path().display()))?;
        let is_core = CORE_SERVICES.contains(&name) || is_tmux_service(oath_root, name)?;
        if v.get("state").and_then(|s| s.as_str()) != Some("running") {
            // While a core service is restarting (briefly not "running" in
            // status yet), protect its cgroup leader if any process is already
            // spawned in its cgroup.
            if is_core {
                if let Some(pid) = first_cgroup_pid(cgroup_oath, &format!("svc-{name}")) {
                    prot.hard_exclude.insert(pid);
                }
            }
            continue;
        }
        let Some(pid) = v.get("pid").and_then(|p| p.as_i64()).map(|p| p as i32) else {
            continue;
        };
        if pid <= 1 {
            continue;
        }
        if is_core {
            prot.hard_exclude.insert(pid);
        } else {
            prot.service_leaders.insert(pid, format!("svc:{name}"));
        }
    }
    Ok(prot)
}

fn first_cgroup_pid(cgroup_oath: &Path, name: &str) -> Option<i32> {
    let raw = fs::read_to_string(cgroup_oath.join(name).join("cgroup.procs")).ok()?;
    raw.split_whitespace().next()?.parse::<i32>().ok().filter(|&p| p > 1)
}

/// Whether `svc:<name>`'s applied spec executes `tmux` (protects supervised
/// tmux server leaders without naming any product-specific service).
/// Fails closed if an existing `applied.json` cannot be read or parsed.
fn is_tmux_service(oath_root: &Path, name: &str) -> Result<bool, String> {
    let applied = oath_root.join("objects/svc").join(name).join("applied.json");
    let raw = match fs::read_to_string(&applied) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("read {}: {e}", applied.display())),
    };
    let v: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", applied.display()))?;
    let Some(prog) = v.get("exec").and_then(|e| e.get(0)).and_then(|p| p.as_str()) else {
        return Ok(false);
    };
    Ok(Path::new(prog).file_name().and_then(|n| n.to_str()) == Some("tmux"))
}

/// Parse field 22 (`starttime`) from `/proc/<pid>/stat`, handling spaces and
/// parentheses in `comm`.
fn parse_stat_starttime(stat: &str) -> Option<u64> {
    let close = stat.rfind(')')?;
    let rest = stat.get(close + 1..)?;
    // Fields after `comm`: index 0 is field 3 (state), so field 22 is index 19.
    rest.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// Parse the service name from `/proc/<pid>/cgroup` (`0::/oath/svc-<name>`).
fn parse_cgroup_service(cgroup: &str) -> Option<String> {
    for line in cgroup.lines() {
        let Some(path) = line.splitn(3, ':').nth(2) else { continue };
        if let Some(rest) = path.strip_prefix("/oath/") {
            let head = rest.split('/').next().unwrap_or(rest);
            if let Some(svc) = head.strip_prefix("svc-") {
                return Some(format!("svc:{svc}"));
            }
            if let Some(net) = head.strip_prefix("net-") {
                return Some(format!("net:{net}"));
            }
        }
    }
    None
}

#[derive(Default)]
struct ProcStatus {
    comm: String,
    uid: u32,
    is_kthread: bool,
    has_vm_size: bool,
    rss_anon: Option<u64>,
    vm_rss: u64,
    vm_swap: u64,
}

fn parse_proc_status(text: &str) -> ProcStatus {
    let mut st = ProcStatus::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        match k {
            "Name" => st.comm = v.to_string(),
            "Uid" => {
                if let Some(u) = v.split_whitespace().next().and_then(|s| s.parse::<u32>().ok()) {
                    st.uid = u;
                }
            }
            "Kthread" => {
                if v == "1" {
                    st.is_kthread = true;
                }
            }
            "VmSize" => st.has_vm_size = true,
            "RssAnon" => {
                st.rss_anon =
                    v.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()).map(|kb| kb * 1024);
            }
            "VmRSS" => {
                if let Some(kb) = v.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                    st.vm_rss = kb * 1024;
                }
            }
            "VmSwap" => {
                if let Some(kb) = v.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                    st.vm_swap = kb * 1024;
                }
            }
            _ => {}
        }
    }
    st
}

fn scan_candidates(proc_root: &Path, self_pid: i32) -> Vec<Candidate> {
    let mut out = Vec::with_capacity(256);
    let Ok(entries) = fs::read_dir(proc_root) else { return out };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(pid_str) = name.to_str() else { continue };
        let Ok(pid) = pid_str.parse::<i32>() else { continue };
        if pid <= 1 || pid == self_pid {
            continue;
        }
        let pdir = e.path();
        if let Some(c) = read_candidate(&pdir, pid) {
            out.push(c);
        }
    }
    out
}

fn read_candidate(pdir: &Path, pid: i32) -> Option<Candidate> {
    let status_raw = fs::read_to_string(pdir.join("status")).ok()?;
    let st = parse_proc_status(&status_raw);
    if st.is_kthread || !st.has_vm_size {
        return None;
    }
    let oom_score_adj: i32 = fs::read_to_string(pdir.join("oom_score_adj")).ok()?.trim().parse().ok()?;
    if oom_score_adj <= -1000 {
        return None;
    }
    let oom_score: u64 = fs::read_to_string(pdir.join("oom_score")).ok()?.trim().parse().ok()?;
    let stat_raw = fs::read_to_string(pdir.join("stat")).ok()?;
    let starttime = parse_stat_starttime(&stat_raw)?;
    let service = fs::read_to_string(pdir.join("cgroup")).ok().and_then(|c| parse_cgroup_service(&c));
    Some(Candidate {
        pid,
        uid: st.uid,
        comm: st.comm,
        service,
        oom_score,
        oom_score_adj,
        rss_anon: st.rss_anon.unwrap_or(st.vm_rss),
        vm_swap: st.vm_swap,
        starttime,
    })
}

fn pidfd_open(pid: i32) -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0 as libc::c_uint) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
}

fn pidfd_send_signal(fd: &OwnedFd, sig: i32) -> std::io::Result<()> {
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            sig as libc::c_int,
            std::ptr::null::<libc::siginfo_t>(),
            0 as libc::c_uint,
        )
    };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Wait up to `timeout` for a pidfd to become readable (process exited).
fn wait_pidfd_exit(fd: &OwnedFd, timeout: Duration) -> bool {
    let mut pfd = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
    rc > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
}

/// Revalidate process identity after `pidfd_open` to rule out PID reuse and
/// late `oom_score_adj == -1000` updates.
fn revalidate_identity(proc_root: &Path, victim: &Candidate) -> bool {
    let pdir = proc_root.join(victim.pid.to_string());
    let Ok(stat_raw) = fs::read_to_string(pdir.join("stat")) else { return false };
    if parse_stat_starttime(&stat_raw) != Some(victim.starttime) {
        return false;
    }
    let Ok(adj_raw) = fs::read_to_string(pdir.join("oom_score_adj")) else { return false };
    adj_raw.trim().parse::<i32>().is_ok_and(|a| a > -1000)
}

/// Returns `true` if a signal was actually delivered to a victim.
fn intervene(action: Action, state: &PressureState, self_pid: i32) -> bool {
    let oath_root = Path::new(DEFAULT_ROOT);
    let cgroup_oath = Path::new(CGROUP_OATH);
    let net0_procs = Path::new(NET0_CGROUP_PROCS);
    let prot = match read_protection(oath_root, cgroup_oath, net0_procs, self_pid) {
        Ok(p) => p,
        Err(e) => {
            log(&format!("oom: skipping kill (protection unavailable: {e})"));
            return false;
        }
    };
    let candidates = scan_candidates(Path::new(PROC_ROOT), self_pid);
    let Some((victim, is_pass2_leader)) = select_victim(&candidates, &prot) else {
        log(&format!(
            "oom: pressure ({action:?}, psi_full={}ms/s) but no eligible victim >= {}MiB",
            state.last_psi_rate_ms_s,
            MIN_VICTIM_BYTES / MIB,
        ));
        return false;
    };

    let Ok(pfd) = pidfd_open(victim.pid) else { return false };
    if !revalidate_identity(Path::new(PROC_ROOT), &victim) {
        return false;
    }

    // Refresh protection immediately before signaling to catch a service
    // leader spawned or restarted during the `/proc` scan.
    let fresh_prot = match read_protection(oath_root, cgroup_oath, net0_procs, self_pid) {
        Ok(p) => p,
        Err(e) => {
            log(&format!("oom: skipping kill (protection refresh failed: {e})"));
            return false;
        }
    };
    if fresh_prot.hard_exclude.contains(&victim.pid)
        || (!is_pass2_leader && fresh_prot.service_leaders.contains_key(&victim.pid))
    {
        return false;
    }

    // Resample MemAvailable immediately before signaling: if another process
    // exited and freed memory during the scan, stand down.
    let Some(now_avail) =
        fs::read_to_string("/proc/meminfo").ok().and_then(|mi| mem_available_bytes(&mi))
    else {
        return false;
    };
    if now_avail >= state.t.low {
        return false;
    }

    let svc_label = victim.service.as_deref().unwrap_or("-");
    let mode = if action == Action::EmergencyKill { "emergency" } else { "pressure" };

    if action == Action::EmergencyKill {
        log(&format!(
            "oom: {mode} SIGKILL pid={} comm={:?} uid={} svc={} anon={}MiB swap={}MiB score={} adj={} (avail={}MiB psi_full={}ms/s)",
            victim.pid,
            victim.comm,
            victim.uid,
            svc_label,
            victim.rss_anon / MIB,
            victim.vm_swap / MIB,
            victim.oom_score,
            victim.oom_score_adj,
            now_avail / MIB,
            state.last_psi_rate_ms_s,
        ));
        if let Err(e) = pidfd_send_signal(&pfd, libc::SIGKILL) {
            log(&format!("oom: SIGKILL pid={} failed: {e}", victim.pid));
            return false;
        }
        let _ = wait_pidfd_exit(&pfd, KILL_WAIT);
        return true;
    }

    log(&format!(
        "oom: {mode} SIGTERM pid={} comm={:?} uid={} svc={} anon={}MiB swap={}MiB score={} adj={} (avail={}MiB psi_full={}ms/s)",
        victim.pid,
        victim.comm,
        victim.uid,
        svc_label,
        victim.rss_anon / MIB,
        victim.vm_swap / MIB,
        victim.oom_score,
        victim.oom_score_adj,
        now_avail / MIB,
        state.last_psi_rate_ms_s,
    ));
    if let Err(e) = pidfd_send_signal(&pfd, libc::SIGTERM) {
        log(&format!("oom: SIGTERM pid={} failed: {e}", victim.pid));
        return false;
    }

    let deadline = Instant::now() + TERM_GRACE;
    while Instant::now() < deadline {
        if wait_pidfd_exit(&pfd, Duration::from_millis(100)) {
            log(&format!("oom: pid={} exited after SIGTERM", victim.pid));
            return true;
        }
        if let Ok(mi) = fs::read_to_string("/proc/meminfo") {
            if mem_available_bytes(&mi).is_some_and(|a| a >= state.t.recover) {
                log(&format!("oom: memory recovered after SIGTERM to pid={}", victim.pid));
                return true;
            }
        }
    }

    // Still alive after grace window: escalate if memory is still below `low`.
    let still_low = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|mi| mem_available_bytes(&mi))
        .is_none_or(|a| a < state.t.low);
    if still_low {
        log(&format!("oom: escalating to SIGKILL pid={} comm={:?}", victim.pid, victim.comm));
        if let Err(e) = pidfd_send_signal(&pfd, libc::SIGKILL) {
            if e.raw_os_error() != Some(libc::ESRCH) {
                log(&format!("oom: SIGKILL pid={} failed: {e}", victim.pid));
            }
            return true;
        }
        let _ = wait_pidfd_exit(&pfd, KILL_WAIT);
    }
    true
}

fn main() {
    self_protect();
    let self_pid = std::process::id() as i32;
    let meminfo = match fs::read_to_string("/proc/meminfo") {
        Ok(s) => s,
        Err(e) => {
            log(&format!("oom: /proc/meminfo: {e}"));
            std::process::exit(1);
        }
    };
    let Some(mem_total) = mem_total_bytes(&meminfo) else {
        log("oom: MemTotal missing from /proc/meminfo");
        std::process::exit(1);
    };
    let thresholds = Thresholds::from_mem_total(mem_total);
    let psi_fd = open_psi_trigger(Path::new(PSI_MEMORY));
    log(&format!(
        "oom: watching (ram={}MiB low={}MiB critical={}MiB recover={}MiB psi={})",
        thresholds.mem_total / MIB,
        thresholds.low / MIB,
        thresholds.critical / MIB,
        thresholds.recover / MIB,
        if psi_fd.is_some() { "on" } else { "off" },
    ));

    let mut state = PressureState::new(thresholds);
    if let Some(init_sample) = read_sample(false, 1000) {
        state.prev_mem_avail = Some(init_sample.mem_avail);
        state.prev_psi_total_us = init_sample.psi_full_total_us;
        state.prev_direct_reclaim = Some(init_sample.direct_reclaim);
    }

    let mut last_tick = Instant::now();
    loop {
        let timeout_ms = state.poll_timeout_ms();
        let psi_triggered = match &psi_fd {
            Some(fd) => {
                let mut pfd = libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLPRI,
                    revents: 0,
                };
                let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
                rc > 0 && (pfd.revents & libc::POLLPRI) != 0
            }
            None => {
                std::thread::sleep(Duration::from_millis(timeout_ms as u64));
                false
            }
        };
        let now = Instant::now();
        let elapsed_ms = now.duration_since(last_tick).as_millis().max(1) as u64;
        last_tick = now;

        let Some(sample) = read_sample(psi_triggered, elapsed_ms) else {
            continue;
        };
        let action = state.update(sample);
        if action != Action::None {
            let signaled = intervene(action, &state, self_pid);
            if let Some(after) = read_sample(false, 1) {
                state.record_intervention_result(
                    sample.mem_avail,
                    after.mem_avail,
                    after.psi_full_total_us,
                    after.direct_reclaim,
                    signaled,
                );
            }
            last_tick = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(pid: i32, comm: &str, anon_mib: u64, swap_mib: u64, score: u64, adj: i32) -> Candidate {
        Candidate {
            pid,
            uid: 1,
            comm: comm.into(),
            service: None,
            oom_score: score,
            oom_score_adj: adj,
            rss_anon: anon_mib * MIB,
            vm_swap: swap_mib * MIB,
            starttime: 100,
        }
    }

    #[test]
    fn thresholds_scale_across_fleet() {
        let q = Thresholds::from_mem_total(960 * MIB);
        assert_eq!((q.critical, q.low, q.recover), (32 * MIB, 64 * MIB, 96 * MIB));
        let k = Thresholds::from_mem_total(32 * GIB);
        assert_eq!(k.low, 32 * GIB / 20);
        assert_eq!(k.critical, k.low / 2);
        let n = Thresholds::from_mem_total(128 * GIB);
        assert_eq!((n.critical, n.low, n.recover), (GIB, 2 * GIB, 3 * GIB));
    }

    #[test]
    fn global_quarter_floor_and_two_pass_leader_selection() {
        let mut prot = Protection::default();
        prot.hard_exclude.insert(1);
        prot.hard_exclude.insert(50);
        prot.service_leaders.insert(100, "svc:postgres".into());
        prot.service_leaders.insert(101, "svc:sola-session".into());

        // 30 MiB Chromium tab vs 20 GiB runaway -> kills runaway.
        let (v, p2) = select_victim(
            &[cand(200, "tab", 30, 0, 867, 300), cand(201, "hog", 20480, 0, 772, 0)],
            &prot,
        )
        .unwrap();
        assert_eq!((v.pid, p2), (201, false));

        // 1 GiB tab vs 1 GiB compiler -> kills tab.
        let (v, p2) = select_victim(
            &[cand(200, "tab", 1024, 0, 870, 300), cand(201, "rustc", 1024, 0, 670, 0)],
            &prot,
        )
        .unwrap();
        assert_eq!((v.pid, p2), (200, false));

        // 2 GiB tab vs 40 GiB runaway -> kills runaway.
        let (v, p2) = select_victim(
            &[cand(200, "tab", 2048, 0, 875, 300), cand(201, "hog", 40960, 0, 880, 0)],
            &prot,
        )
        .unwrap();
        assert_eq!((v.pid, p2), (201, false));

        // 1 GiB compiler vs 60 GiB leaking service leader -> Pass 2 catches daemon.
        let (v, p2) = select_victim(
            &[cand(201, "rustc", 1024, 0, 670, 0), cand(100, "postgres", 61440, 0, 900, 0)],
            &prot,
        )
        .unwrap();
        assert_eq!((v.pid, p2), (100, true));

        // 500 MiB service leader vs 8 GiB child -> Pass 1 kills child.
        let (v, p2) = select_victim(
            &[cand(101, "sola-session", 500, 0, 700, 0), cand(202, "browser", 8192, 0, 720, 0)],
            &prot,
        )
        .unwrap();
        assert_eq!((v.pid, p2), (202, false));

        // Hard-excluded core service is never killed.
        assert_eq!(select_victim(&[cand(50, "rivulet", 50000, 0, 950, 0)], &prot), None);
        // oom_score_adj == -1000 is never killed.
        assert_eq!(select_victim(&[cand(300, "sshd", 50000, 0, 0, -1000)], &prot), None);
        // Processes below 16 MiB floor are never sacrificed.
        assert_eq!(select_victim(&[cand(301, "tiny", 8, 0, 900, 300)], &prot), None);
    }

    #[test]
    fn pressure_state_psi_emergency_flat_critical_and_backoff() {
        let t = Thresholds::from_mem_total(32 * GIB);
        let mut st = PressureState::new(t);

        // Healthy: no action.
        assert_eq!(
            st.update(Sample {
                mem_avail: 10 * GIB,
                psi_full_total_us: Some(0),
                psi_triggered: false,
                direct_reclaim: 0,
                elapsed_ms: 1000,
            }),
            Action::None
        );

        // Below low, no PSI stall: no kill.
        assert_eq!(
            st.update(Sample {
                mem_avail: t.low - MIB,
                psi_full_total_us: Some(10_000),
                psi_triggered: false,
                direct_reclaim: 0,
                elapsed_ms: 1000,
            }),
            Action::None
        );

        // Below low, PSI full >= 200 ms/s for 2 consecutive seconds -> NormalKill.
        assert_eq!(
            st.update(Sample {
                mem_avail: t.low - MIB,
                psi_full_total_us: Some(260_000),
                psi_triggered: true,
                direct_reclaim: 0,
                elapsed_ms: 1000,
            }),
            Action::None
        );
        assert_eq!(
            st.update(Sample {
                mem_avail: t.low - 2 * MIB,
                psi_full_total_us: Some(510_000),
                psi_triggered: true,
                direct_reclaim: 0,
                elapsed_ms: 1000,
            }),
            Action::NormalKill
        );

        // Emergency: drops below critical -> immediate EmergencyKill.
        assert_eq!(
            st.update(Sample {
                mem_avail: t.critical - MIB,
                psi_full_total_us: Some(520_000),
                psi_triggered: false,
                direct_reclaim: 0,
                elapsed_ms: 250,
            }),
            Action::EmergencyKill
        );

        // Unproductive kill engages backoff (1000 ms) so kills do not cascade.
        st.record_intervention_result(t.critical - MIB, t.critical - MIB, Some(520_000), 0, true);
        assert_eq!(
            st.update(Sample {
                mem_avail: t.critical - 2 * MIB,
                psi_full_total_us: Some(530_000),
                psi_triggered: true,
                direct_reclaim: 1,
                elapsed_ms: 250,
            }),
            Action::None
        );

        // Flat steady memory below critical with zero stalls/reclaim: no kill.
        let mut flat = PressureState::new(t);
        flat.prev_mem_avail = Some(t.critical - 10 * MIB);
        flat.prev_psi_total_us = Some(100);
        flat.prev_direct_reclaim = Some(5);
        for _ in 0..5 {
            assert_eq!(
                flat.update(Sample {
                    mem_avail: t.critical - 10 * MIB,
                    psi_full_total_us: Some(100),
                    psi_triggered: false,
                    direct_reclaim: 5,
                    elapsed_ms: 250,
                }),
                Action::None
            );
        }

        // Pre-PSI fallback: sustained direct reclaim below low -> NormalKill after 2s.
        let mut fb = PressureState::new(t);
        fb.update(Sample {
            mem_avail: t.low - MIB,
            psi_full_total_us: None,
            psi_triggered: false,
            direct_reclaim: 10,
            elapsed_ms: 250,
        });
        assert_eq!(
            fb.update(Sample {
                mem_avail: t.low - MIB,
                psi_full_total_us: None,
                psi_triggered: false,
                direct_reclaim: 20,
                elapsed_ms: 1000,
            }),
            Action::None
        );
        assert_eq!(
            fb.update(Sample {
                mem_avail: t.low - MIB,
                psi_full_total_us: None,
                psi_triggered: false,
                direct_reclaim: 35,
                elapsed_ms: 1000,
            }),
            Action::NormalKill
        );
    }

    #[test]
    fn parses_proc_helpers_and_fails_closed_on_bad_protection() {
        assert_eq!(
            parse_psi_full_total("some avg10=1.00 avg60=0.50 avg300=0.10 total=12345\nfull avg10=0.50 avg60=0.20 avg300=0.05 total=987654\n"),
            Some(987654)
        );
        assert_eq!(
            parse_direct_reclaim("pgfree 100\nallocstall_normal 12\nallocstall_movable 30\n"),
            42
        );
        let stat = "1234 (Web Content (1)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 999888 20 21";
        assert_eq!(parse_stat_starttime(stat), Some(999888));
        assert_eq!(
            parse_cgroup_service("0::/oath/svc-sola-session\n"),
            Some("svc:sola-session".to_string())
        );

        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let cg = root.join("cg");
        let net0 = root.join("net0.procs");
        // Missing status/svc directory fails closed.
        assert!(read_protection(root, &cg, &net0, 999).is_err());

        fs::create_dir_all(root.join("status/svc")).unwrap();
        fs::create_dir_all(root.join("objects/svc/my-tmux")).unwrap();
        fs::create_dir_all(cg.join("svc-seatd")).unwrap();
        fs::write(root.join("status/svc/rivulet.json"), r#"{"state":"running","pid":430}"#).unwrap();
        fs::write(root.join("status/svc/seatd.json"), r#"{"state":"restarting"}"#).unwrap();
        fs::write(cg.join("svc-seatd/cgroup.procs"), "431\n").unwrap();
        fs::write(root.join("status/svc/my-tmux.json"), r#"{"state":"running","pid":423}"#).unwrap();
        fs::write(
            root.join("objects/svc/my-tmux/applied.json"),
            r#"{"exec":["/bin/tmux","-L","ws","-D"]}"#,
        )
        .unwrap();
        fs::write(root.join("status/svc/postgres.json"), r#"{"state":"running","pid":800}"#)
            .unwrap();
        fs::write(&net0, "310\n311\n").unwrap();

        let prot = read_protection(root, &cg, &net0, 999).unwrap();
        assert!(prot.hard_exclude.contains(&1));
        assert!(prot.hard_exclude.contains(&999));
        assert!(prot.hard_exclude.contains(&430)); // core service rivulet
        assert!(prot.hard_exclude.contains(&431)); // restarting core service seatd via cgroup
        assert!(prot.hard_exclude.contains(&423)); // tmux leader
        assert!(prot.hard_exclude.contains(&310)); // net0 dhcp
        assert!(prot.hard_exclude.contains(&311));
        assert_eq!(prot.service_leaders.get(&800).map(String::as_str), Some("svc:postgres"));

        // Corrupt status JSON fails closed.
        fs::write(root.join("status/svc/broken.json"), "not json").unwrap();
        assert!(read_protection(root, &cg, &net0, 999).is_err());
    }
}
