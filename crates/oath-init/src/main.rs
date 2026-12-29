//! PID 1. Mounts, hostname from the catalog, supervises svc:*, reaps.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use nix::mount::{mount, MsFlags};
use nix::sys::wait::{waitpid, WaitStatus};
use nix::unistd::{sethostname, Pid};
use oath_core::{seed, tel, Catalog, Host, ObjectId, BTRFS_TOP, DEFAULT_ROOT};
use serde_json::json;

mod gpu;
mod hotplug;
mod modules;
mod probation;
mod resume;
mod rootdev;
mod shutdown;
mod splash;
mod supervise;

/// Lines logged before `/oath/log` exists (the initrd stage), written out
/// ahead of the first line that can be.
static EARLY: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
const EARLY_MAX: usize = 64 * 1024;

/// To the console, and to `/oath/log/init.log` once the catalog is mounted
/// (`oath logs`).
pub(crate) fn log(msg: &str) {
    let _ = writeln!(std::io::stderr(), "oath-init: {msg}");
    let line = format!("{} {msg}\n", oath_core::now_rfc3339());
    let Ok(mut early) = EARLY.lock() else { return };
    if !Path::new(supervise::LOG_ROOT).is_dir() {
        if early.len() + line.len() <= EARLY_MAX {
            early.extend_from_slice(line.as_bytes());
        }
        return;
    }
    early.extend_from_slice(line.as_bytes());
    supervise::append_log("init", &std::mem::take(&mut *early));
}

fn kver() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_string()
}

fn main() {
    // The kernel runs this binary as its modprobe helper too, the DHCP
    // client's hook as `net-lease`, and people as `reboot`, `halt` and
    // `poweroff`.
    let mut args = std::env::args();
    match args.next().as_deref().map(|a| a.rsplit('/').next().unwrap_or(a)) {
        Some("modprobe") => {
            std::process::exit(modules::modprobe_main(&args.collect::<Vec<_>>()));
        }
        Some(cmd @ ("reboot" | "halt" | "poweroff")) => {
            std::process::exit(shutdown::command_main(cmd, &args.collect::<Vec<_>>()));
        }
        Some("net-lease") => {
            let event = args.next().unwrap_or_default();
            let env = |k: &str| std::env::var(k).ok();
            if let Err(e) = oath_core::record_lease(Path::new(DEFAULT_ROOT), &event, &env) {
                eprintln!("net-lease: {e}");
            }
            // Never fail the client's script over a status file.
            std::process::exit(0);
        }
        _ => {}
    }
    // A binary PID 1 may re-execute into reads the state first (R73).
    if args.next().as_deref() == Some(resume::REHEARSE) {
        std::process::exit(resume::rehearse_main(args.next().as_deref()));
    }
    // A panic in PID 1 panics the kernel; `panic=` on the command line
    // then reboots. Say why first.
    std::panic::set_hook(Box::new(|info| {
        log(&format!("panic: {info}"));
        splash::fail(&format!("PID 1 failed: {info}"));
        tel("init", "panic", json!({ "msg": info.to_string() }));
    }));
    shutdown::install();
    if let Err(e) = real_main() {
        log(&format!("fatal: {e}"));
        tel("init", "fatal", json!({ "err": e }));
        splash::fail(&format!("Boot failed: {e}. A shell waits on the serial console."));
        fallback();
    }
}

/// The schema files describe the binaries on this machine, so an upgraded
/// oath brings its schemas with it, across a re-exec as well as a boot: a
/// new kind exists only once its schema does.
fn write_schemas() {
    match oath_core::write_schemas(Path::new(DEFAULT_ROOT)) {
        Ok(files) if !files.is_empty() => log(&format!("schema: wrote {}", files.join(" "))),
        Ok(_) => {}
        Err(e) => log(&format!("schema: {e}")),
    }
}

/// Each machine has its own id, in /etc before any service starts. A PID 1
/// from before that wrote one fixed id for every machine, so an image that
/// takes over by re-exec (R73) writes this one too, before it says it took
/// over: an updated machine has its own id at once, not at its next boot.
/// Where the id is there and /etc has it, nothing is written.
fn write_machine_id() {
    match machine_id(Path::new(oath_core::MACHINE_ID), Path::new(ETC_MACHINE_ID)) {
        Ok(true) => log(&format!("made this machine's id ({})", oath_core::MACHINE_ID)),
        Ok(false) => {}
        Err(e) => log(&format!("machine id: {e}")),
    }
}

const INOTIFY_MAX_USER_INSTANCES_PATH: &str = "/proc/sys/fs/inotify/max_user_instances";
const INOTIFY_MAX_USER_INSTANCES: u64 = 1024;

/// Raise `fs.inotify.max_user_instances` to at least `1024` (R97). The kernel
/// scales `max_user_watches` by RAM, but leaves `max_user_instances` at 128
/// per UID, which a single-seat desk running Sola and coding agents as `home`
/// exhausts. Runs at boot and on a PID 1 take-over (R73) so an update without
/// a reboot lifts it at once, without lowering a higher value an owner set.
fn raise_inotify_instances() {
    match raise_sysctl_min(Path::new(INOTIFY_MAX_USER_INSTANCES_PATH), INOTIFY_MAX_USER_INSTANCES) {
        Ok(Some(was)) => {
            log(&format!("fs.inotify.max_user_instances: {was} -> {INOTIFY_MAX_USER_INSTANCES}"));
        }
        Ok(None) => {}
        Err(e) => log(&format!("fs.inotify.max_user_instances: {e}")),
    }
}

/// Write `floor` to `path` when its current integer value is below `floor`,
/// returning `Ok(Some(previous))` when changed and `Ok(None)` when already at
/// or above `floor`.
fn raise_sysctl_min(path: &Path, floor: u64) -> Result<Option<u64>, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let cur: u64 = raw
        .trim()
        .parse()
        .map_err(|e| format!("{}: {:?}: {e}", path.display(), raw.trim()))?;
    if cur >= floor {
        return Ok(None);
    }
    fs::write(path, format!("{floor}\n")).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Some(cur))
}

