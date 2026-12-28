//! Compressed swap in RAM (`zram`, zstd) for `host:local.zram`.
//!
//! PID 1 sets up `/dev/zram0` once at boot from the applied `host:local.zram`
//! (`"auto"`, `"off"`, or an explicit binary size) and leaves an active swap
//! alone across a re-exec (R73). Live stats are read from `/sys/block/zram0`
//! and `/proc/swaps` when `host:local` is inspected.

use std::fs;
use std::path::Path;

use crate::kinds::ZramStatus;

pub const DEFAULT_SPEC: &str = "auto";
pub const DEVICE: &str = "/dev/zram0";
pub const ALGORITHM: &str = "zstd";
pub const SWAPPINESS: u64 = 100;
pub const PAGE_CLUSTER: u64 = 0;

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * MIB;
pub const TIB: u64 = 1024 * GIB;
pub const MIN_BYTES: u64 = 16 * MIB;
pub const MAX_BYTES: u64 = TIB;
pub const AUTO_CAP_BYTES: u64 = 16 * GIB;
pub const MAX_RAM_MULTIPLIER: u64 = 2;
const PAGE_SIZE: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZramSpec {
    Auto,
    Off,
    Bytes(u64),
}

/// Parse `host:local.zram`: `"auto"`, `"off"`, or `<positive integer>(M|MiB|G|GiB)`
/// in binary units, bounded to 16 MiB..=1 TiB.
pub fn parse_spec(s: &str) -> Result<ZramSpec, String> {
    if s == "auto" {
        return Ok(ZramSpec::Auto);
    }
    if s == "off" {
        return Ok(ZramSpec::Off);
    }
    let (digits, unit) = if let Some(d) = s.strip_suffix("MiB") {
        (d, MIB)
    } else if let Some(d) = s.strip_suffix('M') {
        (d, MIB)
    } else if let Some(d) = s.strip_suffix("GiB") {
        (d, GIB)
    } else if let Some(d) = s.strip_suffix('G') {
        (d, GIB)
    } else {
        return Err(format!(
            "`{s}` is not auto, off, or a size (`512M`, `4G`, `16GiB`, 16 MiB to 1 TiB)"
        ));
    };
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!(
            "`{s}` is not auto, off, or a size (`512M`, `4G`, `16GiB`, 16 MiB to 1 TiB)"
        ));
    }
    let n: u64 = digits
        .parse()
        .ok()
        .and_then(|v: u64| v.checked_mul(unit))
        .ok_or_else(|| format!("`{s}` overflows 1 TiB"))?;
    if !(MIN_BYTES..=MAX_BYTES).contains(&n) {
        return Err(format!("`{s}` must be between 16 MiB and 1 TiB"));
    }
    Ok(ZramSpec::Bytes(n))
}

/// Resolve logical zram size in bytes for a machine with `mem_total_bytes` of RAM.
/// `Auto` takes half of RAM, capped at 16 GiB, aligned down to a 4 KiB page.
/// Explicit sizes above `2 * mem_total_bytes` are refused so a misconfigured
/// host cannot blow kernel zram page-table metadata at boot.
pub fn resolve_size(spec: ZramSpec, mem_total_bytes: u64) -> Result<Option<u64>, String> {
    let raw = match spec {
        ZramSpec::Off => return Ok(None),
        ZramSpec::Auto => (mem_total_bytes / 2).min(AUTO_CAP_BYTES),
        ZramSpec::Bytes(n) => {
            let max_for_host = mem_total_bytes.saturating_mul(MAX_RAM_MULTIPLIER);
            if n > max_for_host {
                return Err(format!(
                    "requested {} MiB exceeds 2x RAM ({} MiB)",
                    n / MIB,
                    max_for_host / MIB
                ));
            }
            n
        }
    };
    let aligned = raw & !(PAGE_SIZE - 1);
    if aligned < MIN_BYTES {
        return Err(format!("RAM too small for zram ({} MiB)", mem_total_bytes / MIB));
    }
    Ok(Some(aligned))
}

