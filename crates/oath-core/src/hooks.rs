use crate::id::ObjectId;
use crate::kinds::{Dev, DevActual, Host, Net, Pkg, PkgActual, Ssh, SshActual};
use crate::Result;

#[derive(Clone, Debug)]
pub struct Actor {
    pub uid: u32,
    pub tty: String,
    /// The tool that ran `oath` for this actor (`mcp:<client>`), from the
    /// hidden `--via`. Self-reported: it labels log lines, nothing more.
    pub via: Option<String>,
}

impl Actor {
    pub fn unknown() -> Self {
        Self { uid: 0, tty: "unknown".into(), via: None }
    }

    /// PID 1's rollback of an apply nobody kept.
    pub fn probation() -> Self {
        Self { uid: 0, tty: "probation".into(), via: None }
    }

    pub fn current() -> Self {
        let uid = libc_uid();
        let tty = std::fs::read_link("/proc/self/fd/0")
            .ok()
            .and_then(|p| p.to_str().map(|s| s.to_string()))
            .filter(|s| s.starts_with("/dev/") || s.contains("tty") || s.contains("pts"))
            .unwrap_or_else(|| "unknown".into());
        Self { uid, tty, via: None }
    }
}

fn libc_uid() -> u32 {
    #[cfg(unix)]
    {
        extern "C" {
            fn getuid() -> u32;
        }
        unsafe { getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

#[derive(Clone, Debug, Default)]
pub struct ApplyReport {
    pub generation: u64,
    pub ids: Vec<String>,
    pub rebooting: bool,
    pub halting: bool,
    pub sleeping: bool,
    /// Seconds the apply is on probation (it can cut off SSH), if it is.
    pub probation: Option<u64>,
    /// Only `host:local` power changed: no generation was taken.
    pub power_only: bool,
    /// `host:local.power=sleep` slept and woke.
    pub slept: Option<Slept>,
}

/// One sleep: how the machine slept, what could wake it, and when it woke.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Slept {
    /// `/sys/power/mem_sleep`'s choice: `deep` (S3) or `s2idle`.
    pub state: String,
    /// RFC 3339, as it went to sleep and as it woke.
    pub at: String,
    pub woke: String,
    /// What was armed to wake it: each keyboard and mouse, and `net0`
    /// when `net:net0.wake` is on.
    pub wake: Vec<String>,
    /// The devices that counted a wake event while it slept. Often none:
    /// not every platform says.
    pub woken_by: Vec<String>,
}

pub trait ApplyHooks {
    /// Keep a read-only copy of the catalog as it is now, as `generation`.
    fn snapshot(&self, generation: u64) -> Result<()>;
    /// The catalog root inside `generation`'s snapshot (read-only). Undo
    /// copies spec files out of it.
    fn snapshot_catalog(&self, generation: u64) -> Result<std::path::PathBuf>;
    /// `previous` is the spec applied last (none on a first apply): what
    /// `mounts` unmounts or remounts against.
    fn converge_host(&self, desired: &Host, previous: Option<&Host>) -> Result<Host>;
    fn notify_init(&self) -> Result<()>;
    fn reboot(&self) -> Result<()>;
    fn halt(&self) -> Result<()>;
    /// Suspend to RAM and return on wake.
    fn sleep(&self) -> Result<Slept> {
        Ok(Slept::default())
    }
    /// Refuse, before any generation, a `net` spec this machine's NIC
    /// cannot take: `wake` on a driver without Wake-on-LAN.
    fn check_net(&self, _desired: &Net) -> Result<()> {
        Ok(())
    }
    /// After notify, wait until svc actual matches `enabled`. Default: no-op.
    fn wait_converge(&self, _id: &ObjectId, _enabled: bool) -> Result<()> {
        Ok(())
    }
    fn converge_pkg(&self, _id: &ObjectId, desired: &Pkg) -> Result<PkgActual> {
        Ok(PkgActual {
            present: desired.present,
            links: Vec::new(),
            removable: true,
            url: desired.url.clone(),
            hash: desired.hash.clone(),
            realizations: Vec::new(),
            needs: desired.needs.clone(),
            description: desired.description.clone(),
            home: desired.home.clone(),
            category: desired.category.clone(),
            source: desired.source.clone(),
            components: Vec::new(),
            advisories: None,
            verified: None,
        })
    }
    fn converge_net(&self, _id: &ObjectId, desired: &Net) -> Result<Net> {
        Ok(desired.clone())
    }
    fn converge_ssh(&self, _id: &ObjectId, desired: &Ssh) -> Result<SshActual> {
        Ok(SshActual { authorized: desired.authorized.clone(), host_key: false })
    }
    fn converge_dev(&self, id: &ObjectId, desired: &Dev) -> Result<DevActual> {
        if !desired.present {
            return Err(crate::Error::hint(format!("{id} is not removable"), "oath schema dev"));
        }
        let (class, node) = match id.name.as_str() {
            "net0" => ("net", "/sys/class/net/net0"),
            "ttyS0" => ("tty", "/dev/ttyS0"),
            "card0" => ("drm", "/dev/dri/card0"),
            "kbd0" => ("input", "/dev/input/event0"),
            "mouse0" => ("input", "/dev/input/event1"),
            _ => ("unknown", ""),
        };
        Ok(DevActual {
            present: true,
            class: class.into(),
            node: node.into(),
            ..Default::default()
        })
    }
}

pub struct NullHooks;

impl ApplyHooks for NullHooks {
    fn snapshot(&self, _generation: u64) -> Result<()> {
        Ok(())
    }
    fn snapshot_catalog(&self, generation: u64) -> Result<std::path::PathBuf> {
        Err(crate::Error::Msg(format!("no snapshot of generation {generation} (NullHooks)")))
    }
    fn converge_host(&self, desired: &Host, _previous: Option<&Host>) -> Result<Host> {
        Ok(Host {
            hostname: desired.hostname.clone(),
            power: crate::kinds::HostPower::Run,
            env: desired.env.clone(),
            timezone: desired.timezone.clone(),
            hosts: desired.hosts.clone(),
            origins: desired.origins.clone(),
            profile: desired.profile.clone(),
            publishers: desired.publishers.clone(),
            mounts: desired.mounts.clone(),
            module_options: desired.module_options.clone(),
            seat_hid: desired.seat_hid.clone(),
            autologin: desired.autologin,
            zram: desired.zram.clone(),
            zram_status: None,
        })
    }
    fn notify_init(&self) -> Result<()> {
        Ok(())
    }
    fn reboot(&self) -> Result<()> {
        Ok(())
    }
    fn halt(&self) -> Result<()> {
        Ok(())
    }
}