fn real_main() -> Result<(), String> {
    if resume::resuming() {
        // A binary PID 1 re-executed into that cannot take the state goes
        // back to the one that handed it over (R73).
        let why = match std::panic::catch_unwind(resume::take) {
            Ok(Ok(r)) => {
                write_machine_id();
                raise_inotify_instances();
                open_video_nodes();
                resume::announce(&r.why);
                write_schemas();
                run(r.sup, r.listener, hotplug::Hotplug::from_socket(r.uevents), r.resumes);
            }
            Ok(Err(e)) => e,
            Err(_) => "it panicked taking the state".to_string(),
        };
        resume::back(&why);
        return Err(why);
    }
    tel("init", "boot", json!({ "pid": std::process::id(), "kver": kver() }));
    ensure_mount("proc", "/proc", "proc");
    ensure_mount("sysfs", "/sys", "sysfs");
    ensure_mount("devtmpfs", "/dev", "devtmpfs");
    // Filesystems and code pages load when the kernel asks for them.
    let _ = fs::write("/proc/sys/kernel/modprobe", modules::HELPER);
    // ICMP echo sockets for every group: `ping` works as home with no
    // setuid bit or capability.
    let _ = fs::write("/proc/sys/net/ipv4/ping_group_range", "0 2147483647");
    // The kernel's link protections, off by default and on in every other
    // distribution: no following another user's symlink, or hard-linking
    // a file one cannot write, in a sticky world-writable directory (/tmp),
    // and no opening another's FIFO or file there with O_CREAT.
    for (k, v) in [
        ("protected_symlinks", "1"),
        ("protected_hardlinks", "1"),
        ("protected_fifos", "1"),
        ("protected_regular", "1"),
    ] {
        let _ = fs::write(format!("/proc/sys/fs/{k}"), v);
    }
    raise_inotify_instances();
    mount_devpts();
    unix_floor();
    splash::open();

    if cmdline_flag("oath.install") {
        return install_ramdisk();
    }
    let hot = hotplug::Hotplug::open();

    if !Path::new("/oath/INDEX.md").exists() {
        splash::say("Loading drivers");
        load_modules(true);
        let dev = root_dev();
        let sub = root_subvol();
        splash::say(&format!("Mounting the root {dev} ({sub})"));
        mount_root(&dev, &sub).map_err(|e| {
            if Path::new(&dev).exists() {
                e
            } else {
                format!(
                    "the root disk {dev} did not appear in {} s (disks: {})",
                    ROOT_WAIT.as_secs(),
                    splash::disks()
                )
            }
        })?;
        tel("init", "mounted", json!({ "dev": dev, "subvol": sub }));
    }

    let _ = fs::create_dir_all("/oath/run");
    let _ = fs::create_dir_all("/oath/log");
    let _ = fs::create_dir_all("/tmp");
    let _ = fs::create_dir_all("/root");
    // Every boot starts with the desk (R42): a turn of the console ends with
    // the boot it was taken in.
    let seat = Path::new(oath_core::login::SEAT_FILE);
    if let Err(e) = oath_core::login::Seat::reset(seat) {
        log(&format!("{}: {e}; the seat stays as it was", seat.display()));
    }
    write_machine_id();
    mount_toplevel();
    mount_home();
    mount_work();
    mount_status();

    splash::say("Reading the catalog");
    // Seed only a machine with no catalog at all. A missing INDEX.md is
    // regenerated, never a reason to throw the catalog away.
    if !Path::new("/oath/objects").is_dir() {
        let _ = seed(Path::new(DEFAULT_ROOT));
        log("seeded empty catalog");
        tel("init", "seeded", json!({}));
    }
    // Boot-time catalog writes hold the lock; svc status later does not.
    let boot_lock = Catalog::open(DEFAULT_ROOT).and_then(|c| c.lock());
    if let Err(e) = &boot_lock {
        log(&format!("catalog lock: {e}"));
    }
    // A catalog from before R14 kept status in its object directories.
    if let (Ok(cat), Ok(lock)) = (Catalog::open(DEFAULT_ROOT), &boot_lock) {
        match cat.migrate(lock) {
            Ok(0) => {}
            Ok(n) => log(&format!("catalog: {n} objects moved to applied.json and status/")),
            Err(e) => log(&format!("catalog migrate: {e}")),
        }
    }
    write_schemas();
    if !Path::new("/oath/INDEX.md").exists() {
        if let Ok(c) = Catalog::open(DEFAULT_ROOT) {
            let _ = c.write_index();
        }
    }

    apply_host();
    // Ethernet first. Do not insmod amdgpu before dhcp/sshd — on canto
    // there is no simpledrm, so a "defer KMS" pass that still required
    // firmware_fb_live() would load amdgpu and hang the NIC forever.
    splash::say("Loading drivers");
    load_modules(true);
    setup_zram();
    splash::say("Starting the network");
    apply_net();
    // The inventory is what sysfs has (net0 is named by now).
    if let (Ok(cat), Ok(lock)) = (Catalog::open(DEFAULT_ROOT), &boot_lock) {
        hotplug::sync(&cat, lock);
    }
    // A USB disk can take a few seconds more: hotplug mounts it then.
    splash::say("Mounting disks");
    mount_host(true);
    ensure_home();
    if let Err(e) = oath_core::seat::ensure_void_home() {
        log(&format!("{}: {e}", oath_core::seat::VOID_HOME));
    }
    if let Err(e) = oath_core::seat::ensure_work_home() {
        log(&format!("{}: {e}", oath_core::seat::WORK_HOME));
    }
    inject_ssh_from_host();
    apply_ssh();
    // Packages, plans and the generation: observed from the store and /bin.
    splash::say("Reading the packages");
    if let (Ok(cat), Ok(lock)) = (Catalog::open(DEFAULT_ROOT), &boot_lock) {
        if let Err(e) = cat.observe(lock, Path::new("/bin")) {
            log(&format!("catalog observe: {e}"));
        }
    }
    drop(boot_lock);
    // Listen before the first service starts: an `oath apply` that comes
    // in over SSH while boot finishes waits in the backlog, not lost.
    let sock_path = "/oath/run/init.sock";
    let _ = fs::remove_file(sock_path);
    let listener = UnixListener::bind(sock_path).map_err(|e| e.to_string())?;
    let _ = listener.set_nonblocking(true);
    let mut sup = supervise::Supervisor::new();
    // sshd and DHCP first, then the deferred KMS and sound modules.
    splash::say("Starting services");
    sup.converge();
    // What the kernel has said so far is in its log before a display
    // driver loads.
    sup.follow_kernel();
    sup.pump_logs();
    splash::say("Loading display and sound drivers");
    load_modules(false);
    fallback_display();
    splash::done();

    log("ready");
    tel("init", "ready", json!({ "kver": kver() }));
    // The store's integrity, once a boot, off the boot path: every linked
    // package tree is hashed again against its pin.
    sup.run_task("verify", &["/bin/oath", "verify", "--quiet"]);
    // What no package prescribes goes, once a boot (R62): nothing an older
    // pin ran is still running now.
    sup.run_task("reap", &["/bin/oath", "--confirm", "reap", "--boot"]);
    resume::announce("boot");
    run(sup, listener, hot, Vec::new())
}

/// The main loop. A panic in one pass does not take the machine down:
/// PID 1 hands its state to a fresh copy of itself (`resume`), and only
/// reboots when that keeps happening. An `upgrade` hands it to a new
/// binary (R73) and returns only when that did not happen.
fn run(
    mut sup: supervise::Supervisor,
    listener: UnixListener,
    mut hot: hotplug::Hotplug,
    resumes: Vec<f64>,
) -> ! {
    let mut probation = probation::Watch::default();
    // A PID 1 resumed from one that kept no kernel log starts it here.
    sup.follow_kernel();
    loop {
        let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let up = step(&mut sup, &listener, &mut probation, &mut hot);
            // Between passes, services' output is read as it comes.
            if up.is_none() {
                sup.pump_until(Instant::now() + Duration::from_millis(100));
            }
            up
        }));
        match pass {
            Err(_) => {
                resume::handoff(&mut sup, listener, hot.take_socket(), resumes);
                shutdown::finish(&mut sup, shutdown::Mode::Reboot);
            }
            Ok(Some(req)) => resume::upgrade(&mut sup, &listener, &mut hot, &resumes, req),
            Ok(None) => {}
        }
    }
}

/// One pass; an `upgrade` request is the caller's to carry out, outside
/// the pass.
fn step(
    sup: &mut supervise::Supervisor,
    listener: &UnixListener,
    probation: &mut probation::Watch,
    hot: &mut hotplug::Hotplug,
) -> Option<resume::Upgrade> {
    if let Some(mode) = shutdown::requested() {
        shutdown::finish(sup, mode);
    }
    sup.reap();
    sup.pump_logs();
    sup.start_due();
    probation.tick(sup);
    hot.tick();
    mount_exports(sup);
    let Ok((mut s, _)) = listener.accept() else { return None };
    let mut buf = [0u8; 4096];
    let n = s.read(&mut buf).unwrap_or(0);
    // The harness's way to prove a panic is survived; root only.
    if buf[..n].starts_with(b"panic") && peer_uid(&s) == Some(0) {
        panic!("asked to over init.sock");
    }
    // `oath update`'s new PID 1 (R73); root only.
    if buf[..n].starts_with(b"upgrade") {
        let msg = String::from_utf8_lossy(&buf[..n]);
        let req = match (peer_uid(&s), resume::parse_request(&msg)) {
            (Some(0), Ok((path, hash))) => return Some(resume::Upgrade { path, hash, reply: s }),
            (Some(0), Err(e)) => e,
            _ => "root only".to_string(),
        };
        log(&format!("upgrade: refused: {req}"));
        let _ = s.write_all(format!("refused: {req}\n").as_bytes());
        return None;
    }
    tel("init", "converge", json!({ "bytes": n }));
    // An update's apply leaves the seat's services running (R42).
    sup.converge_keeping(buf[..n].starts_with(b"converge keep-seat"));
    // An apply may have named an export: look again now.
    *EXPORTS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let _ = s.write_all(b"ok\n");
    None
}

fn peer_uid(s: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let ok = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    } == 0;
    ok.then_some(cred.uid)
}

fn ensure_mount(fstype: &str, target: &str, source: &str) {
    if Path::new(target).join("self").exists() || Path::new(target).join("block").exists() {
        return;
    }
    let _ = fs::create_dir_all(target);
    let _ = mount(Some(source), target, Some(fstype), MsFlags::empty(), None::<&str>);
}

/// sshd (OpenSSH) allocates PTYs through `/dev/ptmx` on this devpts. Kernel
/// default is `mode=600,ptmxmode=000`, which refuses interactive SSH for `home`.
fn mount_devpts() {
    let _ = fs::create_dir_all("/dev/pts");
    let opts = "mode=0666,ptmxmode=0666";
    if !mounted("/dev/pts") {
        let _ = mount(Some("devpts"), "/dev/pts", Some("devpts"), MsFlags::empty(), Some(opts));
    }
    let _ = mount(Some("devpts"), "/dev/pts", Some("devpts"), MsFlags::MS_REMOUNT, Some(opts));
    open_dev_nodes();
}

/// The nodes every user needs (`/dev/null`, `/dev/urandom`, …) are 0666
/// and `/dev/tty1` is home's, whatever devtmpfs made them; this runs
/// after every pass.
fn open_dev_nodes() {
    for n in [
        "/dev/null",
        "/dev/zero",
        "/dev/full",
        "/dev/tty",
        "/dev/ptmx",
        "/dev/random",
        "/dev/urandom",
        "/dev/net/tun",
    ] {
        let _ = fs::set_permissions(n, fs::Permissions::from_mode(0o666));
    }
    // The screen's terminal is the seat's: `svc:screen` runs as home.
    let tty = "/dev/tty1";
    let _ = std::os::unix::fs::chown(tty, Some(oath_core::seat::UID), Some(oath_core::seat::GID));
    let _ = fs::set_permissions(tty, fs::Permissions::from_mode(0o600));
    open_render_nodes();
    open_sound_nodes();
    open_video_nodes();
    open_input_nodes();
    open_kvm_node();
    open_nvidia_nodes();
}