/// Parse a `Key: <n> kB` field from `/proc/meminfo` into bytes.
pub fn meminfo_bytes(meminfo: &str, key: &str) -> Option<u64> {
    let prefix = format!("{key}:");
    for line in meminfo.lines() {
        let Some(rest) = line.strip_prefix(&prefix) else { continue };
        let val: u64 = rest.split_whitespace().next()?.parse().ok()?;
        return val.checked_mul(1024);
    }
    None
}

pub fn mem_total_bytes(meminfo: &str) -> Option<u64> {
    meminfo_bytes(meminfo, "MemTotal")
}

pub fn mem_available_bytes(meminfo: &str) -> Option<u64> {
    meminfo_bytes(meminfo, "MemAvailable")
}

/// Whether `/proc/swaps` currently lists `device`, returning its used bytes if active.
pub fn swap_used_bytes(swaps: &str, device: &str) -> Option<u64> {
    for line in swaps.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let Some(name) = cols.next() else { continue };
        if name != device {
            continue;
        }
        let _kind = cols.next()?;
        let _size_kb = cols.next()?;
        let used_kb: u64 = cols.next()?.parse().ok()?;
        return used_kb.checked_mul(1024);
    }
    None
}

/// Extract the bracketed active algorithm from `/sys/block/zram0/comp_algorithm`
/// (e.g. `lzo [zstd] lz4` -> `"zstd"`).
pub fn active_algorithm(comp_algorithm: &str) -> String {
    comp_algorithm
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix('[')?.strip_suffix(']'))
        .unwrap_or("")
        .to_string()
}

/// Parse the first three columns of `/sys/block/zram0/mm_stat`:
/// `orig_data_size`, `compr_data_size`, `mem_used_total` (all in bytes).
pub fn parse_mm_stat(mm_stat: &str) -> (u64, u64, u64) {
    let mut cols = mm_stat.split_whitespace().filter_map(|t| t.parse::<u64>().ok());
    let orig = cols.next().unwrap_or(0);
    let compr = cols.next().unwrap_or(0);
    let mem_used = cols.next().unwrap_or(0);
    (orig, compr, mem_used)
}

