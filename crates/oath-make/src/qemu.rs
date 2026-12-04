use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use serde_json::json;

use crate::tools::Tools;
use crate::util::{kvm, sha256_file, utc_rfc3339, utc_stamp, write_pretty};

pub struct Image {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    pub backing: PathBuf,
}

/// The image of a build output (`build/out/<id>/`). `OATH_KERNEL` and
/// `OATH_IMAGE` override its kernel and disk.
pub fn load_image(output: &Path) -> Result<Image> {
    let kernel = std::env::var_os("OATH_KERNEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| output.join("bzImage"));
    let backing = std::env::var_os("OATH_IMAGE")
        .map(PathBuf::from)
        .unwrap_or_else(|| output.join("oath.qcow2"));
    let initrd = output.join("initrd.gz");
    for p in [&kernel, &backing, &initrd] {
        if !p.is_file() {
            bail!("missing {} — run: cargo make build", p.display());
        }
    }
    Ok(Image { kernel, initrd, backing })
}

pub fn new_run(out: &Path, label: &str) -> Result<PathBuf> {
    let dir = out.join("runs").join(format!("{}-{label}", utc_stamp()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn overlay_disk(tools: &Tools, run: &Path, backing: &Path) -> Result<PathBuf> {
    let overlay = run.join("disk.qcow2");
    if !overlay.is_file() {
        let backing = fs::canonicalize(backing)?;
        let o = Command::new(&tools.qemu_img)
            .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
            .arg(&backing)
            .arg(&overlay)
            .output()
            .context("qemu-img")?;
        if !o.status.success() {
            bail!("qemu-img create: {}", String::from_utf8_lossy(&o.stderr));
        }
    }
    Ok(overlay)
}

/// A blank raw disk of `mib` MiB in `run`, made once and kept across the
/// run's boots (sparse, so it costs what is written).
pub fn scratch_disk(run: &Path, mib: u32) -> Result<PathBuf> {
    let disk = run.join("scratch.img");
    if !disk.is_file() {
        fs::File::create(&disk)?.set_len(u64::from(mib) << 20)?;
    }
    Ok(disk)
}

pub fn write_meta(
    run: &Path,
    tools: &Tools,
    img: &Image,
    overlay: &Path,
    kind: &str,
) -> Result<()> {
    write_pretty(
        &run.join("meta.json"),
        &json!({
            "started": utc_rfc3339(),
            "kind": kind,
            "qemu": tools.qemu.display().to_string(),
            "kvm": kvm(),
            "kernel": img.kernel.display().to_string(),
            "initrd": img.initrd.display().to_string(),
            "backing": img.backing.display().to_string(),
            "overlay": overlay.display().to_string(),
            "sha256": {
                "kernel": sha256_file(&img.kernel).ok(),
                "initrd": sha256_file(&img.initrd).ok(),
                "backing": sha256_file(&img.backing).ok(),
            }
        }),
    )
}

#[derive(Clone, Copy)]
pub enum SerialMode {
    /// Guest serial on this process stdio (interactive).
    Stdio,
    /// Guest serial only in `serial_log` (headless; Ctrl-C / stop kill QEMU).
    File,
}

/// One VM: its disk, logs, console, keys and host-side SSH port.
pub struct VmSpec<'a> {
    pub overlay: &'a Path,
    pub serial_log: &'a Path,
    pub qemu_log: &'a Path,
    pub serial: SerialMode,
    /// Public keys handed to the guest over fw_cfg (`opt/oath/authorized`).
    pub inject_authorized: Option<&'a Path>,
    pub window: bool,
    /// Host port forwarded to guest :22 (ignored on `OATH_BRIDGE`).
    pub ssh_port: u16,
    pub mem_mb: u32,
    /// A raw second disk (`/dev/vdb`), for check cases that format one.
    pub scratch: Option<&'a Path>,
    /// `-cpu`'s model; QEMU's default when `None`.
    pub cpu: Option<&'a str>,
}

pub fn qemu_args(tools: &Tools, img: &Image, vm: &VmSpec) -> Vec<String> {
    let (overlay, serial_log, qemu_log) = (vm.overlay, vm.serial_log, vm.qemu_log);
    let mut a = vec![tools.qemu.display().to_string(), "-machine".into(), "q35".into()];
    if kvm() {
        a.push("-enable-kvm".into());
    }
    if let Some(cpu) = vm.cpu {
        a.extend(["-cpu".into(), cpu.into()]);
    }
    a.extend([
        "-m".into(),
        vm.mem_mb.to_string(),
        "-monitor".into(),
        "none".into(),
        "-vga".into(),
        "none".into(),
    ]);
    a.extend(["-display".into(), display_backend(vm.window)]);
    match vm.serial {
        SerialMode::Stdio => {
            a.extend([
                "-chardev".into(),
                format!("stdio,id=cons,logfile={},signal=off", serial_log.display()),
                "-serial".into(),
                "chardev:cons".into(),
            ]);
        }
        SerialMode::File => {
            a.extend(["-serial".into(), format!("file:{}", serial_log.display())]);
        }
    }
    a.extend([
        "-kernel".into(),
        img.kernel.display().to_string(),
        "-initrd".into(),
        img.initrd.display().to_string(),
        "-append".into(),
        format!("{QUIET_BOOT} console=ttyS0 panic=10"),
        "-netdev".into(),
        netdev(vm.ssh_port),
        "-device".into(),
        "virtio-net-pci,netdev=n0".into(),
        "-device".into(),
        "virtio-rng-pci".into(),
        "-device".into(),
        virtio_gpu(),
        "-device".into(),
        "virtio-keyboard-pci".into(),
        "-device".into(),
        "virtio-mouse-pci".into(),
        "-drive".into(),
        format!("file={},if=virtio,format=qcow2,cache=writeback", overlay.display()),
    ]);
    if let Some(s) = vm.scratch {
        a.extend([
            "-drive".into(),
            format!("file={},if=virtio,format=raw,cache=writeback", s.display()),
        ]);
    }
    a.extend([
        "-d".into(),
        "guest_errors".into(),
        "-D".into(),
        qemu_log.display().to_string(),
        "-no-reboot".into(),
    ]);
    if let Some(p) = vm.inject_authorized {
        a.extend(["-fw_cfg".into(), format!("name=opt/oath/authorized,file={}", p.display())]);
    }
    a
}

/// Guest framebuffer + gtk window. virtio-gpu without `xres`/`yres` often
/// advertises a large preferred mode; gtk `zoom-to-fit` then shrinks it.
/// Pin both to the same size, 1:1.
pub const DEFAULT_DISPLAY_WIDTH: u32 = 1280;
pub const DEFAULT_DISPLAY_HEIGHT: u32 = 800;

/// Kernel and init logs stay on serial; the screen is `svc:screen`'s tty1.
pub const QUIET_BOOT: &str = "quiet loglevel=0 vt.global_cursor_default=0 logo.nologo";

fn parse_dim(raw: Option<&str>, default: u32) -> u32 {
    raw.and_then(|s| s.parse().ok()).filter(|&n| (640..=7680).contains(&n)).unwrap_or(default)
}

fn display_size() -> (u32, u32) {
    (
        parse_dim(std::env::var("OATH_DISPLAY_WIDTH").ok().as_deref(), DEFAULT_DISPLAY_WIDTH),
        parse_dim(std::env::var("OATH_DISPLAY_HEIGHT").ok().as_deref(), DEFAULT_DISPLAY_HEIGHT),
    )
}

fn display_backend(window: bool) -> String {
    if window {
        // zoom-to-fit=off: gtk window is guest pixels, not a scaled-down 1080p.
        "gtk,zoom-to-fit=off,gl=off".into()
    } else {
        "none".into()
    }
}

fn virtio_gpu() -> String {
    let (w, h) = display_size();
    format!("virtio-gpu-pci,xres={w},yres={h}")
}

/// Guest pixels = host pixels. A HiDPI Wayland session otherwise scales
/// the gtk window (1280 guest → 2560 host).
pub fn qemu_command(args: &[String]) -> Command {
    let mut cmd = Command::new(&args[0]);
    cmd.args(&args[1..]);
    cmd.env("GDK_SCALE", "1");
    cmd.env("GDK_DPI_SCALE", "1");
    cmd
}

fn host_wants_window() -> bool {
    match std::env::var("OATH_DISPLAY") {
        Ok(v) if v == "none" || v == "0" => false,
        Ok(_) => true,
        Err(_) => std::env::var_os("DISPLAY").is_some(),
    }
}

/// A gtk window when the host wants one and this QEMU has gtk. pkg:qemu
/// is built without it, and QEMU refuses to start with a display it lacks.
fn opens_window(tools: &Tools) -> bool {
    if !host_wants_window() {
        return false;
    }
    let help = Command::new(&tools.qemu)
        .args(["-display", "help"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    if !lists_gtk(&help) {
        eprintln!("display: {} has no gtk, so no window", tools.qemu.display());
        return false;
    }
    true
}

/// `-display help` names one backend a line.
fn lists_gtk(help: &str) -> bool {
    help.lines().any(|l| l.trim() == "gtk")
}

pub fn ssh_port() -> u16 {
    std::env::var("OATH_SSH_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(2222)
}

/// Host public keys for QEMU fw_cfg inject. Derives .pub from default
/// private keys when missing (this host has `id_rsa` but no `id_rsa.pub`).
pub fn host_pubkeys_body() -> Option<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |line: String| {
        let line = line.trim().to_string();
        if !(line.starts_with("ssh-") || line.starts_with("ecdsa-")) {
            return;
        }
        let blob = line.split_whitespace().nth(1).unwrap_or("").to_string();
        if blob.is_empty() || !seen.insert(blob) {
            return;
        }
        keys.push(line);
    };
    if let Ok(p) = std::env::var("OATH_SSH_PUBKEY") {
        if let Ok(s) = fs::read_to_string(&p) {
            for l in s.lines() {
                push(l.to_string());
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let ssh = PathBuf::from(home).join(".ssh");
        if let Ok(rd) = fs::read_dir(&ssh) {
            for e in rd.flatten() {
                let name = e.file_name();
                let n = name.to_string_lossy();
                if n.ends_with(".pub") {
                    if let Ok(s) = fs::read_to_string(e.path()) {
                        for l in s.lines() {
                            push(l.to_string());
                        }
                    }
                }
            }
        }
        for name in ["id_ed25519", "id_ecdsa", "id_ecdsa_sk", "id_ed25519_sk", "id_rsa", "id_dsa"] {
            let privk = ssh.join(name);
            if privk.is_file() && !ssh.join(format!("{name}.pub")).is_file() {
                if let Ok(o) = Command::new("ssh-keygen")
                    .args(["-y", "-f", privk.to_str().unwrap()])
                    .stdin(Stdio::null())
                    .output()
                {
                    if o.status.success() {
                        if let Ok(s) = String::from_utf8(o.stdout) {
                            push(s);
                        }
                    }
                }
            }
        }
    }
    if let Ok(o) = Command::new("ssh-add").args(["-L"]).stdin(Stdio::null()).output() {
        if o.status.success() {
            if let Ok(s) = String::from_utf8(o.stdout) {
                for l in s.lines() {
                    push(l.to_string());
                }
            }
        }
    }
    if keys.is_empty() {
        eprintln!(
            "no host SSH public keys found (need ~/.ssh/*.pub, default id_rsa, ssh-agent, or OATH_SSH_PUBKEY)"
        );
        return None;
    }
    let mut body = keys.join("\n");
    body.push('\n');
    Some(body)
}

fn write_host_authorized(dest: &Path) -> Option<PathBuf> {
    let body = host_pubkeys_body()?;
    if fs::write(dest, &body).is_err() {
        return None;
    }
    eprintln!(
        "injecting {} SSH public key(s) into the guest",
        body.lines().filter(|l| !l.is_empty()).count()
    );
    dest.canonicalize().ok().or_else(|| Some(dest.to_path_buf()))
}

/// OpenSSH to the QEMU user-net hostfwd. Extra args are passed to ssh(1).
pub fn ssh(out: &Path, extra: &[String]) -> Result<i32> {
    if running_pid(out)?.is_none() {
        eprintln!("hint: no vm.pid — cargo make start  (or cargo make up in another terminal)");
    }
    let port = ssh_port();
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-p",
        &port.to_string(),
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "GlobalKnownHostsFile=/dev/null",
        "home@127.0.0.1",
    ])
    .args(extra)
    .stdin(Stdio::inherit())
    .stdout(Stdio::inherit())
    .stderr(Stdio::inherit());
    let status = cmd.status().context("ssh")?;
    Ok(status.code().unwrap_or(1))
}

fn netdev(port: u16) -> String {
    match std::env::var("OATH_BRIDGE") {
        Ok(br) if !br.is_empty() => format!("bridge,id=n0,br={br}"),
        _ => format!("user,id=n0,hostfwd=tcp:127.0.0.1:{port}-:22"),
    }
}

pub fn run_interactive(root: &Path, out: &Path) -> Result<i32> {
    let tools = crate::tools::load(root)?;
    tools.require_qemu()?;
    let img = load_image(&crate::output::latest(out)?.dir)?;
    let run = new_run(out, "int")?;
    let overlay = overlay_disk(&tools, &run, &img.backing)?;
    write_meta(&run, &tools, &img, &overlay, "int")?;
    let inject = write_host_authorized(&run.join("host.authorized"));
    let (serial_log, qemu_log) = (run.join("serial.log"), run.join("qemu.log"));
    let window = opens_window(&tools);
    let args = qemu_args(
        &tools,
        &img,
        &VmSpec {
            overlay: &overlay,
            serial_log: &serial_log,
            qemu_log: &qemu_log,
            serial: SerialMode::Stdio,
            inject_authorized: inject.as_deref(),
            window,
            ssh_port: ssh_port(),
            mem_mb: 4096,
            scratch: None,
            cpu: None,
        },
    );
    fs::write(run.join("qemu.cmd"), args.join(" ") + "\n")?;
    print_reachability(&run, window);
    let mut cmd = qemu_command(&args);
    cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    let status = cmd.status().context("qemu")?;
    let rc = status.code().unwrap_or(1);
    if let Ok(mut meta) =
        serde_json::from_str::<serde_json::Value>(&fs::read_to_string(run.join("meta.json"))?)
    {
        meta["ended"] = json!(utc_rfc3339());
        meta["qemu_exit"] = json!(rc);
        write_pretty(&run.join("meta.json"), &meta)?;
    }
    eprintln!("qemu exit {rc}  (logs in {})", run.display());
    Ok(rc)
}

fn pid_file(out: &Path) -> PathBuf {
    out.join("vm.pid")
}

fn run_file(out: &Path) -> PathBuf {
    out.join("vm.run")
}

fn pid_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

fn running_pid(out: &Path) -> Result<Option<i32>> {
    let p = pid_file(out);
    if !p.is_file() {
        return Ok(None);
    }
    let s = fs::read_to_string(&p).unwrap_or_default();
    let Ok(pid) = s.trim().parse::<i32>() else {
        let _ = fs::remove_file(&p);
        return Ok(None);
    };
    if pid_alive(pid) {
        Ok(Some(pid))
    } else {
        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(run_file(out));
        Ok(None)
    }
}

fn print_reachability(run: &Path, window: bool) {
    eprintln!("run: {}", run.display());
    eprintln!("serial log: {}", run.join("serial.log").display());
    if window {
        let (w, h) = display_size();
        eprintln!(
            "display: gtk {w}x{h} 1:1 (OATH_DISPLAY=none to hide; OATH_DISPLAY_WIDTH/HEIGHT)"
        );
    }
    if std::env::var("OATH_BRIDGE").map(|s| s.is_empty()).unwrap_or(true) {
        eprintln!("ssh: cargo make ssh   (port {})", ssh_port());
    } else {
        eprintln!(
            "ssh: guest is on bridge {} (DHCP: oath set net:net0 ipv4=dhcp)",
            std::env::var("OATH_BRIDGE").unwrap()
        );
    }
}

/// The QEMU arguments of an `up` or `start` run, its directory, and
/// whether it opens a window.
fn prepare_run(root: &Path, out: &Path, label: &str) -> Result<(Vec<String>, PathBuf, bool)> {
    let tools = crate::tools::load(root)?;
    tools.require_qemu()?;
    let img = load_image(&crate::output::latest(out)?.dir)?;
    let run = new_run(out, label)?;
    let overlay = overlay_disk(&tools, &run, &img.backing)?;
    write_meta(&run, &tools, &img, &overlay, label)?;
    let inject = write_host_authorized(&run.join("host.authorized"));
    let (serial_log, qemu_log) = (run.join("serial.log"), run.join("qemu.log"));
    let window = opens_window(&tools);
    let args = qemu_args(
        &tools,
        &img,
        &VmSpec {
            overlay: &overlay,
            serial_log: &serial_log,
            qemu_log: &qemu_log,
            serial: SerialMode::File,
            inject_authorized: inject.as_deref(),
            window,
            ssh_port: ssh_port(),
            mem_mb: 4096,
            scratch: None,
            cpu: None,
        },
    );
    fs::write(run.join("qemu.cmd"), args.join(" ") + "\n")?;
    Ok((args, run, window))
}

/// Foreground, serial in a file. Ctrl-C kills QEMU.
pub fn run_up(root: &Path, out: &Path) -> Result<i32> {
    if let Some(pid) = running_pid(out)? {
        bail!("already running pid {pid} — cargo make stop");
    }
    let (args, run, window) = prepare_run(root, out, "up")?;
    print_reachability(&run, window);
    eprintln!("Ctrl-C stops the VM");
    let mut cmd = qemu_command(&args);
    cmd.stdin(Stdio::null()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    let mut child = cmd.spawn().context("qemu")?;
    let pid = child.id() as i32;
    fs::write(pid_file(out), format!("{pid}\n"))?;
    fs::write(run_file(out), format!("{}\n", run.display()))?;
    let status = child.wait().context("qemu")?;
    let _ = fs::remove_file(pid_file(out));
    let _ = fs::remove_file(run_file(out));
    let rc = status.code().unwrap_or(1);
    eprintln!("qemu exit {rc}  (logs in {})", run.display());
    Ok(rc)
}

/// Background QEMU. Serial in the run dir. `cargo make stop` kills it.
pub fn start(root: &Path, out: &Path) -> Result<()> {
    if let Some(pid) = running_pid(out)? {
        bail!("already running pid {pid} — cargo make stop");
    }
    let (args, run, window) = prepare_run(root, out, "vm")?;
    let log = fs::File::create(run.join("qemu.out"))?;
    let mut cmd = qemu_command(&args);
    cmd.stdin(Stdio::null()).stdout(Stdio::from(log.try_clone()?)).stderr(Stdio::from(log));
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = cmd.spawn().context("qemu")?;
    let pid = child.id() as i32;
    fs::write(pid_file(out), format!("{pid}\n"))?;
    fs::write(run_file(out), format!("{}\n", run.display()))?;
    print_reachability(&run, window);
    eprintln!("pid {pid}");
    eprintln!("stop: cargo make stop");
    Ok(())
}

pub fn stop(out: &Path) -> Result<()> {
    let Some(pid) = running_pid(out)? else {
        eprintln!("not running");
        return Ok(());
    };
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    for _ in 0..20 {
        if !pid_alive(pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if pid_alive(pid) {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    let _ = fs::remove_file(pid_file(out));
    let _ = fs::remove_file(run_file(out));
    eprintln!("stopped pid {pid}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dim_default_and_bounds() {
        assert_eq!(parse_dim(None, 1280), 1280);
        assert_eq!(parse_dim(Some("nope"), 1280), 1280);
        assert_eq!(parse_dim(Some("0"), 1280), 1280);
        assert_eq!(parse_dim(Some("639"), 1280), 1280);
        assert_eq!(parse_dim(Some("7681"), 1280), 1280);
        assert_eq!(parse_dim(Some("1024"), 1280), 1024);
        assert_eq!(parse_dim(Some("1920"), 1280), 1920);
    }

    #[test]
    fn display_backend_gtk_is_one_to_one() {
        assert_eq!(display_backend(true), "gtk,zoom-to-fit=off,gl=off");
        assert_eq!(display_backend(false), "none");
    }

    #[test]
    fn gtk_only_when_qemu_lists_it() {
        let oath = "Available display backend types:\nnone\ndbus\n\n\
                    Some display backends support suboptions, which can be set with\n";
        assert!(!lists_gtk(oath));
        assert!(lists_gtk("Available display backend types:\nnone\ngtk\nsdl\n"));
        assert!(!lists_gtk(""));
    }

    #[test]
    fn virtio_gpu_pins_scanout() {
        // Default env: 1280x800. Don't assert env-dependent size here —
        // the format is the lock.
        let d = virtio_gpu();
        assert!(d.starts_with("virtio-gpu-pci,xres="), "{d}");
        assert!(d.contains(",yres="), "{d}");
        assert!(!d.contains("zoom-to-fit"));
    }
}