/// NVIDIA's driver (R34) makes no device nodes (its installer's
/// nvidia-modprobe does), so PID 1 makes them once its modules are in,
/// open to everyone as the render nodes are: GL, Vulkan and CUDA clients
/// open them themselves. `/dev/nvidiactl` (c 195:255), `/dev/nvidia<N>`
/// for each GPU's minor, `/dev/nvidia-modeset` (195:254) and
/// `/dev/nvidia-uvm` and `-uvm-tools` (the major `/proc/devices` gives).
pub(crate) fn open_nvidia_nodes() {
    let Ok(gpus) = fs::read_dir("/proc/driver/nvidia/gpus") else { return };
    let mut nodes = vec![("nvidiactl".to_string(), 195, 255)];
    for g in gpus.flatten() {
        let info = fs::read_to_string(g.path().join("information")).unwrap_or_default();
        if let Some(minor) = nvidia_minor(&info) {
            nodes.push((format!("nvidia{minor}"), 195, minor));
        }
    }
    if Path::new("/sys/module/nvidia_modeset").is_dir() {
        nodes.push(("nvidia-modeset".into(), 195, 254));
    }
    let devices = fs::read_to_string("/proc/devices").unwrap_or_default();
    if let Some(major) = char_major(&devices, "nvidia-uvm") {
        nodes.push(("nvidia-uvm".into(), major, 0));
        nodes.push(("nvidia-uvm-tools".into(), major, 1));
    }
    for (name, major, minor) in nodes {
        let p = Path::new("/dev").join(name);
        if p.symlink_metadata().is_err() {
            let _ = nix::sys::stat::mknod(
                &p,
                nix::sys::stat::SFlag::S_IFCHR,
                nix::sys::stat::Mode::from_bits_truncate(0o666),
                libc::makedev(major, minor),
            );
        }
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o666));
    }
}

/// The `Device Minor:` of a `/proc/driver/nvidia/gpus/*/information`.
fn nvidia_minor(info: &str) -> Option<u32> {
    info.lines().find_map(|l| l.strip_prefix("Device Minor:")?.trim().parse().ok())
}

/// A character device's major in `/proc/devices`.
fn char_major(devices: &str, name: &str) -> Option<u32> {
    devices
        .lines()
        .skip_while(|l| !l.starts_with("Character devices:"))
        .take_while(|l| !l.starts_with("Block devices:"))
        .find_map(|l| {
            let (major, n) = l.trim().split_once(' ')?;
            (n.trim() == name).then(|| major.parse().ok()).flatten()
        })
}

/// `/dev/kvm` is root:home 0660 (R33), so the build host's QEMU harness
/// runs as `home` with KVM. The node appears when coldplug loads
/// kvm-intel or kvm-amd for the CPU; a machine without virtualization
/// has none, and gets none.
pub(crate) fn open_kvm_node() {
    let kvm = Path::new("/dev/kvm");
    if kvm.exists() {
        let _ = std::os::unix::fs::chown(kvm, Some(0), Some(oath_core::seat::GID));
        let _ = fs::set_permissions(kvm, fs::Permissions::from_mode(0o660));
    }
}

/// Sound devices belong to the seat: `/dev/snd/*` is root:home 0660, so
/// the desk's PipeWire (as `home`) opens them.
pub(crate) fn open_sound_nodes() {
    let Ok(dir) = fs::read_dir("/dev/snd") else { return };
    for e in dir.flatten() {
        let p = e.path();
        if p.is_dir() {
            continue;
        }
        let _ = std::os::unix::fs::chown(&p, None, Some(oath_core::seat::GID));
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o660));
    }
}

/// V4L2 video nodes belong to the seat: each `/dev/video<N>` under
/// `/sys/class/video4linux` is root:home 0660, so processes as `home`
/// (browser, desk apps) open V4L2 cameras directly while `work` and `void`
/// do not. `/dev/media*` stays root's.
pub(crate) fn open_video_nodes() {
    open_video_nodes_with(
        Path::new("/sys"),
        Path::new("/dev"),
        |p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_char_device()),
        |p| {
            let _ = std::os::unix::fs::chown(p, Some(0), Some(oath_core::seat::GID));
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o660));
        },
    );
}

fn open_video_nodes_with(
    sys: &Path,
    dev: &Path,
    mut is_char: impl FnMut(&Path) -> bool,
    mut apply: impl FnMut(&Path),
) {
    for name in video_node_names(sys) {
        let p = dev.join(&name);
        if is_char(&p) {
            apply(&p);
        }
    }
}

/// V4L2 video device names (`video<N>`) currently registered under
/// `<sys>/class/video4linux`.
fn video_node_names(sys: &Path) -> Vec<String> {
    let Ok(dir) = fs::read_dir(sys.join("class/video4linux")) else { return Vec::new() };
    let mut names: Vec<String> = dir
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            is_video_node_name(&name).then_some(name)
        })
        .collect();
    names.sort();
    names
}

fn is_video_node_name(name: &str) -> bool {
    name.strip_prefix("video")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Game controllers belong to the seat (R30): their nodes are root:home
/// 0660, so Steam (as `home`) reads them, and so is `/dev/uinput`, where
/// Steam Input makes its virtual pads. `/dev/uinput` is a static node
/// ([`make_static_nodes`]): opening it asks the kernel for
/// `char-major-10-223`, and the module loads then. So are the vendor
/// interfaces of the HID devices `host:local.seat_hid` lists (R71). Other
/// input nodes stay root's; seatd opens those.
pub(crate) fn open_input_nodes() {
    let uinput = Path::new("/dev/uinput");
    if uinput.symlink_metadata().is_ok() {
        let _ = std::os::unix::fs::chown(uinput, Some(0), Some(oath_core::seat::GID));
        let _ = fs::set_permissions(uinput, fs::Permissions::from_mode(0o660));
    }
    let seat_hid = oath_core::hid::applied_seat_hid(Path::new(DEFAULT_ROOT));
    oath_core::hid::open_nodes(Path::new("/sys"), Path::new("/dev"), &seat_hid);
}

/// GPU render nodes are open to every process: GL clients and wlroots
/// open them themselves. Display (`card*`) and input nodes but game
/// controllers' stay root's; seatd opens those for the desk.
pub(crate) fn open_render_nodes() {
    let Ok(dir) = fs::read_dir("/dev/dri") else { return };
    for e in dir.flatten() {
        if e.file_name().to_string_lossy().starts_with("renderD") {
            let _ = fs::set_permissions(e.path(), fs::Permissions::from_mode(0o666));
        }
    }
}

/// The static nodes of modules not yet loaded (`modules::Index::
/// static_nodes`), root:root 0600 as devtmpfs makes them: `/dev/uhid`, so
/// BlueZ's first open loads `uhid` and an LE pad or keyboard connects.
/// [`open_dev_nodes`] opens those the seat or everyone gets. A loaded
/// module's node is devtmpfs's already, and a node made here stays when its
/// module unloads, as udev's static nodes do.
fn make_static_nodes(idx: &modules::Index) {
    use nix::sys::stat::{mknod, Mode, SFlag};
    for n in idx.static_nodes() {
        let p = Path::new("/dev").join(&n.name);
        if p.symlink_metadata().is_ok() {
            continue;
        }
        if let Some(dir) = p.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let kind = if n.block { SFlag::S_IFBLK } else { SFlag::S_IFCHR };
        let _ = mknod(&p, kind, Mode::from_bits_truncate(0o600), libc::makedev(n.major, n.minor));
    }
}

/// Present packages' firmware (`modules::package_firmware`) is linked
/// under `/run/oath/firmware`, which the kernel searches before
/// `/lib/firmware`: NVIDIA's closed driver finds its GSP firmware there.
/// The initrd has no catalog, so it links none.
fn link_package_firmware() {
    let dirs = modules::package_firmware(Path::new("/oath"));
    if modules::link_package_firmware(&dirs, Path::new(modules::PACKAGE_FIRMWARE)) {
        let _ = fs::write("/sys/module/firmware_class/parameters/path", modules::PACKAGE_FIRMWARE);
    }
}

/// Coldplug by modalias; with `defer_kms`, display and sound wait.
fn load_modules(defer_kms: bool) {
    link_package_firmware();
    match modules::Index::open(&modules::base()) {
        Some(idx) => {
            make_static_nodes(&idx);
            let (loaded, failed) = idx.coldplug(defer_kms);
            if !loaded.is_empty() {
                log(&format!("modules: {}", loaded.join(" ")));
            }
            for e in &failed {
                log(&format!("module {e}"));
            }
            tel("init", "modules", json!({ "loaded": loaded, "failed": failed }));
        }
        None => log(&format!("no module index in {}", modules::base().display())),
    }
    open_dev_nodes();
}

/// No driver took the screen (a card Oath has no driver for): efidrm
/// takes the firmware's framebuffer, so the console and the desk have a
/// DRM device (R89). Nothing loads it by alias, and it waits for every
/// display driver: loaded sooner, it would end the boot screen.
fn fallback_display() {
    if !gpu::wants_firmware_fb() {
        return;
    }
    let Some(idx) = modules::Index::open(&modules::base()) else { return };
    match idx.load("efidrm", &mut std::collections::HashSet::new()) {
        Ok(true) => log("display: no driver took the screen; efidrm has the firmware's"),
        Ok(false) => {}
        Err(e) => log(&format!("module {e}")),
    }
}

fn cmdline() -> String {
    fs::read_to_string("/proc/cmdline").unwrap_or_default()
}

pub(crate) fn cmdline_flag(key: &str) -> bool {
    cmdline()
        .split_whitespace()
        .any(|t| t == key || t == format!("{key}=1") || t == format!("{key}=true"))
}

pub(crate) fn cmdline_val(key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    cmdline().split_whitespace().find_map(|t| t.strip_prefix(&prefix).map(|s| s.to_string()))
}

fn root_subvol() -> String {
    cmdline_val("oath.subvol")
        .and_then(|s| oath_core::boot_subvol(&s).map(|v| v.to_string()))
        .unwrap_or_else(|| oath_core::LIVE_SUBVOL.to_string())
}

/// How long the boot waits for the root disk to appear.
const ROOT_WAIT: Duration = Duration::from_secs(30);

/// The root filesystem's device, found once (`oath.root=`: a node or
/// `UUID=`). A disk on USB appears a second or more after its drivers
/// load, and its disk driver only after that, so the wait loads drivers
/// again for what came meanwhile.
fn root_dev() -> String {
    static ROOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let Some(want) = cmdline_val("oath.root") else { return guess_root_dev() };
        let started = Instant::now();
        let deadline = started + ROOT_WAIT;
        loop {
            if let Some(dev) = rootdev::find(&want) {
                return dev;
            }
            splash::say(&format!(
                "Waiting for the root disk {want} ({} s of {}). Disks: {}",
                started.elapsed().as_secs(),
                ROOT_WAIT.as_secs(),
                splash::disks()
            ));
            if Instant::now() >= deadline {
                log(&format!("root {want} did not appear in {}s", ROOT_WAIT.as_secs()));
                return want;
            }
            std::thread::sleep(Duration::from_millis(500));
            load_modules(true);
        }
    })
    .clone()
}