/// Observe live `/dev/zram0` state from `sys` (`/sys`) and `proc_root` (`/proc`).
pub fn observe(sys: &Path, proc_root: &Path) -> ZramStatus {
    let swaps = fs::read_to_string(proc_root.join("swaps")).unwrap_or_default();
    let swap_used = swap_used_bytes(&swaps, DEVICE);
    let active = swap_used.is_some();
    let zdir = sys.join("block/zram0");
    let disksize = fs::read_to_string(zdir.join("disksize"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let algorithm = fs::read_to_string(zdir.join("comp_algorithm"))
        .map(|s| active_algorithm(&s))
        .unwrap_or_default();
    let (orig_data_size, compr_data_size, mem_used_total) = fs::read_to_string(zdir.join("mm_stat"))
        .map(|s| parse_mm_stat(&s))
        .unwrap_or((0, 0, 0));
    ZramStatus {
        active,
        device: if active { DEVICE.to_string() } else { String::new() },
        algorithm,
        disksize,
        swap_used: swap_used.unwrap_or(0),
        orig_data_size,
        compr_data_size,
        mem_used_total,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_specs() {
        assert_eq!(parse_spec("auto"), Ok(ZramSpec::Auto));
        assert_eq!(parse_spec("off"), Ok(ZramSpec::Off));
        assert_eq!(parse_spec("16M"), Ok(ZramSpec::Bytes(16 * MIB)));
        assert_eq!(parse_spec("512MiB"), Ok(ZramSpec::Bytes(512 * MIB)));
        assert_eq!(parse_spec("4G"), Ok(ZramSpec::Bytes(4 * GIB)));
        assert_eq!(parse_spec("16GiB"), Ok(ZramSpec::Bytes(16 * GIB)));
        assert_eq!(parse_spec("1024G"), Ok(ZramSpec::Bytes(TIB)));

        for bad in ["", "AUTO", "0G", "0M", "15M", "1025G", "4GB", "4g", "-4G", "016M", "abc", "4.5G"]
        {
            assert!(parse_spec(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn resolves_auto_and_explicit_sizes() {
        // 1 GiB QEMU VM -> 512 MiB
        assert_eq!(resolve_size(ZramSpec::Auto, GIB), Ok(Some(512 * MIB)));
        // 32 GiB koeurax -> 16 GiB cap
        assert_eq!(resolve_size(ZramSpec::Auto, 32 * GIB), Ok(Some(16 * GIB)));
        // 128 GiB novus -> 16 GiB cap
        assert_eq!(resolve_size(ZramSpec::Auto, 128 * GIB), Ok(Some(16 * GIB)));
        // Unaligned RAM aligns down to 4 KiB
        assert_eq!(resolve_size(ZramSpec::Auto, 960 * MIB + 12345), Ok(Some(480 * MIB + 4096)));
        assert_eq!(resolve_size(ZramSpec::Off, 128 * GIB), Ok(None));
        assert_eq!(resolve_size(ZramSpec::Bytes(4 * GIB), 128 * GIB), Ok(Some(4 * GIB)));
        // Explicit size > 2x RAM is refused
        assert!(resolve_size(ZramSpec::Bytes(16 * GIB), GIB).is_err());
        // Tiny RAM below 32 MiB cannot satisfy 16 MiB minimum
        assert!(resolve_size(ZramSpec::Auto, 24 * MIB).is_err());
    }

    #[test]
    fn parses_meminfo_swaps_and_sysfs() {
        let mi = "MemTotal:       131825756 kB\nMemFree:        56810568 kB\nMemAvailable:   77919008 kB\n";
        assert_eq!(mem_total_bytes(mi), Some(131825756 * 1024));
        assert_eq!(mem_available_bytes(mi), Some(77919008 * 1024));

        let swaps = "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n/dev/zram0                              partition\t16777212\t1024\t\t100\n";
        assert_eq!(swap_used_bytes(swaps, "/dev/zram0"), Some(1024 * 1024));
        assert_eq!(swap_used_bytes(swaps, "/dev/zram1"), None);

        assert_eq!(active_algorithm("lzo-rle [zstd] lz4\n"), "zstd");
        assert_eq!(parse_mm_stat("409600 102400 131072 0 131072 0 0 0 0\n"), (409600, 102400, 131072));
    }

    #[test]
    fn observes_live_zram_from_fake_sys_and_proc() {
        let d = tempfile::tempdir().unwrap();
        let sys = d.path().join("sys");
        let proc_root = d.path().join("proc");
        fs::create_dir_all(sys.join("block/zram0")).unwrap();
        fs::create_dir_all(&proc_root).unwrap();
        fs::write(sys.join("block/zram0/disksize"), "536870912\n").unwrap();
        fs::write(sys.join("block/zram0/comp_algorithm"), "[zstd]\n").unwrap();
        fs::write(sys.join("block/zram0/mm_stat"), "8388608 2097152 2621440 0 0 0 0 0 0\n").unwrap();
        fs::write(
            proc_root.join("swaps"),
            "Filename Type Size Used Priority\n/dev/zram0 partition 524284 8192 100\n",
        )
        .unwrap();

        let st = observe(&sys, &proc_root);
        assert!(st.active);
        assert_eq!(st.device, "/dev/zram0");
        assert_eq!(st.algorithm, "zstd");
        assert_eq!(st.disksize, 536870912);
        assert_eq!(st.swap_used, 8192 * 1024);
        assert_eq!(st.orig_data_size, 8388608);
        assert_eq!(st.compr_data_size, 2097152);
        assert_eq!(st.mem_used_total, 2621440);
        assert_eq!(st.error, None);
    }
}