fn guess_root_dev() -> String {
    if Path::new("/dev/vda").exists() {
        "/dev/vda".into()
    } else if Path::new("/dev/sda2").exists() {
        "/dev/sda2".into()
    } else if Path::new("/dev/nvme0n1p2").exists() {
        "/dev/nvme0n1p2".into()
    } else {
        "/dev/vda".into()
    }
}

fn install_ramdisk() -> Result<(), String> {
    splash::say("Installer: loading drivers");
    load_modules(true);
    let _ = fs::create_dir_all("/root/.ssh");
    let _ = fs::create_dir_all("/etc");
    let _ = fs::create_dir_all("/var/run");
    let _ = fs::create_dir_all("/oath/log");
    let _ = fs::create_dir_all("/run/oath-install");
    // Root logs in; sshd's unauthenticated process runs as void (R36).
    {
        use oath_core::seat::{VOID, VOID_HOME, VOID_ID};
        let _ = fs::write(
            "/etc/passwd",
            format!("root:x:0:0:root:/root:/bin/sh\n{VOID}:x:{VOID_ID}:{VOID_ID}:{VOID}:{VOID_HOME}:/bin/false\n"),
        );
        let _ = fs::write("/etc/group", format!("root:x:0:\n{VOID}:x:{VOID_ID}:\n"));
    }
    let _ = oath_core::seat::ensure_void_home();
    let _ = fs::set_permissions("/root/.ssh", fs::Permissions::from_mode(0o700));
    start_install_tty0();
    splash::say("Installer: starting the network");
    bring_up_install_net();
    if !install_has_ipv4() {
        log("no ipv4 after dhcp; dump dmesg to ESP, keep ramdisk");
        dump_kexec_debug();
        bring_up_install_net();
    }
    start_install_sshd();
    let _ = fs::write("/run/oath-install/ready", "1\n");
    log("install ramdisk ready (sshd)");
    splash::done();
    tel("init", "install", json!({ "ready": true }));
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn bring_up_install_net() {
    let nic = match pick_install_nic() {
        Some(n) => n,
        None => {
            log("no install nic");
            tel("init", "install-net", json!({ "ok": false, "err": "no nic" }));
            return;
        }
    };
    log(&format!("install nic {nic}"));
    timed_link_up(&nic, Duration::from_secs(2));
    if let Some(ip) = cmdline_val("oath.ip") {
        let st = Command::new("/bin/ip").args(["addr", "add", &ip, "dev", &nic]).status();
        log(&format!("ip addr add {ip} dev {nic} -> {st:?}"));
        if let Some(gw) = cmdline_val("oath.gw") {
            let st = Command::new("/bin/ip").args(["route", "add", "default", "via", &gw]).status();
            log(&format!("ip route default via {gw} -> {st:?}"));
        }
        tel("init", "install-net", json!({ "nic": nic, "ip": ip, "dhcp": false }));
        return;
    }
    for i in 0..5 {
        if nic_carrier(&nic) {
            break;
        }
        log(&format!("wait carrier {nic} {i}"));
        std::thread::sleep(Duration::from_millis(400));
    }
    for d in oath_core::DHCP_DIRS {
        let _ = fs::create_dir_all(d);
    }
    let st = Command::new("/bin/dhcpcd").args(oath_core::dhcpcd_oneshot(&nic, 16)).status();
    log(&format!("dhcpcd {nic} -> {st:?}"));
    tel("init", "install-net", json!({ "nic": nic, "dhcp": true }));
}

fn list_nics() -> Vec<String> {
    let mut v = Vec::new();
    let Ok(rd) = fs::read_dir("/sys/class/net") else {
        return v;
    };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n == "lo" {
            continue;
        }
        v.push(n);
    }
    v.sort();
    v
}

fn nic_mac(n: &str) -> Option<String> {
    fs::read_to_string(format!("/sys/class/net/{n}/address")).ok().map(|s| s.trim().to_lowercase())
}

fn nic_carrier(n: &str) -> bool {
    fs::read_to_string(format!("/sys/class/net/{n}/carrier"))
        .map(|s| s.trim() == "1")
        .unwrap_or(false)
}

fn timed_link_up(nic: &str, timeout: Duration) {
    let mut child = match Command::new("/bin/ip").args(["link", "set", nic, "up"]).spawn() {
        Ok(c) => c,
        Err(e) => {
            log(&format!("ip link set {nic} up spawn: {e}"));
            return;
        }
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                log(&format!("ip link set {nic} up -> {st}"));
                return;
            }
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                log(&format!("ip link set {nic} up timed out"));
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                log(&format!("ip link set {nic} up wait: {e}"));
                return;
            }
        }
    }
}

fn pick_install_nic() -> Option<String> {
    let want_mac = cmdline_val("oath.mac").map(|s| s.to_lowercase());
    let want_name = cmdline_val("oath.nic");
    for i in 0..75 {
        let nics = list_nics();
        if i == 0 || i % 10 == 0 || !nics.is_empty() {
            let detail: Vec<String> = nics
                .iter()
                .map(|n| {
                    format!("{n} mac={} carrier={}", nic_mac(n).unwrap_or_default(), nic_carrier(n))
                })
                .collect();
            log(&format!("nics: {}", detail.join("; ")));
        }
        if let Some(mac) = &want_mac {
            for n in &nics {
                if nic_mac(n).as_deref() == Some(mac.as_str()) {
                    timed_link_up(n, Duration::from_secs(2));
                    return Some(n.clone());
                }
            }
        }
        for n in &nics {
            timed_link_up(n, Duration::from_secs(2));
            if nic_carrier(n) {
                return Some(n.clone());
            }
        }
        if let Some(want) = &want_name {
            if nics.iter().any(|n| n == want) {
                timed_link_up(want, Duration::from_secs(2));
                return Some(want.clone());
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    None
}

fn start_install_tty0() {
    let mut cmd = Command::new("/bin/bash");
    cmd.arg("-l");
    cmd.env("PATH", "/bin").env("HOME", "/root").env("PS1", "oath-install# ");
    unsafe {
        cmd.pre_exec(|| {
            let fd = libc::open(c"/dev/tty0".as_ptr(), libc::O_RDWR);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::dup2(fd, 0);
            libc::dup2(fd, 1);
            libc::dup2(fd, 2);
            if fd > 2 {
                libc::close(fd);
            }
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY, 1);
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(_) => log("tty0 shell"),
        Err(e) => log(&format!("tty0 shell: {e}")),
    }
}

fn install_has_ipv4() -> bool {
    let o = Command::new("/bin/ip").arg("addr").output();
    let Ok(o) = o else {
        return false;
    };
    String::from_utf8_lossy(&o.stdout).lines().any(|l| {
        let t = l.trim();
        t.contains("inet ") && !t.contains("127.0.0.1") && !t.starts_with("inet6")
    })
}

fn dump_kexec_debug() {
    let mut body = String::new();
    body.push_str("cmdline: ");
    body.push_str(&cmdline());
    body.push('\n');
    body.push_str("nics: ");
    body.push_str(&list_nics().join(","));
    body.push('\n');
    if let Ok(o) = Command::new("/bin/ip").arg("addr").output() {
        body.push_str("ip addr:\n");
        body.push_str(&String::from_utf8_lossy(&o.stdout));
    }
    if let Ok(rd) = fs::read_dir("/sys/bus/pci/devices") {
        body.push_str("pci:\n");
        let mut names: Vec<String> =
            rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for n in names {
            let id =
                fs::read_to_string(format!("/sys/bus/pci/devices/{n}/uevent")).unwrap_or_default();
            body.push_str(&format!("{n} {id}"));
            if !body.ends_with('\n') {
                body.push('\n');
            }
        }
    }
    if let Ok(rd) = fs::read_dir("/lib/firmware/tigon") {
        body.push_str("firmware tigon: ");
        let mut n: Vec<_> =
            rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        n.sort();
        body.push_str(&n.join(","));
        body.push('\n');
    } else {
        body.push_str("firmware tigon: missing\n");
    }
    if let Ok(o) = Command::new("/bin/dmesg").output() {
        body.push_str("dmesg:\n");
        body.push_str(&String::from_utf8_lossy(&o.stdout));
    }
    let _ = fs::create_dir_all("/esp");
    for cand in ["/dev/sda1", "/dev/nvme0n1p1", "/dev/vda1", "/dev/sdb1"] {
        if !Path::new(cand).exists() {
            continue;
        }
        let st = Command::new("/bin/mount").args(["-t", "vfat", cand, "/esp"]).status();
        if !matches!(st, Ok(s) if s.success()) {
            continue;
        }
        let _ = fs::write("/esp/oath-kexec.log", &body);
        let _ = Command::new("/bin/umount").arg("/esp").status();
        log(&format!("wrote /esp/oath-kexec.log via {cand}"));
        break;
    }
}

/// OpenSSH's sshd for the installer: root by key, a key made this boot,
/// no config file, its helpers beside it in `/bin`. It detaches.
fn start_install_sshd() {
    let key = "/run/oath-install/ssh_host_ed25519_key";
    let _ = Command::new("/bin/ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f", key])
        .status();
    let mut args = vec!["-f", "/dev/null", "-h", key, "-E", "/oath/log/sshd.log"];
    for o in [
        "PermitRootLogin=prohibit-password",
        "AuthorizedKeysFile=/root/.ssh/authorized_keys",
        "PasswordAuthentication=no",
        "KbdInteractiveAuthentication=no",
        "PidFile=none",
        "SshdSessionPath=/bin/sshd-session",
        "SshdAuthPath=/bin/sshd-auth",
    ] {
        args.extend(["-o", o]);
    }
    let st = Command::new("/bin/sshd").args(&args).status();
    log(&format!("sshd -> {st:?}"));
}

fn mount_root(dev: &str, subvol: &str) -> Result<(), String> {
    let _ = fs::create_dir_all("/newroot");
    let flags = MsFlags::empty();
    let data = format!("subvol={subvol}");
    let first = mount(Some(dev), "/newroot", Some("btrfs"), flags, Some(data.as_str()));
    if first.is_err() && subvol != oath_core::LIVE_SUBVOL {
        log(&format!("subvol {subvol} failed, falling back to @"));
        mount(Some(dev), "/newroot", Some("btrfs"), flags, Some("subvol=@"))
            .map_err(|e| format!("mount root {dev}: {e}"))?;
    } else {
        first.map_err(|e| format!("mount root {dev} {subvol}: {e}"))?;
    }
    keep_initrd_mods("/newroot");
    // switch_root: move the API filesystems into the disk root, move the
    // disk root over `/`, and chroot into it, so `/` really is the disk.
    // The initramfs stays in memory: its modules and firmware are bind
    // mounted into the new root for the deferred KMS pass.
    for m in ["/dev", "/proc", "/sys", "/run"] {
        let target = format!("/newroot{m}");
        let _ = fs::create_dir_all(&target);
        if let Err(e) =
            mount(Some(m), target.as_str(), None::<&str>, MsFlags::MS_MOVE, None::<&str>)
        {
            log(&format!("move {m}: {e}"));
        }
    }
    std::env::set_current_dir("/newroot").map_err(|e| e.to_string())?;
    mount(Some("."), "/", None::<&str>, MsFlags::MS_MOVE, None::<&str>)
        .map_err(|e| format!("move root to /: {e}"))?;
    nix::unistd::chroot(".").map_err(|e| format!("chroot: {e}"))?;
    std::env::set_current_dir("/").ok();
    ensure_mount("proc", "/proc", "proc");
    ensure_mount("sysfs", "/sys", "sysfs");
    ensure_mount("devtmpfs", "/dev", "devtmpfs");
    mount_devpts();
    unix_floor();
    Ok(())
}

/// Keep initrd modules/firmware after chroot so the deferred KMS pass can load them.
fn keep_initrd_mods(newroot: &str) {
    for rel in ["lib/modules", "lib/firmware"] {
        let src = Path::new("/").join(rel);
        let dst = Path::new(newroot).join(rel);
        if !src.is_dir() {
            continue;
        }
        let _ = fs::create_dir_all(&dst);
        let _ =
            mount(Some(src.as_path()), dst.as_path(), None::<&str>, MsFlags::MS_BIND, None::<&str>);
    }
}

/// Is `target` a mount point already (after switch_root, /dev/shm and
/// /run came along from the initramfs)?
fn mounted(target: &str) -> bool {
    fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .any(|l| l.split_whitespace().nth(4) == Some(target))
}

fn unix_floor() {
    let flags = MsFlags::MS_NOSUID | MsFlags::MS_NODEV;
    for (dir, mode) in [("/tmp", "mode=1777"), ("/dev/shm", "mode=1777"), ("/run", "mode=755")] {
        let _ = fs::create_dir_all(dir);
        if !mounted(dir) {
            let _ = mount(Some("tmpfs"), dir, Some("tmpfs"), flags, Some(mode));
        }
    }
    let _ = fs::create_dir_all("/run/user/0");
    let _ = fs::set_permissions("/run/user/0", std::fs::Permissions::from_mode(0o700));
    let xdg = format!("/run/user/{}", oath_core::seat::UID);
    let _ = fs::create_dir_all(&xdg);
    let _ = fs::set_permissions(&xdg, std::fs::Permissions::from_mode(0o700));
    // Shell process substitution opens /dev/fd/N.
    let _ = std::os::unix::fs::symlink("/proc/self/fd", "/dev/fd");
    let _ = std::os::unix::fs::symlink("/proc/self/fd/0", "/dev/stdin");
    let _ = std::os::unix::fs::symlink("/proc/self/fd/1", "/dev/stdout");
    let _ = std::os::unix::fs::symlink("/proc/self/fd/2", "/dev/stderr");
    let _ = fs::create_dir_all("/sys/fs/cgroup");
    let _ =
        mount(Some("cgroup2"), "/sys/fs/cgroup", Some("cgroup2"), MsFlags::empty(), None::<&str>);
    // net:net0 is the NIC; lo is not a catalog object.
    let _ = Command::new("/bin/ip").args(["link", "set", "lo", "up"]).status();
    let _ = Command::new("/bin/ip").args(["addr", "add", "127.0.0.1/8", "dev", "lo"]).status();
    let _ = Command::new("/bin/ip").args(["addr", "add", "::1/128", "dev", "lo"]).status();
}

const ETC_MACHINE_ID: &str = "/etc/machine-id";

/// This machine's id (`oath_core::MACHINE_ID`), made by the first PID 1 that
/// lacks one, or has one that is not an id, at boot or as it takes over, and
/// copied to `etc` when that differs. True when it was made now.
fn machine_id(kept: &Path, etc: &Path) -> Result<bool, String> {
    let have = fs::read_to_string(kept).ok().filter(|s| is_machine_id(s.trim()));
    let made = have.is_none();
    let id = match have {
        Some(s) => s.trim().to_string(),
        None => {
            let id = new_machine_id().map_err(|e| format!("/dev/urandom: {e}"))?;
            oath_core::write_atomic(kept, format!("{id}\n").as_bytes())
                .map_err(|e| format!("{}: {e}", kept.display()))?;
            id
        }
    };
    let line = format!("{id}\n");
    if fs::read_to_string(etc).ok().as_deref() != Some(line.as_str()) {
        oath_core::write_atomic(etc, line.as_bytes())
            .map_err(|e| format!("{}: {e}", etc.display()))?;
    }
    Ok(made)
}

/// A random 128-bit id as 32 lowercase hex digits (machine-id(5)), shaped
/// as a version 4 UUID, as systemd makes one.
fn new_machine_id() -> std::io::Result<String> {
    let mut b = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// 32 lowercase hex digits, not all zero (machine-id(5)).
fn is_machine_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && s.bytes().any(|b| b != b'0')
}

/// `id`'s status file (on the `/oath/status` tmpfs).
fn status(id: &ObjectId) -> std::path::PathBuf {
    oath_core::status_path(Path::new(DEFAULT_ROOT), id)
}

/// Status lives on a tmpfs at `/oath/status` (R14): no generation or boot
/// snapshot holds it, and every boot observes afresh. Whatever an older
/// `oath` left in the directory underneath is cleared first, so it is not
/// carried in snapshots either.
fn mount_status() {
    let dir = Path::new(DEFAULT_ROOT).join(oath_core::STATUS_DIR);
    if mounted(&dir.to_string_lossy()) {
        return;
    }
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    let flags = MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC;
    if let Err(e) = mount(Some("tmpfs"), &dir, Some("tmpfs"), flags, Some("mode=755")) {
        log(&format!("status tmpfs: {e}; status stays on disk this boot"));
    }
}

/// Mount btrfs subvolid=0 so generations can be sibling `@gen-N`, not nested on `@`.
fn mount_toplevel() {
    let top = Path::new(BTRFS_TOP);
    let _ = fs::create_dir_all(top);
    if top.join("@").is_dir() {
        tel("init", "fs_top", json!({ "path": BTRFS_TOP, "ok": true, "already": true }));
        return;
    }
    let data = "subvolid=0";
    let dev = root_dev();
    let err = mount(Some(dev.as_str()), top, Some("btrfs"), MsFlags::empty(), Some(data));
    let ok = top.join("@").is_dir();
    tel(
        "init",
        "fs_top",
        json!({
            "path": BTRFS_TOP,
            "ok": ok,
            "err": err.err().map(|e| e.to_string()),
        }),
    );
    if !ok {
        log("btrfs top-level mount failed; snapshots will copy");
    }
}

/// An install's home (R43): `@home` beside `@`, so no generation or boot
/// snapshot holds it and an older boot runs on today's files, mounted at
/// /home before anything reads it. A machine installed before 2026-10-30
/// keeps /home in `@`. When `host:local.mounts` names /home (R45),
/// mount_host mounts that instead, once the disks are found, and this
/// only stands in if its source is missing.
fn mount_home() {
    if host_mounts().iter().any(|p| p == oath_core::mounts::HOME) {
        return;
    }
    mount_home_subvol();
}

fn mount_home_subvol() {
    let home = oath_core::seat::HOME;
    if !Path::new(BTRFS_TOP).join("@home").is_dir() || mounted(home) {
        return;
    }
    let dev = root_dev();
    let _ = fs::create_dir_all(home);
    let r = mount(Some(dev.as_str()), home, Some("btrfs"), MsFlags::empty(), Some("subvol=@home"));
    let err = r.err().map(|e| e.to_string());
    tel("init", "home", json!({ "path": home, "ok": err.is_none(), "err": err }));
    if let Some(e) = err {
        log(&format!("mount @home at {home}: {e}; /home is @'s this boot"));
    }
}

/// `work`'s home (R55): `@work` beside `@`, so no generation or boot snapshot
/// holds a workload's data and an older boot runs on today's. The first boot
/// that lacks it makes it, on any machine with `@`; otherwise /work is a
/// directory.
fn mount_work() {
    let work = oath_core::seat::WORK_HOME;
    let top = Path::new(BTRFS_TOP);
    let sub = top.join("@work");
    let _ = fs::create_dir_all(work);
    if !top.join("@").is_dir() || mounted(work) {
        return;
    }
    if !sub.is_dir() {
        let made = Command::new("/bin/btrfs")
            .args(["subvolume", "create"])
            .arg(&sub)
            .stdout(std::process::Stdio::null())
            .status();
        if !made.is_ok_and(|s| s.success()) {
            log("btrfs subvolume create @work failed; /work is @'s this boot");
            return;
        }
    }
    let dev = root_dev();
    let r = mount(Some(dev.as_str()), work, Some("btrfs"), MsFlags::empty(), Some("subvol=@work"));
    let err = r.err().map(|e| e.to_string());
    tel("init", "work", json!({ "path": work, "ok": err.is_none(), "err": err }));
    if let Some(e) = err {
        log(&format!("mount @work at {work}: {e}; /work is @'s this boot"));
    }
}

/// What was last applied (`applied.json`). A catalog from before
/// applied.json kept it in `actual`; one that has never been applied
/// starts from `desired`. Pending `oath set` edits do not take effect
/// until `oath apply`.
pub(crate) fn applied<T: serde::de::DeserializeOwned>(
    cat: &Catalog,
    obj: &oath_core::Object,
) -> Option<T> {
    cat.applied(&obj.id)
        .ok()
        .flatten()
        .and_then(|a| serde_json::from_value(a).ok())
        .or_else(|| serde_json::from_value(obj.actual.clone()).ok())
        .or_else(|| serde_json::from_value(obj.desired.clone()).ok())
}

fn apply_host() {
    let cat = match Catalog::open(DEFAULT_ROOT) {
        Ok(c) => c,
        Err(e) => {
            log(&format!("catalog: {e}"));
            return;
        }
    };
    let id = ObjectId::new("host", "local");
    let Ok(obj) = cat.get(&id) else { return };
    let Some(host) = applied::<Host>(&cat, &obj) else { return };
    if sethostname(host.hostname.as_str()).is_err() {
        log("sethostname failed");
        tel("init", "hostname", json!({ "ok": false, "name": host.hostname }));
    } else {
        tel("init", "hostname", json!({ "ok": true, "name": host.hostname }));
    }
    // /etc/hostname, /etc/hosts (with host:local.hosts), /etc/profile.
    let _ = oath_core::seat::write_side_effects(&host);
    // Nothing is mounted yet: mount_host runs once the disks are found.
    let actual = Host {
        hostname: host.hostname,
        power: oath_core::HostPower::Run,
        env: host.env,
        timezone: host.timezone,
        hosts: host.hosts,
        origins: host.origins,
        profile: host.profile,
        publishers: host.publishers,
        mounts: Default::default(),
        module_options: host.module_options,
        seat_hid: host.seat_hid,
        autologin: host.autologin,
        zram: host.zram,
        zram_status: None,
    };
    let _ = oath_core::write_json(&status(&id), &actual);
    let _ = cat.write_index();
}

/// Set up `/dev/zram0` compressed swap (zstd) once at boot from the applied
/// `host:local.zram` (`"auto"`, `"off"`, or explicit size). Never resets an
/// active swap and never runs on a PID 1 re-exec or panic resume (R73).
fn setup_zram() {
    let id = ObjectId::new("host", "local");
    let spec_str = Catalog::open(DEFAULT_ROOT)
        .ok()
        .and_then(|cat| {
            let obj = cat.get(&id).ok()?;
            applied::<Host>(&cat, &obj).map(|h| h.zram)
        })
        .unwrap_or_else(|| oath_core::zram::DEFAULT_SPEC.to_string());
    let spec = match oath_core::zram::parse_spec(&spec_str) {
        Ok(s) => s,
        Err(e) => {
            log(&format!("zram: invalid spec {spec_str:?}: {e}; using auto"));
            oath_core::zram::ZramSpec::Auto
        }
    };
    if spec == oath_core::zram::ZramSpec::Off {
        record_zram_status(oath_core::zram::observe(Path::new("/sys"), Path::new("/proc")));
        log("zram: off");
        tel("init", "zram", json!({ "active": false, "spec": "off" }));
        return;
    }
    let swaps = fs::read_to_string("/proc/swaps").unwrap_or_default();
    if oath_core::zram::swap_used_bytes(&swaps, oath_core::zram::DEVICE).is_some() {
        record_zram_status(oath_core::zram::observe(Path::new("/sys"), Path::new("/proc")));
        return;
    }
    match activate_zram(spec) {
        Ok(size) => {
            let st = oath_core::zram::observe(Path::new("/sys"), Path::new("/proc"));
            log(&format!(
                "zram: {} active ({} MiB, {}, swappiness={}, page-cluster={})",
                oath_core::zram::DEVICE,
                size / oath_core::zram::MIB,
                if st.algorithm.is_empty() { oath_core::zram::ALGORITHM } else { &st.algorithm },
                oath_core::zram::SWAPPINESS,
                oath_core::zram::PAGE_CLUSTER,
            ));
            tel(
                "init",
                "zram",
                json!({
                    "active": true,
                    "spec": spec_str,
                    "disksize": size,
                    "algorithm": st.algorithm,
                }),
            );
            record_zram_status(st);
        }
        Err(e) => {
            log(&format!("zram: {e}"));
            tel("init", "zram", json!({ "active": false, "spec": spec_str, "err": e }));
            let mut st = oath_core::zram::observe(Path::new("/sys"), Path::new("/proc"));
            st.error = Some(e);
            record_zram_status(st);
        }
    }
}

fn activate_zram(spec: oath_core::zram::ZramSpec) -> Result<u64, String> {
    let meminfo =
        fs::read_to_string("/proc/meminfo").map_err(|e| format!("read /proc/meminfo: {e}"))?;
    let mem_total = oath_core::zram::mem_total_bytes(&meminfo)
        .ok_or_else(|| "MemTotal missing from /proc/meminfo".to_string())?;
    let size = oath_core::zram::resolve_size(spec, mem_total)?
        .ok_or_else(|| "zram is off".to_string())?;

    let zsys = Path::new("/sys/block/zram0");
    if !zsys.is_dir() {
        let idx = modules::Index::open(&modules::base())
            .ok_or_else(|| format!("no module index in {}", modules::base().display()))?;
        idx.load("zram", &mut std::collections::HashSet::new())
            .map_err(|e| format!("load zram module: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !(zsys.join("disksize").exists() && Path::new(oath_core::zram::DEVICE).exists()) {
            if Instant::now() >= deadline {
                return Err("zram0 device did not appear after loading zram".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let cur_size = fs::read_to_string(zsys.join("disksize"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if cur_size > 0 {
        let _ = fs::write(zsys.join("reset"), "1\n");
    }
    if let Err(e) = fs::write(zsys.join("comp_algorithm"), format!("{}\n", oath_core::zram::ALGORITHM))
    {
        log(&format!("zram: comp_algorithm {}: {e} (keeping kernel default)", oath_core::zram::ALGORITHM));
    }
    fs::write(zsys.join("disksize"), format!("{size}\n"))
        .map_err(|e| format!("write zram0/disksize ({size}): {e}"))?;

    let reset = || {
        let _ = fs::write(zsys.join("reset"), "1
");
    };
    let mk = Command::new("/bin/mkswap")
        .args(["-q", oath_core::zram::DEVICE])
        .output()
        .map_err(|e| {
            reset();
            format!("run mkswap: {e}")
        })?;
    if !mk.status.success() {
        reset();
        let msg = String::from_utf8_lossy(&mk.stderr).trim().to_string();
        return Err(format!("mkswap failed: {msg}"));
    }
    let on = Command::new("/bin/swapon")
        .args(["-p", "100", oath_core::zram::DEVICE])
        .output()
        .map_err(|e| {
            reset();
            format!("run swapon: {e}")
        })?;
    if !on.status.success() {
        reset();
        let msg = String::from_utf8_lossy(&on.stderr).trim().to_string();
        return Err(format!("swapon failed: {msg}"));
    }
    if let Err(e) =
        fs::write("/proc/sys/vm/swappiness", format!("{}\n", oath_core::zram::SWAPPINESS))
    {
        log(&format!("zram: vm.swappiness: {e}"));
    }
    if let Err(e) =
        fs::write("/proc/sys/vm/page-cluster", format!("{}\n", oath_core::zram::PAGE_CLUSTER))
    {
        log(&format!("zram: vm.page-cluster: {e}"));
    }
    Ok(size)
}

fn record_zram_status(st: oath_core::ZramStatus) {
    let id = ObjectId::new("host", "local");
    let path = status(&id);
    if let Ok(mut actual) = oath_core::read_json::<Host>(&path) {
        actual.zram_status = Some(st);
        let _ = oath_core::write_json(&path, &actual);
    }
}

/// Mount what `host:local.mounts` names and is plugged in: at boot once
/// the disks are discovered, and after every later discovery (a disk
/// plugged in). PID 1 never unmounts one before shutdown. At boot it also
/// says which wait for their disk.
pub(crate) fn mount_host(boot: bool) {
    let Ok(cat) = Catalog::open(DEFAULT_ROOT) else { return };
    let id = ObjectId::new("host", "local");
    let Ok(obj) = cat.get(&id) else { return };
    let Some(host) = applied::<Host>(&cat, &obj) else { return };
    if host.mounts.is_empty() {
        return;
    }
    let m = oath_core::mounts::converge(&host.mounts, &host.mounts, boot, false);
    let mut actual = serde_json::from_value::<Host>(obj.actual)
        .unwrap_or_else(|_| Host { mounts: Default::default(), ..host.clone() });
    for (path, mount) in &m.mounted {
        if !actual.mounts.contains_key(path) {
            log(&format!("mount: {path} ({})", mount.source));
            tel("init", "mount", json!({ "path": path, "source": mount.source }));
        }
    }
    if boot {
        for path in &m.waiting {
            log(&format!("mount: {path} waits for {}", host.mounts[path].source));
        }
        // Home on another volume (R45) that did not mount: the boot goes on
        // with @home or @'s /home, and sshd's keys are written there.
        let home = oath_core::mounts::HOME;
        if let Some(want) = host.mounts.get(home).filter(|_| !m.mounted.contains_key(home)) {
            mount_home_subvol();
            log(&format!("mount: {home} is not {} this boot; it is @home or @'s", want.source));
            tel("init", "home", json!({ "path": home, "ok": false, "source": want.source }));
        }
    }
    for e in &m.errors {
        log(&format!("mount: {e}"));
        tel("init", "mount", json!({ "error": e }));
    }
    if actual.mounts != m.mounted {
        actual.mounts = m.mounted;
        let _ = oath_core::write_json(&status(&id), &actual);
    }
}

/// When PID 1 next looks for an NFS export that is not mounted, and how
/// long it waited last.
static EXPORTS: std::sync::Mutex<Option<(Instant, Duration)>> = std::sync::Mutex::new(None);
const EXPORTS_FIRST: Duration = Duration::from_secs(60);
const EXPORTS_MOST: Duration = Duration::from_secs(16 * 60);

/// The NFS exports in `host:local.mounts` are mounted by `oath mount-nas`,
/// a task off this loop, since a server can keep `mount` waiting: on the
/// first pass after boot, then while one is not mounted, a minute apart,
/// doubling to 16. When the task ends, status says what is mounted.
fn mount_exports(sup: &mut supervise::Supervisor) {
    const TASK: &str = "mount-nas";
    if sup.task_exit(TASK).is_some() {
        if let Ok(Ok(Some(_lock))) = Catalog::open(DEFAULT_ROOT).map(|c| c.try_lock()) {
            mount_host(false);
        }
    }
    if sup.task_running(TASK) {
        return;
    }
    let mut due = EXPORTS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if due.is_some_and(|(at, _)| now < at) {
        return;
    }
    let waiting = oath_core::mounts::applied(Path::new(DEFAULT_ROOT)).iter().any(|(path, m)| {
        oath_core::mounts::nas(&m.source).is_some() && !oath_core::mounts::is_mounted(path)
    });
    let wait = match *due {
        Some((_, last)) if waiting => (last * 2).min(EXPORTS_MOST),
        _ => EXPORTS_FIRST,
    };
    *due = Some((now + wait, wait));
    if waiting {
        sup.run_task(TASK, &["/bin/oath", "mount-nas"]);
    }
}

/// The paths `host:local.mounts` names, for shutdown to unmount.
pub(crate) fn host_mounts() -> Vec<String> {
    let Ok(cat) = Catalog::open(DEFAULT_ROOT) else { return Vec::new() };
    let id = ObjectId::new("host", "local");
    let Ok(obj) = cat.get(&id) else { return Vec::new() };
    applied::<Host>(&cat, &obj).map(|h| h.mounts.into_keys().collect()).unwrap_or_default()
}

fn apply_net() {
    let cat = match Catalog::open(DEFAULT_ROOT) {
        Ok(c) => c,
        Err(_) => return,
    };
    let id = ObjectId::new("net", "net0");
    let Ok(obj) = cat.get(&id) else { return };
    let Some(net) = applied::<oath_core::Net>(&cat, &obj) else { return };
    match oath_core::converge_net(&net) {
        Ok(actual) => {
            tel("init", "net", json!({ "ok": true, "up": actual.up, "ipv4": actual.ipv4 }));
            let _ = oath_core::write_json(&status(&id), &actual);
        }
        Err(e) => {
            log(&format!("net: {e}"));
            tel("init", "net", json!({ "ok": false, "err": e.to_string() }));
        }
    }
}

fn inject_ssh_from_host() {
    let raw = Path::new("/sys/firmware/qemu_fw_cfg/by_name/opt/oath/authorized/raw");
    let Ok(body) = fs::read_to_string(raw) else {
        return;
    };
    let extra: Vec<String> = body
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("ssh-") || l.starts_with("ecdsa-"))
        .map(|s| s.to_string())
        .collect();
    if extra.is_empty() {
        return;
    }
    let cat = match Catalog::open(DEFAULT_ROOT) {
        Ok(c) => c,
        Err(_) => return,
    };
    let id = ObjectId::new("ssh", "local");
    let Ok(obj) = cat.get(&id) else { return };
    let Ok(mut ssh) = serde_json::from_value::<oath_core::Ssh>(obj.desired) else { return };
    let mut n = 0usize;
    for k in extra {
        let blob = k.split_whitespace().nth(1).unwrap_or("");
        if ssh.authorized.iter().any(|e| e.split_whitespace().nth(1) == Some(blob)) {
            continue;
        }
        ssh.authorized.push(k);
        n += 1;
    }
    if n == 0 {
        return;
    }
    // Boot applies ssh from its applied spec, so the keys go in both.
    let dir = Path::new(DEFAULT_ROOT).join("objects/ssh/local");
    let _ = oath_core::write_json(&dir.join("desired.json"), &ssh);
    let _ = oath_core::write_json(&dir.join("applied.json"), &ssh);
    tel("init", "ssh_inject", json!({ "added": n, "total": ssh.authorized.len() }));
    log(&format!("injected {n} host SSH public key(s)"));
}

fn apply_ssh() {
    let cat = match Catalog::open(DEFAULT_ROOT) {
        Ok(c) => c,
        Err(_) => return,
    };
    let id = ObjectId::new("ssh", "local");
    let Ok(obj) = cat.get(&id) else { return };
    let Some(ssh) = applied::<oath_core::Ssh>(&cat, &obj) else { return };
    match oath_core::converge_ssh(&ssh) {
        Ok(actual) => {
            tel("init", "ssh", json!({ "ok": true, "host_key": actual.host_key }));
            let _ = oath_core::write_json(&status(&id), &actual);
        }
        Err(e) => {
            log(&format!("ssh: {e}"));
            tel("init", "ssh", json!({ "ok": false, "err": e.to_string() }));
        }
    }
}

/// `/home` and `/home/.ssh` exist and belong to `home`.
/// Home's own directory and `.ssh`, not what is in them: a recursive chown
/// at every boot rewrote every file's metadata, and went down into the
/// disks `host:local.mounts` puts under /home.
fn ensure_home() {
    use oath_core::seat;
    let home = Path::new(seat::HOME);
    let ssh = home.join(".ssh");
    let _ = fs::create_dir_all(&ssh);
    let own = format!("{}:{}", seat::UID, seat::GID);
    let _ = Command::new("/bin/chown").args([&own, seat::HOME, &ssh.to_string_lossy()]).status();
    // Closed: `work` (R55) has no business here.
    let _ = Command::new("/bin/chmod").args(["700", seat::HOME]).status();
    let _ = Command::new("/bin/chmod").args(["700", &ssh.to_string_lossy()]).status();
}

/// Boot failed: a root shell on the console, again whenever it exits,
/// reaping every child so nothing piles up as a zombie.
fn fallback() {
    loop {
        log("dropping to /bin/sh");
        let shell = Command::new("/bin/sh").spawn();
        let Ok(child) = shell else {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        };
        let pid = Pid::from_raw(child.id() as i32);
        loop {
            match waitpid(Pid::from_raw(-1), None) {
                Ok(WaitStatus::Exited(p, _)) | Ok(WaitStatus::Signaled(p, _, _)) if p == pid => {
                    break
                }
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_node_numbers() {
        let info = "Model: \t\t NVIDIA GeForce RTX 3090 Ti\nIRQ:   \t\t 158\nDevice Minor: \t 0\n";
        assert_eq!(nvidia_minor(info), Some(0));
        let devices = "Character devices:\n  1 mem\n195 nvidia\n238 nvidia-uvm\n\nBlock devices:\n238 nvidia-uvm\n";
        assert_eq!(char_major(devices, "nvidia-uvm"), Some(238));
        assert_eq!(char_major(devices, "nvidia-caps"), None);
    }

    #[test]
    fn a_machine_id_is_made_once_and_written_to_etc() {
        let d = tempfile::tempdir().unwrap();
        let (kept, etc) = (d.path().join("oath/machine-id"), d.path().join("etc/machine-id"));
        // The fixed id every machine had before.
        fs::create_dir_all(etc.parent().unwrap()).unwrap();
        fs::write(&etc, "00000000000000000000000000000001\n").unwrap();
        assert_eq!(machine_id(&kept, &etc), Ok(true));
        let id = fs::read_to_string(&kept).unwrap();
        assert!(is_machine_id(id.trim()) && id.ends_with('\n'));
        assert_eq!(fs::read_to_string(&etc).unwrap(), id);
        // Every later boot keeps it, and writes /etc/machine-id from it again.
        fs::remove_file(&etc).unwrap();
        assert_eq!(machine_id(&kept, &etc), Ok(false));
        assert_eq!(fs::read_to_string(&kept).unwrap(), id);
        assert_eq!(fs::read_to_string(&etc).unwrap(), id);
        // Another machine, a fresh install, makes its own.
        let other = d.path().join("other/machine-id");
        assert_eq!(machine_id(&other, &d.path().join("other/etc")), Ok(true));
        assert_ne!(fs::read_to_string(&other).unwrap(), id);
        // One that is not an id is made again.
        fs::write(&kept, "not an id\n").unwrap();
        assert_eq!(machine_id(&kept, &etc), Ok(true));
        assert_ne!(fs::read_to_string(&kept).unwrap(), id);
    }

    #[test]
    fn a_machine_id_in_place_is_left_alone() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let (kept, etc) = (d.path().join("oath/machine-id"), d.path().join("etc/machine-id"));
        assert_eq!(machine_id(&kept, &etc), Ok(true));
        let id = fs::read_to_string(&kept).unwrap();
        let ino = |p: &Path| fs::metadata(p).unwrap().ino();
        let (kept_ino, etc_ino) = (ino(&kept), ino(&etc));
        // Every PID 1 that takes over after that one, by boot, re-exec or a
        // panic's resume, writes neither file.
        for _ in 0..3 {
            assert_eq!(machine_id(&kept, &etc), Ok(false));
        }
        assert_eq!((ino(&kept), ino(&etc)), (kept_ino, etc_ino));
        assert_eq!(fs::read_to_string(&kept).unwrap(), id);
        assert_eq!(fs::read_to_string(&etc).unwrap(), id);
        // An /etc/machine-id that is not this machine's is written again.
        fs::write(&etc, "00000000000000000000000000000001\n").unwrap();
        assert_eq!(machine_id(&kept, &etc), Ok(false));
        assert_eq!(fs::read_to_string(&etc).unwrap(), id);
        assert_eq!(ino(&kept), kept_ino);
    }

    #[test]
    fn a_machine_id_is_32_lowercase_hex_digits() {
        assert!(is_machine_id("0123456789abcdef0123456789abcdef"));
        assert!(!is_machine_id("0123456789ABCDEF0123456789ABCDEF"));
        assert!(!is_machine_id("00000000000000000000000000000000"));
        assert!(!is_machine_id("0123456789abcdef0123456789abcde"));
        assert!(!is_machine_id("0123456789abcdef0123456789abcdeg"));
        let id = new_machine_id().unwrap();
        assert!(is_machine_id(&id));
        assert_eq!(&id[12..13], "4", "a version 4 UUID");
    }

    #[test]
    fn sysctl_floor_raises_only_when_below() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("max_user_instances");
        fs::write(&p, "128\n").unwrap();
        assert_eq!(raise_sysctl_min(&p, 1024), Ok(Some(128)));
        assert_eq!(fs::read_to_string(&p).unwrap(), "1024\n");
        // Already at the floor: untouched.
        assert_eq!(raise_sysctl_min(&p, 1024), Ok(None));
        assert_eq!(fs::read_to_string(&p).unwrap(), "1024\n");
        // Higher value an owner set is never lowered.
        fs::write(&p, "2048\n").unwrap();
        assert_eq!(raise_sysctl_min(&p, 1024), Ok(None));
        assert_eq!(fs::read_to_string(&p).unwrap(), "2048\n");
        // Invalid or missing file errors without panicking.
        fs::write(&p, "nope\n").unwrap();
        assert!(raise_sysctl_min(&p, 1024).is_err());
        assert!(raise_sysctl_min(&d.path().join("missing"), 1024).is_err());
    }

    #[test]
    fn video_node_names_selects_only_numbered_video_devices() {
        let d = tempfile::tempdir().unwrap();
        assert!(video_node_names(d.path()).is_empty());
        let v4l = d.path().join("class/video4linux");
        fs::create_dir_all(&v4l).unwrap();
        for n in ["video0", "video1", "video12", "video", "video0a", "vbi0", "v4l-subdev0", "media0"] {
            fs::create_dir(v4l.join(n)).unwrap();
        }
        assert_eq!(video_node_names(d.path()), vec!["video0", "video1", "video12"]);
    }

    #[test]
    fn open_video_nodes_opens_only_char_devices() {
        let d = tempfile::tempdir().unwrap();
        let sys = d.path().join("sys");
        let dev = d.path().join("dev");
        fs::create_dir_all(sys.join("class/video4linux/video0")).unwrap();
        fs::create_dir_all(sys.join("class/video4linux/video1")).unwrap();
        fs::create_dir_all(sys.join("class/video4linux/video2")).unwrap();
        fs::create_dir_all(&dev).unwrap();
        let regular = dev.join("video0");
        fs::write(&regular, "").unwrap();
        fs::set_permissions(&regular, fs::Permissions::from_mode(0o600)).unwrap();
        let target = dev.join("target");
        fs::write(&target, "").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, dev.join("video1")).unwrap();
        // Real char-device predicate skips regular files, symlinks and missing nodes.
        let mut touched = Vec::new();
        open_video_nodes_with(
            &sys,
            &dev,
            |p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_char_device()),
            |p| touched.push(p.to_path_buf()),
        );
        assert!(touched.is_empty());
        assert_eq!(fs::metadata(&regular).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        // Matched char devices are passed to the permission applier in sorted order.
        open_video_nodes_with(
            &sys,
            &dev,
            |p| p.file_name().is_some_and(|n| n == "video0" || n == "video2"),
            |p| touched.push(p.to_path_buf()),
        );
        assert_eq!(touched, vec![dev.join("video0"), dev.join("video2")]);
    }
}
