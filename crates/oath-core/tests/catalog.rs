use std::sync::Mutex;

use oath_core::{
    apply_overlay, converge_pkg, copy_objects, fetch_and_converge_pkg, hash_tree, ingest_file,
    install_tree, is_realization_id, promote_slot, seed, Actor, ApplyHooks, Catalog, Error, Host,
    HostPower, Net, NullHooks, ObjectId, Pkg, PkgActual, Result, Slept, EXIT_CONFIRM, EXIT_SECURITY,
};
use serde_json::{json, Map};

/// Hooks for tests: snapshots are copies of `objects/` under a scratch
/// directory, the hostname lives in memory, packages link for real.
struct MemHooks {
    hostname: Mutex<String>,
    root: std::path::PathBuf,
    snaps: tempfile::TempDir,
    reboots: Mutex<u32>,
    sleeps: Mutex<u32>,
    /// The machine will not sleep (a device refuses).
    no_sleep: Mutex<bool>,
    /// net0's driver has no Wake-on-LAN.
    no_wol: Mutex<bool>,
    /// Services do not come up: PID 1 records them failed, and apply's
    /// wait for them is an error.
    no_start: Mutex<bool>,
    /// How many times apply converged a package (fetch, hash, link).
    pkg_converges: Mutex<u32>,
    /// Packages are fetched as on a machine (the pkg's `url`) before they link.
    fetches: bool,
}

impl MemHooks {
    fn new(root: std::path::PathBuf) -> Self {
        Self {
            hostname: Mutex::new("oath".into()),
            root,
            snaps: tempfile::tempdir().unwrap(),
            reboots: Mutex::new(0),
            sleeps: Mutex::new(0),
            no_sleep: Mutex::new(false),
            no_wol: Mutex::new(false),
            no_start: Mutex::new(false),
            pkg_converges: Mutex::new(0),
            fetches: false,
        }
    }
}

impl ApplyHooks for MemHooks {
    fn snapshot(&self, generation: u64) -> Result<()> {
        copy_objects(&self.root, &self.snaps.path().join(generation.to_string()))
    }
    fn snapshot_catalog(&self, generation: u64) -> Result<std::path::PathBuf> {
        let p = self.snaps.path().join(generation.to_string());
        if p.is_dir() {
            Ok(p)
        } else {
            Err(Error::Msg(format!("no snap {generation}")))
        }
    }
    fn converge_host(&self, desired: &Host, _previous: Option<&Host>) -> Result<Host> {
        *self.hostname.lock().unwrap() = desired.hostname.clone();
        Ok(Host {
            hostname: desired.hostname.clone(),
            power: HostPower::Run,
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
        *self.reboots.lock().unwrap() += 1;
        Ok(())
    }
    fn halt(&self) -> Result<()> {
        Ok(())
    }
    fn sleep(&self) -> Result<Slept> {
        if *self.no_sleep.lock().unwrap() {
            return Err(Error::Msg("could not sleep: the kernel refused".into()));
        }
        *self.sleeps.lock().unwrap() += 1;
        Ok(Slept { state: "deep".into(), ..Default::default() })
    }
    fn check_net(&self, desired: &Net) -> Result<()> {
        if desired.wake && *self.no_wol.lock().unwrap() {
            return Err(Error::hint("net0's driver (virtio_net) has no Wake-on-LAN", "x"));
        }
        Ok(())
    }
    fn wait_converge(&self, id: &ObjectId, _enabled: bool) -> Result<()> {
        if !*self.no_start.lock().unwrap() {
            return Ok(());
        }
        let failed = json!({ "state": "failed", "reason": "cannot start /bin/slep" });
        oath_core::write_json(&oath_core::status_path(&self.root, id), &failed)?;
        Err(Error::hint(format!("{id} did not become running"), format!("oath get {id}")))
    }
    fn converge_pkg(&self, id: &ObjectId, desired: &Pkg) -> Result<PkgActual> {
        *self.pkg_converges.lock().unwrap() += 1;
        if self.fetches && desired.present {
            let bin = self.root.join("bin");
            let (actual, _) = fetch_and_converge_pkg(&self.root, &bin, &id.name, desired)?;
            return Ok(actual);
        }
        let store = self.root.join("store/pkg").join(&id.name).join("bin");
        if !store.is_dir() {
            return Ok(PkgActual {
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
            });
        }
        converge_pkg(&self.root, &self.root.join("bin"), &id.name, desired.present, &desired.hash)
    }
}

/// A seeded catalog plus what these tests act on. The product seed has no
/// fixtures; a test adds them the way a machine overlay would.
fn tmp() -> (tempfile::TempDir, Catalog) {
    let (d, cat) = seeded();
    let fixtures = json!({"objects": {
        "svc:hold": {"exec": ["/bin/sleep", "86400000"], "wants": ["svc:serial"],
                     "restart": "always", "enabled": true},
        "pkg:hello": {"present": false, "description": "Canary. /bin/hello prints hello."}
    }});
    apply_overlay(d.path(), &fixtures).unwrap();
    (d, cat)
}

fn seeded() -> (tempfile::TempDir, Catalog) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    seed(&root).unwrap();
    let cat = Catalog::open(&root).unwrap();
    (d, cat)
}

#[test]
fn seed_lists_host() {
    let (_d, cat) = seeded();
    let ids: Vec<String> = cat.ls(None).unwrap().iter().map(|i| i.to_string()).collect();
    for want in [
        "host:local",
        "svc:serial",
        "svc:sshd",
        "svc:time",
        "svc:login",
        "pkg:bash",
        "pkg:glibc",
        "pkg:dhcpcd",
        "pkg:chrony",
        "pkg:btrfs",
        "pkg:oath",
        "pkg:libxcrypt",
        "pkg:openssh",
        "pkg:util-linux",
        "pkg:dosfstools",
        "pkg:curl",
        "pkg:zsh",
        "pkg:claude-code",
        "pkg:claude-code-src",
        "plan:claude-code",
        "pkg:codex",
        "pkg:codex-src",
        "plan:codex",
        "pkg:grok-build",
        "pkg:grok-build-src",
        "plan:grok-build",
        "pkg:antigravity-cli",
        "pkg:antigravity-cli-src",
        "plan:antigravity-cli",
        "net:net0",
        "ssh:local",
        "snap:current",
    ] {
        assert!(ids.iter().any(|i| i == want), "missing {want}");
    }
    // Devices are discovered on the machine, not seeded.
    assert!(!ids.iter().any(|i| i.starts_with("dev:")), "{ids:?}");
    // 7 svc and host, 38 packages, four recipes (two packages and a plan
    // each), net:net0, ssh:local, snap:current.
    assert!(ids.iter().any(|i| i == "svc:oom"), "{ids:?}");
    assert_eq!(ids.len(), 61, "{ids:?}");
    let idx = cat.index_text().unwrap();
    assert!(idx.contains("You are on **Oath**"));
    assert!(idx.contains("`pkg`"));
    // The recipe (R23) is where an agent looks first.
    assert!(idx.contains("## Recipes"), "{idx}");
    for plan in ["claude-code", "codex", "grok-build", "antigravity-cli"] {
        assert!(idx.contains(&format!("`sudo oath build plan:{plan}`")), "{idx}");
    }
    let host = cat.get(&"host:local".parse().unwrap()).unwrap();
    assert_eq!(
        host.desired,
        json!({
            "hostname": "oath",
            "power": "run",
            "origins": ["https://store.oath.moonlight.pm"],
            "profile": "base",
            "publishers": [
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIH+YKD3yXYsGJMxwpBIWSYP7VuQvjhzGG+LWvYhKTESD oath@buccina",
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINHGUbuGTRx29m0TbPyzK6YnA/+TC2nOUdGmHFYv0wry oath@niarada"
            ]
        })
    );
    let net = cat.get(&"net:net0".parse().unwrap()).unwrap();
    assert_eq!(net.desired["ipv4"], "dhcp");
    let serial = cat.get(&"svc:serial".parse().unwrap()).unwrap();
    assert_eq!(serial.desired["exec"][0], "/lib/oath/serial-login");
    let screen = cat.get(&"svc:screen".parse().unwrap()).unwrap();
    assert_eq!(screen.desired["exec"][0], "/lib/oath/screen-login");
    assert_eq!(screen.desired["user"], "home");
    let sshd = cat.get(&"svc:sshd".parse().unwrap()).unwrap();
    let exec = sshd.desired["exec"].as_array().unwrap();
    // OpenSSH (R36); sshd_config, not the argv, refuses root.
    assert_eq!(exec[0], "/bin/sshd");
    assert!(!exec.iter().any(|v| v.as_str().unwrap_or("").contains("/root/.ssh")));
    assert!(cat.get(&"pkg:openssh".parse().unwrap()).unwrap().meta.fixed, "sshd");
    let oath = cat.get(&"pkg:oath".parse().unwrap()).unwrap();
    assert!(oath.meta.fixed);
    assert!(cat.get(&"pkg:zsh".parse().unwrap()).unwrap().meta.fixed, "the login shell");
    assert!(cat.get(&"pkg:certs".parse().unwrap()).unwrap().meta.fixed, "CA roots");
    let curl = cat.get(&"pkg:curl".parse().unwrap()).unwrap();
    assert!(!curl.meta.fixed);
    // Seeding writes spec; status is the machine's to observe.
    assert!(curl.actual.is_null());
    assert!(!cat.root().join("status").exists());
}

fn write_hello_store(root: &std::path::Path) {
    let p = root.join("store/pkg/hello/bin/hello");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, "hello-payload\n").unwrap();
}

#[test]
fn set_diff_apply_hostname() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("hostname".into(), json!("atlas"));
    cat.set_fields(&id, fields).unwrap();
    let drift = cat.diff(Some(&id)).unwrap();
    assert_eq!(drift.len(), 1);
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.hostname.lock().unwrap(), "atlas");
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["hostname"], "atlas");
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
}

#[test]
fn reboot_needs_confirm() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("power".into(), json!("reboot"));
    cat.set_fields(&id, fields).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_CONFIRM);
    assert!(!err.to_string().contains("boot generation"), "{err}");
    let r = cat.apply(None, true, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.reboots.lock().unwrap(), 1);
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.desired["power"], "run");
    // Power alone is not configuration: no generation, nothing to undo.
    assert!(r.power_only);
    assert_eq!(cat.get(&"snap:current".parse().unwrap()).unwrap().desired["generation"], 0);
    assert_eq!(results(&cat).last().unwrap(), &("ok".to_string(), None));
    assert!(cat.undo(&Actor::unknown(), &hooks).is_err(), "nothing to undo");
    // With a real change it is one generation like any other.
    set(&cat, "host:local", "hostname", json!("both")).unwrap();
    set(&cat, "host:local", "power", json!("reboot")).unwrap();
    let r = cat.apply(None, true, &Actor::unknown(), &hooks).unwrap();
    assert!(!r.power_only && r.generation == 1);
}

#[test]
fn sleep_needs_confirm_and_comes_back_to_run() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    set(&cat, "host:local", "power", json!("sleep")).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_CONFIRM);
    assert_eq!(*hooks.sleeps.lock().unwrap(), 0);
    let r = cat.apply(Some(vec![id.clone()]), true, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.sleeps.lock().unwrap(), 1);
    assert_eq!(*hooks.reboots.lock().unwrap(), 0);
    assert!(r.power_only && r.slept.as_ref().is_some_and(|s| s.state == "deep"));
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.desired["power"], "run");
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
    assert_eq!(cat.get(&"snap:current".parse().unwrap()).unwrap().desired["generation"], 0);
    // Again, as the desk asks it each time.
    set(&cat, "host:local", "power", json!("sleep")).unwrap();
    cat.apply(Some(vec![id.clone()]), true, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.sleeps.lock().unwrap(), 2);
    // A sleep that does not happen is an error in the log, and power is
    // run again.
    *hooks.no_sleep.lock().unwrap() = true;
    set(&cat, "host:local", "power", json!("sleep")).unwrap();
    assert!(cat.apply(Some(vec![id.clone()]), true, &Actor::unknown(), &hooks).is_err());
    assert_eq!(results(&cat).last().unwrap().0, "error");
    assert_eq!(cat.get(&id).unwrap().desired["power"], "run");
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
}

#[test]
fn net_wake_is_neither_confirm_class_nor_on_probation() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    set(&cat, "net:net0", "wake", json!(true)).unwrap();
    let r = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert!(r.probation.is_none() && r.generation == 1);
    assert_eq!(cat.get(&"net:net0".parse().unwrap()).unwrap().desired["wake"], true);
    set(&cat, "net:net0", "wake", json!("yes")).unwrap_err();
}

#[test]
fn net_wake_without_wake_on_lan_is_refused_before_a_generation() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    *hooks.no_wol.lock().unwrap() = true;
    set(&cat, "net:net0", "wake", json!(true)).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert!(err.to_string().contains("has no Wake-on-LAN"), "{err}");
    assert_eq!(results(&cat).last().unwrap().0, "refused");
    assert_eq!(cat.get(&"snap:current".parse().unwrap()).unwrap().desired["generation"], 0);
    // Off asks nothing of the driver.
    set(&cat, "net:net0", "wake", json!(false)).unwrap();
    assert_eq!(cat.apply(None, false, &Actor::unknown(), &hooks).unwrap().generation, 1);
}

#[test]
fn the_log_names_the_tool_and_what_it_forced() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let agent = Actor { via: Some("mcp:claude-code".into()), ..Actor::unknown() };
    set(&cat, "host:local", "power", json!("halt")).unwrap();
    assert!(cat.apply(None, false, &agent, &hooks).is_err());
    set(&cat, "host:local", "power", json!("run")).unwrap();
    set(&cat, "host:local", "hostname", json!("atlas")).unwrap();
    cat.apply(None, false, &agent, &hooks).unwrap();
    sshd_env(&cat, "4");
    cat.apply(None, true, &agent, &hooks).unwrap();
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    let log = cat.log_lines().unwrap();
    let (refused, plain, forced, undo) = (&log[0], &log[1], &log[2], &log[3]);
    assert_eq!(refused["result"], "refused");
    assert_eq!(refused["actor"]["via"], "mcp:claude-code");
    assert!(refused.get("confirm").is_none());
    assert_eq!(plain["result"], "ok");
    assert!(plain.get("confirm").is_none());
    assert_eq!(forced["confirm"], true);
    assert_eq!(forced["actor"]["via"], "mcp:claude-code");
    assert!(undo["actor"].get("via").is_none(), "the owner ran undo");
    assert!(undo.get("confirm").is_none());
}

/// A VM, 2026-11-10: `oath set snap:current generation=1` and `oath apply
/// --confirm` took a new generation and changed nothing.
#[test]
fn snap_current_is_not_set() {
    let (_d, cat) = tmp();
    let e = set(&cat, "snap:current", "generation", json!(1)).unwrap_err();
    match e {
        Error::Hint { message, hint } => {
            assert!(message.contains("snap:current is read-only"), "{message}");
            assert!(hint.contains("boot menu") && hint.contains("oath undo"), "{hint}");
        }
        other => panic!("{other:?}"),
    }
    let cur = cat.get(&"snap:current".parse().unwrap()).unwrap();
    assert_eq!(cur.desired["generation"], 0);
    assert!(cat.diff(None).unwrap().is_empty());
}

/// A VM, 2026-11-10: the refusal said an older generation is booted from
/// the boot menu, which boots `@` or an archived boot (`@boot-N`), never
/// an apply's `@gen-N`.
#[test]
fn snap_current_names_undo_for_a_generation_and_the_boot_menu_for_a_boot() {
    let (_d, cat) = tmp();
    let e = set(&cat, "snap:current", "generation", json!(1)).unwrap_err();
    let hint = e.hint_str().unwrap();
    assert!(hint.contains("`oath undo` goes back one apply at a time"), "{hint}");
    assert!(hint.contains("boot menu boots an archived boot, not a generation"), "{hint}");
}

#[test]
fn undo_restores_hostname() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("hostname".into(), json!("atlas"));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.hostname.lock().unwrap(), "oath");
}

#[test]
fn unknown_field_hints_schema() {
    let (_d, cat) = tmp();
    let id: ObjectId = "host:local".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("nope".into(), json!("x"));
    let err = cat.set_fields(&id, fields).unwrap_err();
    match err {
        Error::Hint { hint, .. } => assert!(hint.contains("schema")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn second_apply_after_undo_uses_new_generation() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("hostname".into(), json!("atlas"));
    cat.set_fields(&id, fields).unwrap();
    let r1 = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    let mut fields = Map::new();
    fields.insert("hostname".into(), json!("beta"));
    cat.set_fields(&id, fields).unwrap();
    let r2 = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert!(r2.generation > r1.generation, "{} vs {}", r2.generation, r1.generation);
}

#[test]
fn svc_undo_restores_enabled() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "svc:hold".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("enabled".into(), json!(false));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.desired["enabled"], json!(true));
}

#[test]
fn apply_noop_on_in_sync() {
    let (_d, cat) = tmp();
    let r = cat.apply(None, false, &Actor::unknown(), &NullHooks).unwrap();
    assert!(r.ids.is_empty());
}

#[test]
fn pkg_present_links_and_undo() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(true));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let link = d.path().join("bin/hello");
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    let target = std::fs::read_link(&link).unwrap();
    assert!(target.ends_with("store/pkg/hello/bin/hello"), "{target:?}");
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["present"], json!(true));
    assert_eq!(obj.actual["links"], json!(["hello"]));

    let mut fields = Map::new();
    fields.insert("present".into(), json!(false));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    assert!(link.symlink_metadata().is_err());
    assert!(d.path().join("store/pkg/hello/bin/hello").is_file());
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["present"], json!(false));

    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.desired["present"], json!(true));
    assert_eq!(obj.actual["present"], json!(true));
}

/// Undoing every apply puts the object back exactly as seeded: no field
/// the seed did not have (a long-lived machine checks `oath diff` after).
#[test]
fn pkg_undo_to_start_is_in_sync() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let seeded = cat.get(&id).unwrap().desired;
    for present in [true, false] {
        let mut fields = Map::new();
        fields.insert("present".into(), json!(present));
        cat.set_fields(&id, fields).unwrap();
        cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    }
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    let drift = cat.diff(Some(&id)).unwrap();
    assert!(drift.is_empty(), "{:?}", drift.iter().map(|d| &d.fields).collect::<Vec<_>>());
    let desired = cat.get(&id).unwrap().desired;
    assert_eq!(desired.get("url"), seeded.get("url"));
}

#[test]
fn pkg_collision_refuses() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    std::fs::write(d.path().join("bin/hello"), "another-build\n").unwrap();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(true));
    cat.set_fields(&id, fields).unwrap();
    let err = cat.apply(Some(vec![id]), false, &Actor::unknown(), &hooks).unwrap_err();
    match err {
        Error::Hint { message, hint } => {
            assert!(message.contains("exists"), "{message}");
            assert!(hint.contains("schema"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read_to_string(d.path().join("bin/hello")).unwrap(), "another-build\n");
}

#[test]
fn pkg_not_removable_refuses_absent() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:bash".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(false));
    let err = cat.set_fields(&id, fields).unwrap_err();
    match err {
        Error::Hint { message, .. } => assert!(message.contains("not removable"), "{message}"),
        other => panic!("{other:?}"),
    }
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.desired["present"], json!(true));

    write_json_present_false(d.path(), "bash");
    let err = cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap_err();
    match err {
        Error::Hint { message, .. } => assert!(message.contains("not removable"), "{message}"),
        other => panic!("{other:?}"),
    }
}

/// A package seeded fixed that this build's base no longer fixes (dropbear
/// after R36) can be removed: `meta.fixed` is what the seed said then.
#[test]
fn pkg_the_base_no_longer_fixes_is_removable() {
    let (d, cat) = tmp();
    let id: ObjectId = "pkg:curl".parse().unwrap();
    let meta_path = d.path().join("objects/pkg/curl/meta.json");
    let mut meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    meta["fixed"] = json!(true);
    oath_core::write_json(&meta_path, &meta).unwrap();
    assert!(cat.get(&id).unwrap().meta.fixed);
    let mut fields = Map::new();
    fields.insert("present".into(), json!(false));
    cat.set_fields(&id, fields).unwrap();
    assert_eq!(cat.get(&id).unwrap().desired["present"], json!(false));
}

/// A machine updated to an image whose base profile fixes a new package
/// (`pkg:zsh`, home's login shell) gets it through `oath new`: it is not
/// removable all the same, and undoing the apply that made it keeps it.
#[test]
fn base_fixed_package_made_by_new_stays() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:zsh".parse().unwrap();
    std::fs::remove_dir_all(d.path().join("objects/pkg/zsh")).unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(true));
    cat.new_object(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let obj = cat.get(&id).unwrap();
    assert!(!obj.meta.fixed);
    assert_eq!(obj.actual["removable"], json!(false));
    let err = cat.remove_object(&id).unwrap_err();
    assert!(err.to_string().contains("not removable"), "{err}");

    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().desired["present"], json!(true));
}

#[test]
fn net_up_down_undo() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "net:net0".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("up".into(), json!(false));
    cat.set_fields(&id, fields).unwrap();
    let err = cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_CONFIRM, "net changes can cut off SSH");
    cat.apply(Some(vec![id.clone()]), true, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["up"], json!(false));
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().desired["up"], json!(true));
    assert_eq!(cat.get(&id).unwrap().actual["up"], json!(true));
}

#[test]
fn svc_wants_cycle_refuses_apply() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let hold: ObjectId = "svc:hold".parse().unwrap();
    let sshd: ObjectId = "svc:sshd".parse().unwrap();
    let mut a = Map::new();
    a.insert("wants".into(), json!(["svc:sshd"]));
    cat.set_fields(&hold, a).unwrap();
    let mut b = Map::new();
    b.insert("wants".into(), json!(["svc:hold"]));
    cat.set_fields(&sshd, b).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    match err {
        Error::Hint { message, .. } => assert!(message.contains("cycle"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn dev_not_removable() {
    let (_d, cat) = tmp();
    let found = vec![("net0".to_string(), oath_core::DevActual::default())];
    cat.write_devices(&cat.lock().unwrap(), &found).unwrap();
    let id: ObjectId = "dev:net0".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(false));
    let err = cat.set_fields(&id, fields).unwrap_err();
    match err {
        Error::Hint { message, .. } => assert!(message.contains("not removable"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn ssh_authorized_undo() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "ssh:local".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("authorized".into(), json!(["ssh-ed25519 AAAATEST"]));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["authorized"], json!(["ssh-ed25519 AAAATEST"]));
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().desired["authorized"], json!([]));
}

fn write_json_present_false(root: &std::path::Path, name: &str) {
    let p = root.join("objects/pkg").join(name).join("desired.json");
    std::fs::write(p, "{\n  \"present\": false\n}\n").unwrap();
}

#[test]
fn pack_hash_in_path_and_pin() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    let hash = promote_slot(d.path(), "hello", None).unwrap();
    assert!(is_realization_id(&hash), "{hash}");
    assert!(d.path().join("store/pkg/hello").join(&hash).join("bin/hello").is_file());
    assert!(d
        .path()
        .join("store/pkg/hello/live")
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink());
    let obj = cat.get(&"pkg:hello".parse().unwrap()).unwrap();
    assert_eq!(obj.desired["hash"], json!(hash));

    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(true));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let target = std::fs::read_link(d.path().join("bin/hello")).unwrap();
    assert!(target.ends_with(format!("store/pkg/hello/{hash}/bin/hello")), "{target:?}");
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["hash"], json!(hash));
    assert_eq!(obj.actual["present"], json!(true));
}

/// A package split in two (R47): the old tree and a new package both
/// ship a name, which linking would refuse half-way; the slim tree does
/// not.
#[test]
fn link_clashes_names_a_name_two_trees_ship() {
    let (d, _cat) = tmp();
    let tree = |dir: &str, bins: &[&str]| {
        let t = d.path().join(dir);
        std::fs::create_dir_all(t.join("bin")).unwrap();
        for b in bins {
            std::fs::write(t.join("bin").join(b), format!("{dir} {b}\n")).unwrap();
        }
        t
    };
    let fat = tree("fat", &["sola-river", "sola-terminal"]);
    let fat = install_tree(d.path(), "sola", &fat, None, "").unwrap();
    let slim = install_tree(d.path(), "sola", &tree("slim", &["sola-river"]), None, "").unwrap();
    let app = install_tree(d.path(), "sola-terminal", &tree("app", &["sola-terminal"]), None, "")
        .unwrap();
    let pkgs = |sola: &str| {
        vec![("sola".to_string(), sola.to_string()), ("sola-terminal".to_string(), app.clone())]
    };
    assert_eq!(
        oath_core::link_clashes(d.path(), &pkgs(&fat)),
        [("/bin/sola-terminal".to_string(), "sola".to_string(), "sola-terminal".to_string())]
    );
    assert!(oath_core::link_clashes(d.path(), &pkgs(&slim)).is_empty());
    // A tree not in the store yet is not checked.
    let missing = format!("sha256-{}", "0".repeat(64));
    assert!(oath_core::link_clashes(d.path(), &pkgs(&missing)).is_empty());
}

#[test]
fn pack_second_tree_stays_unlinked() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    let h1 = promote_slot(d.path(), "hello", None).unwrap();
    let other = d.path().join("hello-wip");
    std::fs::create_dir_all(other.join("bin")).unwrap();
    std::fs::write(other.join("bin/hello"), "other\n").unwrap();
    let h2 = install_tree(d.path(), "hello", &other, None, "").unwrap();
    assert_ne!(h1, h2);
    assert!(d.path().join("store/pkg/hello").join(&h1).join("bin/hello").is_file());
    assert!(d.path().join("store/pkg/hello").join(&h2).join("bin/hello").is_file());

    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(true));
    fields.insert("hash".into(), json!(h1));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let target = std::fs::read_link(d.path().join("bin/hello")).unwrap();
    assert!(target.to_string_lossy().contains(&h1), "{target:?}");
    assert!(!target.to_string_lossy().contains(&h2), "{target:?}");

    let mut fields = Map::new();
    fields.insert("hash".into(), json!(h2));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let target = std::fs::read_link(d.path().join("bin/hello")).unwrap();
    assert!(target.to_string_lossy().contains(&h2), "{target:?}");
    assert!(d.path().join("store/pkg/hello").join(&h1).join("bin/hello").is_file());
}

/// An update moves an off package's pin to a tree it never fetches: apply
/// records the pin, not a hash of the slot directory, so nothing stays in
/// drift, and `live` stays on the tree it named.
#[test]
fn pack_off_with_an_unfetched_pin_is_in_sync() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    let h1 = promote_slot(d.path(), "hello", None).unwrap();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let unfetched = format!("sha256-{}", "4b".repeat(32));
    set(&cat, "pkg:hello", "hash", json!(unfetched)).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.applied(&id).unwrap().unwrap()["hash"], json!(unfetched));
    let drift = cat.diff(Some(&id)).unwrap();
    assert!(drift.is_empty(), "{:?}", drift.iter().map(|d| &d.fields).collect::<Vec<_>>());
    let live = std::fs::read_link(d.path().join("store/pkg/hello/live")).unwrap();
    assert!(live.to_string_lossy().contains(&h1), "{live:?}");
    assert!(!d.path().join("bin/hello").exists());
}

#[test]
fn pack_hash_mismatch_refuses() {
    let (d, _cat) = tmp();
    write_hello_store(d.path());
    let tree = d.path().join("store/pkg/hello");
    let err = install_tree(
        d.path(),
        "hello",
        &tree,
        None,
        "sha256-0000000000000000000000000000000000000000000000000000000000000000",
    )
    .unwrap_err();
    match err {
        Error::Hint { message, .. } => assert!(message.contains("does not match"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn pack_components_and_advisories_on_actual() {
    let (d, cat) = tmp();
    let stage = d.path().join("stage-hello");
    std::fs::create_dir_all(stage.join("bin")).unwrap();
    std::fs::write(stage.join("bin/hello"), b"hello\n").unwrap();
    std::fs::write(
        stage.join("components.json"),
        "{\n  \"components\": [\n    {\n      \"name\": \"hello\",\n      \"version\": \"1.0\",\n      \"purl\": \"pkg:generic/hello@1.0\"\n    }\n  ]\n}\n",
    )
    .unwrap();
    let h = install_tree(d.path(), "hello", &stage, None, "").unwrap();
    let adv = d.path().join("store/adv/hello").join(format!("{h}.json"));
    std::fs::create_dir_all(adv.parent().unwrap()).unwrap();
    std::fs::write(
        &adv,
        format!(
            "{{\n  \"hash\": \"{h}\",\n  \"pkg\": \"pkg:hello\",\n  \"advisories\": [\n    {{\n      \"id\": \"CVE-TEST-1\",\n      \"url\": \"https://example.invalid/CVE-TEST-1\"\n    }}\n  ]\n}}\n"
        ),
    )
    .unwrap();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(true));
    fields.insert("hash".into(), json!(h.clone()));
    cat.set_fields(&id, fields).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let obj = cat.get(&id).unwrap();
    let comps = obj.actual["components"].as_array().unwrap();
    assert_eq!(comps[0]["name"], "hello");
    assert_eq!(comps[0]["version"], "1.0");
    assert_eq!(comps[0]["purl"], "pkg:generic/hello@1.0");
    let advs = obj.actual["advisories"].as_array().unwrap();
    assert_eq!(advs[0]["id"], "CVE-TEST-1");
}

#[test]
fn seed_pkg_has_description_and_home() {
    let (_d, cat) = tmp();
    let obj = cat.get(&"pkg:curl".parse().unwrap()).unwrap();
    let desc = obj.desired["description"].as_str().unwrap();
    let home = obj.desired["home"].as_str().unwrap();
    assert!(desc.contains("curl"), "{desc}");
    assert!(home.starts_with("https://"), "{home}");
}

#[test]
fn ingest_file_reports_hash() {
    let (d, _cat) = tmp();
    let h = ingest_file(d.path(), "fetchme", b"fetched\n", None, "").unwrap();
    assert!(is_realization_id(&h), "{h}");
    assert_eq!(hash_tree(&d.path().join("store/pkg/fetchme").join(&h)).unwrap(), h);
    assert!(d.path().join("store/pkg/fetchme").join(&h).join("bin/fetchme").is_file());
}

/// Seed plus `pkg:libfoo` and `pkg:app`, where app needs libfoo, both
/// applied present.
fn tmp_with_needs() -> (tempfile::TempDir, Catalog) {
    let (d, cat) = tmp();
    let h = format!("sha256-{}", "a".repeat(64));
    oath_core::apply_overlay(
        d.path(),
        &json!({"objects": {
            "pkg:libfoo": {"present": true, "hash": h},
            "pkg:app": {"present": true, "hash": h, "needs": [{"id": "pkg:libfoo", "hash": h}]}
        }}),
    )
    .unwrap();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let ids = vec!["pkg:libfoo".parse().unwrap(), "pkg:app".parse().unwrap()];
    cat.apply(Some(ids), false, &Actor::unknown(), &hooks).unwrap();
    (d, cat)
}

#[test]
fn pkg_needs_refuses_need_off_while_user_present() {
    let (d, cat) = tmp_with_needs();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let lib: ObjectId = "pkg:libfoo".parse().unwrap();
    let mut fields = Map::new();
    fields.insert("present".into(), json!(false));
    cat.set_fields(&lib, fields).unwrap();
    let err = cat.apply(Some(vec![lib.clone()]), false, &Actor::unknown(), &hooks).unwrap_err();
    match err {
        Error::Hint { message, hint } => {
            assert!(message.contains("needed by"), "{message}");
            assert!(hint.contains("app") || hint.contains("present=false"), "{hint}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(cat.applied(&lib).unwrap().unwrap()["present"], json!(true));
}

#[test]
fn pkg_needs_allows_need_off_after_user() {
    let (d, cat) = tmp_with_needs();
    let hooks = MemHooks::new(d.path().to_path_buf());
    for name in ["app", "libfoo"] {
        let id: ObjectId = format!("pkg:{name}").parse().unwrap();
        let mut fields = Map::new();
        fields.insert("present".into(), json!(false));
        cat.set_fields(&id, fields).unwrap();
        cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
        assert_eq!(cat.get(&id).unwrap().actual["present"], json!(false));
    }
}

fn set(cat: &Catalog, id: &str, k: &str, v: serde_json::Value) -> Result<()> {
    let mut m = Map::new();
    m.insert(k.into(), v);
    cat.set_fields(&id.parse().unwrap(), m)
}

fn results(cat: &Catalog) -> Vec<(String, Option<u64>)> {
    cat.log_lines()
        .unwrap()
        .iter()
        .map(|r| (r["result"].as_str().unwrap().to_string(), r["generation"].as_u64()))
        .collect()
}

#[test]
fn set_refuses_a_value_of_the_wrong_type() {
    let (_d, cat) = tmp();
    assert!(set(&cat, "svc:hold", "restart", json!("sometimes")).is_err());
    assert!(set(&cat, "svc:hold", "enabled", json!("yes")).is_err());
    assert!(set(&cat, "host:local", "hostname", json!("no spaces")).is_err());
    assert!(set(&cat, "net:net0", "ipv4", json!("10.0.0.300/24")).is_err());
    assert!(set(&cat, "pkg:hello", "hash", json!("abc")).is_err());
    set(&cat, "net:net0", "ipv4", json!("10.0.0.3/24")).unwrap();
    let hold = cat.get(&"svc:hold".parse().unwrap()).unwrap();
    assert_eq!(hold.desired["restart"], "always");
}

#[test]
fn net_refuses_a_gateway_or_dns_that_is_no_address() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let e = set(&cat, "net:net0", "gateway", json!("notanaddr")).unwrap_err().to_string();
    assert!(e.contains("gateway is an IPv4 address"), "{e}");
    assert!(set(&cat, "net:net0", "gateway", json!("fd00::1")).is_err());
    let e = set(&cat, "net:net0", "dns", json!(["10.0.0.1", "dns.example"])).unwrap_err();
    assert!(e.to_string().contains("`dns.example` is not an IPv4 or IPv6 address"), "{e}");
    assert!(set(&cat, "net:net0", "dns", json!("10.0.0.1")).is_err(), "a list");
    assert!(cat.diff(None).unwrap().is_empty(), "refused sets change nothing");
    set(&cat, "net:net0", "dns", json!(["10.0.0.1", "fd00::53"])).unwrap();
    // Not a lockout: no --confirm, no probation.
    let r = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(r.probation, None);
    let net = cat.get(&"net:net0".parse().unwrap()).unwrap();
    assert_eq!(net.actual["dns"], json!(["10.0.0.1", "fd00::53"]));
    set(&cat, "net:net0", "gateway", json!("10.0.0.1")).unwrap();
    set(&cat, "net:net0", "ipv4", json!("10.0.0.3/24")).unwrap();
    assert!(cat.apply(None, false, &Actor::unknown(), &hooks).is_err(), "ipv4 needs --confirm");
}

#[test]
fn a_timezone_is_a_posix_tz_string_and_no_zone_name() {
    let (_d, cat) = tmp();
    let e = set(&cat, "host:local", "timezone", json!("America/Denver")).unwrap_err();
    match e {
        Error::Hint { message, hint } => {
            assert!(message.contains("not a POSIX TZ string"), "{message}");
            assert!(hint.contains("MST7MDT,M3.2.0,M11.1.0") && hint.contains("UTC0"), "{hint}");
            assert!(hint.contains("No zoneinfo ships"), "{hint}");
        }
        other => panic!("{other:?}"),
    }
    for good in ["UTC0", "CET-1CEST,M3.5.0,M10.5.0/3", ""] {
        set(&cat, "host:local", "timezone", json!(good)).unwrap();
    }
    // Every timezone the seed profiles and the machines' overlays name.
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for dir in ["crates/oath-core/seed", "hosts"] {
        for e in std::fs::read_dir(repo.join(dir)).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "json") {
                let doc: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
                timezones(&doc, &mut found);
            }
        }
    }
    assert!(found.len() >= 4, "{found:?}");
    for tz in found {
        set(&cat, "host:local", "timezone", tz.clone()).unwrap_or_else(|e| panic!("{tz}: {e}"));
    }
}

fn timezones(v: &serde_json::Value, out: &mut Vec<serde_json::Value>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                if k == "timezone" {
                    out.push(x.clone());
                } else {
                    timezones(x, out);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| timezones(x, out)),
        _ => {}
    }
}

#[test]
fn host_names_other_machines() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    for bad in [
        json!({"novus": "10.0.0.300"}),
        json!({"no vus": "10.0.0.5"}),
        json!({"localhost": "10.0.0.5"}),
        json!({"oath": "10.0.0.5"}),
        json!(["novus"]),
    ] {
        assert!(set(&cat, "host:local", "hosts", bad.clone()).is_err(), "{bad}");
    }
    set(&cat, "host:local", "hosts", json!({"novus": "10.0.0.5", "nas": "fd00::12"})).unwrap();
    assert_eq!(cat.diff(Some(&id)).unwrap().len(), 1);
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["hosts"]["novus"], "10.0.0.5");
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
    set(&cat, "host:local", "hosts", json!({})).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["hosts"], json!({}));
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
}

#[test]
fn host_seat_hid_lists_vendor_and_product() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    for bad in [
        json!(["3554"]),
        json!(["3554:f510:0"]),
        json!(["0x3554:f510"]),
        json!(["3554:f510", "3554:F510"]),
        json!("3554:f510"),
    ] {
        assert!(set(&cat, "host:local", "seat_hid", bad.clone()).is_err(), "{bad}");
    }
    set(&cat, "host:local", "seat_hid", json!(["3554:F510"])).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["seat_hid"], json!(["3554:F510"]));
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
}

#[test]
fn host_zram_validates_and_applies() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    // Absent in seed: no drift until set.
    assert!(cat.get(&id).unwrap().desired.get("zram").is_none());
    for bad in [json!(""), json!("0G"), json!("15M"), json!("1025G"), json!("4GB"), json!("AUTO")] {
        assert!(set(&cat, "host:local", "zram", bad.clone()).is_err(), "{bad}");
    }
    assert!(set(&cat, "host:local", "zram_status", json!({})).is_err());
    set(&cat, "host:local", "zram", json!("4G")).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["zram"], json!("4G"));
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
    set(&cat, "host:local", "zram", json!("off")).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["zram"], json!("off"));
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
    set(&cat, "host:local", "zram", json!("auto")).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["zram"], json!("auto"));
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
}

#[test]
fn host_mounts_name_a_filesystem_under_mnt_or_home() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "host:local".parse().unwrap();
    // A machine without mounts says nothing about them: no drift from an
    // empty map an older applied.json never had.
    assert!(cat.get(&id).unwrap().desired.get("mounts").is_none());
    for bad in [
        json!({"/etc/x": {"source": "LABEL=a"}}),
        json!({"/mnt": {"source": "LABEL=a"}}),
        json!({"/mnt/../etc": {"source": "LABEL=a"}}),
        json!({"/mnt/a": {"source": "/dev/sdb1"}}),
        json!({"/mnt/a": {"source": "LABEL="}}),
        json!({"/mnt/a": {"source": "LABEL=a", "options": "bind"}}),
        json!({"/mnt/a": {"source": "LABEL=a", "options": "ro;rm"}}),
        json!({"/mnt/a": {"options": "ro"}}),
        json!({"/mnt/a": "LABEL=a"}),
    ] {
        assert!(set(&cat, "host:local", "mounts", bad.clone()).is_err(), "{bad}");
    }
    let warehouse = json!({"/mnt/warehouse": {"source": "LABEL=warehouse", "options": "noatime,compress=zstd:1"}});
    set(&cat, "host:local", "mounts", warehouse.clone()).unwrap();
    assert_eq!(cat.diff(Some(&id)).unwrap().len(), 1);
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["mounts"], warehouse);
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
    // A left-out `options` is written down as empty, so it is no drift.
    set(&cat, "host:local", "mounts", json!({"/home/games": {"source": "UUID=a8fa"}})).unwrap();
    assert_eq!(
        cat.get(&id).unwrap().desired["mounts"],
        json!({"/home/games": {"source": "UUID=a8fa", "options": ""}})
    );
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
    set(&cat, "host:local", "mounts", json!({})).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["mounts"], json!({}));
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
}

#[test]
fn host_lists_origins_in_order() {
    let (_d, cat) = tmp();
    let id: ObjectId = "host:local".parse().unwrap();
    assert_eq!(
        cat.get(&id).unwrap().desired["origins"],
        json!(["https://store.oath.moonlight.pm"])
    );
    for bad in [
        json!(["ftp://store.example"]),
        json!(["https://"]),
        json!(["https://store example"]),
        json!(["https://store.example/pkg/hello/x.tar"]),
        json!(["https://store.example/?x"]),
        json!(["https://store.example", "https://store.example"]),
        json!("https://store.example"),
    ] {
        assert!(set(&cat, "host:local", "origins", bad.clone()).is_err(), "{bad}");
    }
    let two = json!(["http://10.0.0.5:8080/oath", "https://store.oath.moonlight.pm"]);
    set(&cat, "host:local", "origins", two.clone()).unwrap();
    assert_eq!(cat.get(&id).unwrap().desired["origins"], two);
    set(&cat, "host:local", "origins", json!([])).unwrap();
    assert_eq!(cat.get(&id).unwrap().desired["origins"], json!([]));
}

#[test]
fn refused_apply_changes_nothing_and_is_logged() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    set(&cat, "host:local", "hostname", json!("bad")).unwrap();
    set(&cat, "svc:serial", "wants", json!(["svc:hold"])).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert!(err.to_string().contains("cycle"), "{err}");
    assert_eq!(*hooks.hostname.lock().unwrap(), "oath");
    assert_eq!(results(&cat), vec![("refused".into(), None)]);
    let snap = cat.get(&"snap:current".parse().unwrap()).unwrap();
    assert_eq!(snap.desired["generation"], 0);
}

#[test]
fn failed_apply_is_logged_and_undo_reverts_it_not_the_one_before() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    set(&cat, "host:local", "hostname", json!("good")).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    // Valid spec, fails while converging: the hello tree is not in the store.
    write_hello_store(d.path());
    set(&cat, "pkg:hello", "present", json!(true)).unwrap();
    set(&cat, "pkg:hello", "hash", json!(format!("sha256-{}", "0".repeat(64)))).unwrap();
    assert!(cat.apply(None, false, &Actor::unknown(), &hooks).is_err());
    assert_eq!(results(&cat), vec![("ok".into(), Some(1)), ("error".into(), Some(2))]);
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.hostname.lock().unwrap(), "good");
    let hello = cat.get(&"pkg:hello".parse().unwrap()).unwrap();
    assert_eq!(hello.desired["present"], false);
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.hostname.lock().unwrap(), "oath");
    assert!(cat.undo(&Actor::unknown(), &hooks).is_err(), "nothing left to undo");
    // The log keeps every apply and every undo.
    let r = results(&cat);
    assert_eq!(r.len(), 4);
    assert_eq!(r[0], ("ok".into(), Some(1)));
}

#[test]
fn undo_restores_spec_not_log_or_other_objects() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    set(&cat, "host:local", "hostname", json!("one")).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    // A pending edit on an object the undone apply did not touch survives.
    set(&cat, "svc:hold", "restart", json!("never")).unwrap();
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    let hold = cat.get(&"svc:hold".parse().unwrap()).unwrap();
    assert_eq!(hold.desired["restart"], "never");
    let host = cat.get(&"host:local".parse().unwrap()).unwrap();
    assert_eq!(host.desired["hostname"], "oath");
    assert_eq!(cat.log_lines().unwrap().len(), 2);
}

#[test]
fn pkg_undo_puts_url_and_prose_back() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let before = cat.get(&id).unwrap().desired;
    set(&cat, "pkg:hello", "description", json!("changed")).unwrap();
    set(&cat, "pkg:hello", "url", json!("https://origin.example/")).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["url"], "https://origin.example/");
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().desired, before);
    assert!(cat.diff(None).unwrap().is_empty());
}

fn source(commit: char) -> serde_json::Value {
    json!({
        "repo": "https://github.com/moonlight-pm/Sola",
        "commit": commit.to_string().repeat(40),
        "branch": "next",
        "dirty": false,
        "built_by": "home@novus",
        "built_at": "2026-10-31T12:00:00Z"
    })
}

/// R47: a package's `source` is applied like its prose: in a generation,
/// put back by undo, mirrored in actual, and with nothing to fetch, hash
/// or link when it is all that changed.
#[test]
fn pkg_source_is_recorded_without_a_converge() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    set(&cat, "pkg:hello", "present", json!(true)).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.pkg_converges.lock().unwrap(), 1);

    set(&cat, "pkg:hello", "source", source('a')).unwrap();
    let r = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.pkg_converges.lock().unwrap(), 1, "only the record changed");
    assert!(r.generation > 0);
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["source"], source('a'));
    assert_eq!(obj.actual["links"], json!(["hello"]));
    assert!(cat.diff(None).unwrap().is_empty());

    // null is none recorded.
    set(&cat, "pkg:hello", "source", json!(null)).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert!(cat.get(&id).unwrap().actual.get("source").is_none());
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().desired["source"], source('a'));

    // Not a commit, an unknown key: refused before anything is written.
    let mut bad = source('b');
    bad["commit"] = json!("0d99e340");
    assert!(set(&cat, "pkg:hello", "source", bad).is_err());
    let mut bad = source('b');
    bad["host"] = json!("novus");
    assert!(set(&cat, "pkg:hello", "source", bad).is_err());
    assert_eq!(cat.get(&id).unwrap().desired["source"], source('a'));
}

#[test]
fn a_service_that_does_not_start_is_applied_and_an_error() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    *hooks.no_start.lock().unwrap() = true;
    let broken: ObjectId = "svc:broken".parse().unwrap();
    cat.new_object(&broken, json!({"exec": ["/bin/slep", "9"]}).as_object().unwrap().clone())
        .unwrap();
    assert!(cat.apply(None, false, &Actor::unknown(), &hooks).is_err());
    // Its spec is applied: not new, no drift, and PID 1's failure shows.
    let obj = cat.get(&broken).unwrap();
    assert_eq!(obj.meta.status, "error");
    assert_eq!(obj.actual["reason"], "cannot start /bin/slep");
    assert!(cat.diff(None).unwrap().is_empty());
    // Fixing it is an ordinary set and apply.
    *hooks.no_start.lock().unwrap() = false;
    set(&cat, "svc:broken", "exec", json!(["/bin/sleep", "9"])).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    // Undo takes back the fix, then the apply that created it.
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&broken).unwrap().desired["exec"][0], "/bin/slep");
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert!(cat.get(&broken).is_err());
}

#[test]
fn new_and_rm_go_through_apply_and_undo() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let tick: ObjectId = "svc:tick".parse().unwrap();
    let spec =
        json!({"exec": ["/bin/sleep", "9"], "wants": [], "restart": "always", "enabled": true});
    assert!(cat.new_object(&"host:other".parse().unwrap(), Map::new()).is_err());
    assert!(cat.new_object(&tick, json!({"exec": []}).as_object().unwrap().clone()).is_err());
    cat.new_object(&tick, spec.as_object().unwrap().clone()).unwrap();
    assert!(cat.new_object(&tick, spec.as_object().unwrap().clone()).is_err(), "exists");
    assert_eq!(cat.get(&tick).unwrap().meta.status, "new");
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&tick).unwrap().meta.status, "in-sync");

    // Undo of the apply that created it takes it out again.
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert!(cat.get(&tick).is_err());

    // A package made absent is in-sync from the start, but it is still new
    // until an apply takes it; undo of that apply removes it.
    let later: ObjectId = "pkg:later".parse().unwrap();
    cat.new_object(&later, json!({"present": false}).as_object().unwrap().clone()).unwrap();
    assert_eq!(cat.get(&later).unwrap().meta.status, "new");
    let r = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(r.ids, vec!["pkg:later"]);
    assert_eq!(cat.get(&later).unwrap().meta.status, "in-sync");
    assert!(cat.diff(None).unwrap().is_empty());
    set(&cat, "pkg:later", "present", json!(true)).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&later).unwrap().desired, json!({"present": false}));
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert!(cat.get(&later).is_err());

    // rm of something applied waits for apply; undo brings it back.
    cat.new_object(&tick, spec.as_object().unwrap().clone()).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    cat.remove_object(&tick).unwrap();
    assert_eq!(cat.get(&tick).unwrap().meta.status, "removing");
    assert!(set(&cat, "svc:tick", "enabled", json!(false)).is_err());
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert!(cat.get(&tick).is_err());
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&tick).unwrap().desired["exec"][1], "9");
    assert_eq!(cat.get(&tick).unwrap().meta.status, "in-sync");

    // rm of something never applied is immediate; base packages refuse.
    let late: ObjectId = "svc:late".parse().unwrap();
    cat.new_object(&late, spec.as_object().unwrap().clone()).unwrap();
    cat.remove_object(&late).unwrap();
    assert!(cat.get(&late).is_err());
    assert!(cat.remove_object(&"pkg:bash".parse().unwrap()).is_err());
    assert!(cat.remove_object(&"host:local".parse().unwrap()).is_err());
}

#[test]
fn lockout_changes_need_confirm() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    set(&cat, "svc:sshd", "enabled", json!(false)).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_CONFIRM);
    set(&cat, "svc:sshd", "enabled", json!(true)).unwrap();
    set(&cat, "ssh:local", "authorized", json!([])).unwrap();
    assert!(cat.diff(None).unwrap().is_empty(), "authorized was already empty");
    set(&cat, "ssh:local", "authorized", json!(["ssh-ed25519 AAAA one"])).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    // Adding a key is safe; dropping or replacing one can lock the owner out.
    set(&cat, "ssh:local", "authorized", json!(["ssh-ed25519 AAAA one", "ssh-ed25519 BBBB two"]))
        .unwrap();
    let r = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(r.probation, None);
    set(&cat, "ssh:local", "authorized", json!(["ssh-ed25519 AAAA renamed"])).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_CONFIRM);
    set(&cat, "ssh:local", "authorized", json!([])).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_CONFIRM);
}

#[test]
fn the_lock_excludes_a_second_writer() {
    let (_d, cat) = tmp();
    let held = cat.lock().unwrap();
    let other = cat.clone();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = done.clone();
    let t = std::thread::spawn(move || {
        set(&other, "host:local", "hostname", json!("waited")).unwrap();
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!done.load(std::sync::atomic::Ordering::SeqCst), "set ran while the lock was held");
    drop(held);
    t.join().unwrap();
    assert_eq!(cat.get(&"host:local".parse().unwrap()).unwrap().desired["hostname"], "waited");
}

#[test]
fn ids_cannot_leave_the_catalog() {
    assert!("svc:../../etc".parse::<ObjectId>().is_err());
}

fn sshd_env(cat: &Catalog, v: &str) {
    set(cat, "svc:sshd", "env", json!({ "OATH_CHECK": v })).unwrap();
}

#[test]
fn lockout_apply_goes_on_probation_until_kept() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    sshd_env(&cat, "1");
    let r = cat.apply(None, true, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(r.probation, Some(oath_core::probation::DEFAULT_SECS));
    let p = oath_core::probation::read(d.path()).unwrap();
    assert_eq!((p.generation, p.ids.clone()), (r.generation, vec!["svc:sshd".to_string()]));
    assert!(cat.index_text().unwrap().contains("## Probation"));

    // Nothing else applies while it is open, and the refusal is logged.
    set(&cat, "host:local", "hostname", json!("later")).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert!(err.to_string().contains("on probation"), "{err}");
    assert_eq!(results(&cat).last().unwrap(), &("refused".to_string(), None));

    assert_eq!(cat.keep(&Actor::unknown()).unwrap(), r.generation);
    assert!(oath_core::probation::read(d.path()).is_none());
    assert!(!cat.index_text().unwrap().contains("## Probation"));
    assert!(cat.keep(&Actor::unknown()).is_err(), "nothing left to keep");
    let ok = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(ok.probation, None);

    // A keep is not an apply: undo takes the hostname, then sshd.
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(*hooks.hostname.lock().unwrap(), "oath");
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    let sshd = cat.get(&"svc:sshd".parse().unwrap()).unwrap();
    assert!(sshd.desired.get("env").is_none_or(|e| e.get("OATH_CHECK").is_none()));
}

#[test]
fn undo_takes_a_probation_back_at_once() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    set(&cat, "net:net0", "ipv4", json!("10.0.0.3/24")).unwrap();
    cat.apply(None, true, &Actor::unknown(), &hooks).unwrap();
    assert!(oath_core::probation::read(d.path()).is_some());
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert!(oath_core::probation::read(d.path()).is_none());
    assert_eq!(cat.get(&"net:net0".parse().unwrap()).unwrap().desired["ipv4"], "dhcp");
}

#[test]
fn an_expired_probation_is_undone_and_cannot_be_kept() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let actor = Actor::probation();
    assert!(cat.apply_with(None, true, 5, &Actor::unknown(), &hooks).is_err(), "under 10 s");
    sshd_env(&cat, "2");
    let r = cat.apply_with(None, true, 30, &Actor::unknown(), &hooks).unwrap();
    assert!(cat.undo_expired(&actor, &hooks).unwrap().is_none(), "still running");

    let mut p = oath_core::probation::read(d.path()).unwrap();
    p.applied_uptime -= 31.0;
    oath_core::write_json(&d.path().join(oath_core::probation::PROBATION_FILE), &p).unwrap();
    assert!(cat.keep(&Actor::unknown()).unwrap_err().to_string().contains("ran out"));
    let undone = cat.undo_expired(&actor, &hooks).unwrap().unwrap();
    assert_eq!(undone.ids, vec![format!("undo:{}", r.generation)]);
    assert!(oath_core::probation::read(d.path()).is_none());
    assert!(cat.undo_expired(&actor, &hooks).unwrap().is_none(), "only once");
    let last = cat.log_lines().unwrap().pop().unwrap();
    assert_eq!(last["actor"]["tty"], "probation");
}

#[test]
fn a_reboot_ends_a_probation() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    sshd_env(&cat, "3");
    cat.apply(None, true, &Actor::unknown(), &hooks).unwrap();
    let mut p = oath_core::probation::read(d.path()).unwrap();
    p.boot_id = "an-earlier-boot".into();
    oath_core::write_json(&d.path().join(oath_core::probation::PROBATION_FILE), &p).unwrap();
    let actor = Actor::probation();
    assert!(cat.undo_expired(&actor, &hooks).unwrap().is_some());
}

#[test]
fn a_damaged_store_tree_is_not_linked_and_verify_says_so() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    let hash = promote_slot(d.path(), "hello", None).unwrap();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    set(&cat, "pkg:hello", "present", json!(true)).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["verified"]["ok"], true);
    let r = cat.verify(None).unwrap();
    assert!(r.iter().any(|v| v.id == id && v.verified.ok), "{r:?}");

    // Something writes into the stored tree behind the catalog's back.
    let file = d.path().join("store/pkg/hello").join(&hash).join("bin/hello");
    let mut perm = std::fs::metadata(&file).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    std::fs::set_permissions(&file, perm).unwrap();
    std::fs::write(&file, "tampered\n").unwrap();

    let r = cat.verify(Some(vec![id.clone()])).unwrap();
    assert!(!r[0].verified.ok && r[0].verified.got != hash, "{r:?}");
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.meta.status, "error");
    assert_eq!(obj.actual["verified"]["ok"], false);
    assert!(cat.index_text().unwrap().contains("## Store damage"));

    // Apply refuses to link it again.
    set(&cat, "pkg:hello", "present", json!(false)).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    set(&cat, "pkg:hello", "present", json!(true)).unwrap();
    let err = cat.apply(None, false, &Actor::unknown(), &hooks).unwrap_err();
    assert!(err.to_string().contains("store is damaged"), "{err}");
}

/// A VM, 2026-11-10: with /oath/store/pkg/less/<hash> deleted, /bin/less
/// dangled while verify found nothing and apply had nothing to do.
#[test]
fn a_tree_gone_from_the_store_is_damage_and_apply_fetches_it_again() {
    let (d, cat) = tmp();
    let hooks = MemHooks { fetches: true, ..MemHooks::new(d.path().to_path_buf()) };
    let stage = d.path().join("stage-hello");
    std::fs::create_dir_all(stage.join("bin")).unwrap();
    std::fs::write(stage.join("bin/hello"), "hello\n").unwrap();
    let pin = hash_tree(&stage).unwrap();
    let tar = d.path().join("hello.tar");
    let st = std::process::Command::new("tar")
        .args(["-C", stage.to_str().unwrap(), "-cf", tar.to_str().unwrap(), "."])
        .status()
        .unwrap();
    assert!(st.success());
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let url = format!("file://{}", tar.display());
    let doc = json!({ "present": true, "hash": pin, "url": url });
    cat.set_fields(&id, doc.as_object().unwrap().clone()).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    assert!(cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.ok);

    std::fs::remove_dir_all(d.path().join("store/pkg/hello").join(&pin)).unwrap();
    // Still so after a boot, which observes the package absent.
    for boot in [false, true] {
        if boot {
            let lock = cat.lock().unwrap();
            cat.observe(&lock, &d.path().join("bin")).unwrap();
        }
        let r = cat.verify(Some(vec![id.clone()])).unwrap();
        assert_eq!(r.len(), 1, "boot {boot}");
        assert!(!r[0].verified.ok && r[0].verified.got == "missing", "{r:?}");
        assert_eq!(r[0].hash, pin);
        assert_eq!(cat.get(&id).unwrap().meta.status, "error", "boot {boot}");
        let drift = cat.diff(Some(&id)).unwrap();
        assert_eq!(drift[0].fields, [("tree".to_string(), json!(pin), json!("missing"))]);
    }
    assert!(cat.verify(None).unwrap().iter().any(|v| v.id == id && !v.verified.ok));

    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    assert!(d.path().join("store/pkg/hello").join(&pin).join("bin/hello").is_file());
    assert_eq!(std::fs::read_to_string(d.path().join("bin/hello")).unwrap(), "hello\n");
    assert!(cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.ok);
    assert_eq!(cat.get(&id).unwrap().meta.status, "in-sync");
    assert!(cat.diff(Some(&id)).unwrap().is_empty());

    // A tree verify found changed is fetched again the same way.
    let file = d.path().join("store/pkg/hello").join(&pin).join("bin/hello");
    std::fs::write(&file, "tampered\n").unwrap();
    let got = cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.got.clone();
    assert!(is_realization_id(&got) && got != pin, "{got}");
    let drift = cat.diff(Some(&id)).unwrap();
    assert_eq!(drift[0].fields, [("tree".to_string(), json!(pin), json!(got))]);
    // A verify that began before the fetch does not write over its check.
    let stale = cat.hash_trees(Some(vec![id.clone()])).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    cat.record_verified(&stale).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\n");
    assert_eq!(cat.get(&id).unwrap().meta.status, "in-sync");
}

#[test]
fn new_fills_in_what_the_type_defaults() {
    let (_d, cat) = tmp();
    let short: ObjectId = "svc:short".parse().unwrap();
    cat.new_object(&short, json!({"exec": ["/bin/sleep", "9"]}).as_object().unwrap().clone())
        .unwrap();
    assert_eq!(
        cat.get(&short).unwrap().desired,
        json!({"exec": ["/bin/sleep", "9"], "wants": [], "restart": "always", "enabled": true})
    );
    let tool: ObjectId = "pkg:tool".parse().unwrap();
    cat.new_object(&tool, Map::new()).unwrap();
    assert_eq!(cat.get(&tool).unwrap().desired, json!({"present": true}));
    // The schema is the type's: every field it lists is one set accepts.
    let schema: serde_json::Value = serde_json::from_str(&cat.schema_json("svc").unwrap()).unwrap();
    for k in schema["properties"].as_object().unwrap().keys() {
        assert!(
            [
                "exec",
                "wants",
                "restart",
                "enabled",
                "user",
                "env",
                "bind_low_ports",
                "keep_children",
                "rtprio",
                "seat",
                "schedule"
            ]
            .contains(&k.as_str()),
            "{k}"
        );
    }
    assert!(set(&cat, "svc:short", "keep_children", json!(true)).is_ok());
    assert!(set(&cat, "svc:short", "rtprio", json!(95)).is_ok());
    for bad in [json!(0), json!(100), json!(-1), json!("95")] {
        assert!(set(&cat, "svc:short", "rtprio", bad.clone()).is_err(), "{bad}");
    }
    assert!(set(&cat, "svc:short", "seat", json!("console")).is_ok());
    assert!(set(&cat, "svc:short", "seat", json!("tty2")).is_err());
    assert!(set(&cat, "svc:short", "nonsense", json!(true)).is_err());
}

#[test]
fn discovered_devices_come_and_go() {
    let (_d, cat) = tmp();
    let disk = oath_core::DevActual {
        present: true,
        class: "block".into(),
        node: "/dev/vda".into(),
        ..Default::default()
    };
    let nic = oath_core::DevActual { present: true, class: "net".into(), ..Default::default() };
    let found = vec![("disk-pci-0000.00.04.0".to_string(), disk), ("net0".to_string(), nic)];
    let ch = cat.write_devices(&cat.lock().unwrap(), &found).unwrap();
    assert_eq!(ch, vec!["+dev:disk-pci-0000.00.04.0", "+dev:net0"]);
    let disk = cat.get(&"dev:disk-pci-0000.00.04.0".parse().unwrap()).unwrap();
    assert_eq!(disk.actual["node"], "/dev/vda");
    assert_eq!(disk.meta.status, "in-sync");
    assert!(cat.diff(None).unwrap().is_empty());
    assert!(cat.index_text().unwrap().contains("`dev`"));
    // Same hardware: nothing changes. The disk is pulled: its object goes.
    assert!(cat.write_devices(&cat.lock().unwrap(), &found).unwrap().is_empty());
    let ch = cat.write_devices(&cat.lock().unwrap(), &found[1..]).unwrap();
    assert_eq!(ch, vec!["-dev:disk-pci-0000.00.04.0"]);
    // try_lock does not wait for a holder.
    let held = cat.lock().unwrap();
    assert!(cat.try_lock().unwrap().is_none());
    drop(held);
    assert!(cat.try_lock().unwrap().is_some());
}

#[test]
fn drift_and_undo_read_only_the_spec() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let host: ObjectId = "host:local".parse().unwrap();
    let dir = d.path().join("objects/host/local");
    set(&cat, "host:local", "hostname", json!("one")).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    let applied: serde_json::Value = oath_core::read_json(&dir.join("applied.json")).unwrap();
    assert_eq!(applied["hostname"], "one");
    // Whatever the observation says, drift is desired against applied.
    let mut actual = cat.get(&host).unwrap().actual;
    actual["hostname"] = json!("observed-elsewhere");
    oath_core::write_json(&dir.join("actual.json"), &actual).unwrap();
    assert!(cat.diff(None).unwrap().is_empty());
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    let applied: serde_json::Value = oath_core::read_json(&dir.join("applied.json")).unwrap();
    assert_eq!(applied["hostname"], "oath");
    assert_eq!(*hooks.hostname.lock().unwrap(), "oath");

    // A catalog from before applied.json: actual held the applied spec.
    std::fs::remove_file(dir.join("applied.json")).unwrap();
    oath_core::write_json(&dir.join("actual.json"), &cat.get(&host).unwrap().desired).unwrap();
    assert!(cat.diff(None).unwrap().is_empty());
    set(&cat, "host:local", "hostname", json!("two")).unwrap();
    assert_eq!(cat.diff(None).unwrap()[0].fields[0].0, "hostname");
}

#[test]
fn status_lives_outside_the_object_directories() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    set(&cat, "host:local", "hostname", json!("seen")).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    let host: ObjectId = "host:local".parse().unwrap();
    assert!(oath_core::status_path(d.path(), &host).is_file());
    assert_eq!(cat.get(&host).unwrap().actual["hostname"], "seen");
    for e in walk(&d.path().join("objects")) {
        assert!(!e.ends_with("actual.json"), "status in the spec tree: {}", e.display());
    }
    // A generation record is spec.
    let rec = cat.get(&"snap:1".parse().unwrap()).unwrap();
    assert_eq!(rec.desired["parent"], 0);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        if e.path().is_dir() {
            out.extend(walk(&e.path()));
        } else {
            out.push(e.path());
        }
    }
    out
}

#[test]
fn migrate_brings_an_old_catalog_to_the_split() {
    let (d, cat) = seeded();
    let obj = |kind: &str, name: &str| d.path().join("objects").join(kind).join(name);
    // How a catalog looked before R14: actual held the applied spec, a
    // fixed package said removable false, a record lived in actual.
    std::fs::remove_file(obj("host", "local").join("applied.json")).unwrap();
    oath_core::write_json(
        &obj("host", "local").join("actual.json"),
        &json!({"hostname": "old", "power": "run", "env": {}, "timezone": ""}),
    )
    .unwrap();
    let mut meta: serde_json::Value =
        oath_core::read_json(&obj("pkg", "bash").join("meta.json")).unwrap();
    meta.as_object_mut().unwrap().remove("fixed");
    oath_core::write_json(&obj("pkg", "bash").join("meta.json"), &meta).unwrap();
    oath_core::write_json(
        &obj("pkg", "bash").join("actual.json"),
        &json!({"present": true, "removable": false, "links": []}),
    )
    .unwrap();
    std::fs::create_dir_all(obj("snap", "7")).unwrap();
    oath_core::write_json(&obj("snap", "7").join("desired.json"), &json!({})).unwrap();
    oath_core::write_json(&obj("snap", "7").join("meta.json"), &meta_of("snap", "7")).unwrap();
    oath_core::write_json(
        &obj("snap", "7").join("actual.json"),
        &json!({"generation": 7, "parent": 6, "time": "2026-10-01T00:00:00Z", "reason": "apply x"}),
    )
    .unwrap();
    oath_core::write_json(&obj("svc", "serial").join("last.json"), &json!({"generation": 7}))
        .unwrap();

    let n = cat.migrate(&cat.lock().unwrap()).unwrap();
    assert_eq!(n, 4);
    let applied = cat.applied(&"host:local".parse().unwrap()).unwrap().unwrap();
    assert_eq!(applied["hostname"], "old");
    assert!(cat.get(&"pkg:bash".parse().unwrap()).unwrap().meta.fixed);
    assert_eq!(cat.get(&"snap:7".parse().unwrap()).unwrap().desired["parent"], 6);
    assert!(d.path().join("log/svc/serial.last.json").is_file());
    for e in walk(&d.path().join("objects")) {
        assert!(!e.ends_with("actual.json") && !e.ends_with("last.json"), "{}", e.display());
    }
    // The applied spec is what the old actual said, so host drifts to it.
    assert_eq!(cat.diff(None).unwrap().len(), 1);
    assert_eq!(cat.migrate(&cat.lock().unwrap()).unwrap(), 0, "once");
}

fn meta_of(kind: &str, name: &str) -> serde_json::Value {
    json!({"id": format!("{kind}:{name}"), "kind": kind, "name": name, "safety": "mutate", "status": "in-sync"})
}

#[test]
fn observe_rebuilds_package_status_from_the_store() {
    let (d, cat) = tmp();
    write_hello_store(d.path());
    let hash = promote_slot(d.path(), "hello", None).unwrap();
    let hooks = MemHooks::new(d.path().to_path_buf());
    set(&cat, "pkg:hello", "present", json!(true)).unwrap();
    cat.apply(None, false, &Actor::unknown(), &hooks).unwrap();
    // A boot: the status tmpfs is empty.
    std::fs::remove_dir_all(d.path().join("status")).unwrap();
    let hello: ObjectId = "pkg:hello".parse().unwrap();
    assert!(cat.get(&hello).unwrap().actual.is_null());
    cat.observe(&cat.lock().unwrap(), &d.path().join("bin")).unwrap();
    let a = cat.get(&hello).unwrap().actual;
    assert_eq!((a["present"].clone(), a["hash"].clone()), (json!(true), json!(hash)));
    assert_eq!(a["links"], json!(["hello"]));
    assert_eq!(a["removable"], true);
    assert_eq!(a["description"], "Canary. /bin/hello prints hello.");
    let bash = cat.get(&"pkg:bash".parse().unwrap()).unwrap().actual;
    assert_eq!((bash["present"].clone(), bash["removable"].clone()), (json!(false), json!(false)));
    let cur = cat.get(&"snap:current".parse().unwrap()).unwrap().actual;
    assert_eq!(cur["generation"], 1);
}

#[test]
fn a_package_links_its_libraries_into_lib() {
    // R17: /lib is the loader's link farm, made and removed with /bin.
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let pack = |name: &str, lib: &str| {
        let stage = root.join(format!("stage-{name}"));
        std::fs::create_dir_all(stage.join("bin")).unwrap();
        std::fs::create_dir_all(stage.join("lib/pkgconfig")).unwrap();
        std::fs::create_dir_all(stage.join("lib/oath")).unwrap();
        std::fs::write(stage.join("bin").join(name), name).unwrap();
        std::fs::write(stage.join("lib").join(lib), name).unwrap();
        std::fs::write(stage.join("lib/pkgconfig").join(format!("{name}.pc")), "").unwrap();
        let h = hash_tree(&stage).unwrap();
        oath_core::put_tree(&root.join("store/pkg").join(name), &h, &stage).unwrap();
        h
    };
    let z = pack("zz", "libz.so.1");
    converge_pkg(root, &root.join("bin"), "zz", true, &z).unwrap();
    let link = root.join("lib/libz.so.1");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        root.join("store/pkg/zz").join(&z).join("lib/libz.so.1")
    );
    assert_eq!(std::fs::read_to_string(&link).unwrap(), "zz");
    assert!(!root.join("lib/pkgconfig").exists() && !root.join("lib/oath").exists());
    // Another package cannot take the name.
    let y = pack("yy", "libz.so.1");
    let e = converge_pkg(root, &root.join("bin"), "yy", true, &y).unwrap_err();
    assert!(e.to_string().contains("/lib/libz.so.1 exists and is not pkg:yy"), "{e}");
    converge_pkg(root, &root.join("bin"), "zz", false, &z).unwrap();
    assert!(link.symlink_metadata().is_err() && !root.join("bin/zz").exists());
}

/// A tree for `cell:<name>` in the store; its hash.
fn cell_tree(root: &std::path::Path, name: &str) -> String {
    let src = root.join(format!("src-{name}"));
    std::fs::create_dir_all(src.join("bin")).unwrap();
    std::fs::write(src.join("bin").join(name), "#!/bin/sh\n").unwrap();
    oath_core::cell::store(root, name, &src).unwrap()
}

fn cell_fields(doc: serde_json::Value) -> Map<String, serde_json::Value> {
    doc.as_object().unwrap().clone()
}

/// `cell:hamlet`, applied: its id, hash and hooks.
fn applied_cell(
    d: &tempfile::TempDir,
    cat: &Catalog,
    needs: serde_json::Value,
) -> (ObjectId, String, MemHooks) {
    let hooks = MemHooks::new(d.path().to_path_buf());
    let hash = cell_tree(d.path(), "hamlet");
    let id: ObjectId = "cell:hamlet".parse().unwrap();
    cat.new_object(&id, cell_fields(json!({ "hash": hash, "needs": needs }))).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    (id, hash, hooks)
}

#[test]
fn a_cell_is_stored_apart_and_links_nothing() {
    let (d, cat) = seeded();
    let (id, hash, hooks) = applied_cell(&d, &cat, json!([]));
    let got = cat.get(&id).unwrap();
    assert_eq!(got.actual["present"], json!(true));
    assert_eq!(got.actual["hash"], json!(hash));
    assert_eq!(got.actual["verified"]["ok"], json!(true));
    assert_eq!(got.meta.status, "in-sync");
    let live = std::fs::read_link(d.path().join("store/cell/hamlet/live")).unwrap();
    assert_eq!(live, std::path::Path::new(&hash));
    assert!(std::fs::symlink_metadata(d.path().join("bin/hamlet")).is_err(), "linked into /bin");
    assert!(!d.path().join("store/pkg/hamlet").exists());
    assert_eq!(*hooks.pkg_converges.lock().unwrap(), 0, "a cell took a package's path");
}

#[test]
fn a_cell_comes_from_the_store_and_has_a_pin() {
    let (d, cat) = seeded();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let id: ObjectId = "cell:hamlet".parse().unwrap();
    assert!(cat.new_object(&id, cell_fields(json!({}))).is_err(), "present with no pin");
    let absent = format!("sha256-{}", "a".repeat(64));
    cat.new_object(&id, cell_fields(json!({ "hash": absent }))).unwrap();
    let err = cat.apply(Some(vec![id]), false, &Actor::unknown(), &hooks).unwrap_err();
    match err {
        Error::Hint { message, hint } => {
            assert!(message.contains("not in the store"), "{message}");
            assert!(hint.contains("oath store cell:hamlet"), "{hint}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_cell_needs_packages_by_name() {
    let (d, cat) = seeded();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let hash = cell_tree(d.path(), "hamlet");
    let id: ObjectId = "cell:hamlet".parse().unwrap();
    for bad in ["cell:other", "libfoo", "svc:sshd"] {
        let doc = json!({ "hash": hash, "needs": [bad] });
        assert!(cat.new_object(&id, cell_fields(doc)).is_err(), "{bad}");
    }
    cat.new_object(&id, cell_fields(json!({ "hash": hash, "needs": ["pkg:nope"] }))).unwrap();
    let err = cat.apply(Some(vec![id]), false, &Actor::unknown(), &hooks).unwrap_err();
    assert!(err.to_string().contains("needs pkg:nope"), "{err}");
}

#[test]
fn a_package_a_cell_needs_can_move_but_not_go() {
    let (d, cat) = tmp_with_needs();
    let (_, _, hooks) = applied_cell(&d, &cat, json!(["pkg:libfoo"]));
    let app: ObjectId = "pkg:app".parse().unwrap();
    let lib: ObjectId = "pkg:libfoo".parse().unwrap();

    // Another hash on the package refuses nothing about the cell.
    let other = format!("sha256-{}", "b".repeat(64));
    let need = json!([{ "id": "pkg:libfoo", "hash": other }]);
    cat.set_fields(&app, cell_fields(json!({ "needs": need, "hash": other }))).unwrap();
    cat.set_fields(&lib, cell_fields(json!({ "hash": other }))).unwrap();
    cat.apply(Some(vec![lib.clone(), app.clone()]), false, &Actor::unknown(), &hooks).unwrap();

    cat.set_fields(&app, cell_fields(json!({ "present": false }))).unwrap();
    cat.apply(Some(vec![app]), false, &Actor::unknown(), &hooks).unwrap();
    cat.set_fields(&lib, cell_fields(json!({ "present": false }))).unwrap();
    let err = cat.apply(Some(vec![lib]), false, &Actor::unknown(), &hooks).unwrap_err();
    assert!(err.to_string().contains("cell:hamlet needs pkg:libfoo"), "{err}");
}

#[test]
fn removing_a_cell_ends_it_and_undo_brings_it_back() {
    let (d, cat) = seeded();
    let (id, hash, hooks) = applied_cell(&d, &cat, json!([]));
    let live = d.path().join("store/cell/hamlet/live");
    cat.remove_object(&id).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    assert!(cat.get(&id).is_err());
    assert!(std::fs::symlink_metadata(&live).is_err());
    assert!(d.path().join("store/cell/hamlet").join(&hash).is_dir(), "the tree stays for reap");
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert_eq!(cat.get(&id).unwrap().actual["present"], json!(true));
    assert_eq!(std::fs::read_link(&live).unwrap(), std::path::Path::new(&hash));
}

#[test]
fn a_cell_is_observed_again_after_a_boot() {
    let (d, cat) = seeded();
    let (id, hash, _hooks) = applied_cell(&d, &cat, json!(["pkg:bash"]));
    std::fs::remove_file(oath_core::status_path(d.path(), &id)).unwrap();
    assert!(cat.get(&id).unwrap().actual.is_null());
    let lock = cat.lock().unwrap();
    cat.observe(&lock, &d.path().join("bin")).unwrap();
    drop(lock);
    let actual = cat.get(&id).unwrap().actual;
    assert_eq!(actual["present"], json!(true));
    assert_eq!(actual["hash"], json!(hash));
    assert_eq!(actual["needs"], json!(["pkg:bash"]));
}

#[test]
fn a_damaged_cell_is_found() {
    let (d, cat) = seeded();
    let (id, hash, _hooks) = applied_cell(&d, &cat, json!([]));
    std::fs::write(d.path().join("store/cell/hamlet").join(&hash).join("bin/hamlet"), "x").unwrap();
    let found = cat.verify(None).unwrap();
    assert!(found.iter().any(|v| v.id == id && !v.verified.ok));
    assert_eq!(cat.get(&id).unwrap().meta.status, "error");
    assert!(cat.index_text().unwrap().contains("`cell:hamlet` hashes to"));
    // `oath store` of the right tree puts it back, as the refusal says.
    let src = d.path().join("src-hamlet");
    assert_eq!(oath_core::cell::store(d.path(), "hamlet", &src).unwrap(), hash);
    assert!(cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.ok);
    assert_eq!(cat.get(&id).unwrap().meta.status, "in-sync");
}

/// A VM, 2026-11-10: an apply refused for a cell's hash (exit 4) took a
/// generation first, and undo then took back that generation.
#[test]
fn a_cell_that_does_not_hash_to_its_pin_is_refused_before_a_generation() {
    let (d, cat) = seeded();
    let (id, hash, hooks) = applied_cell(&d, &cat, json!([]));
    let cur: ObjectId = "snap:current".parse().unwrap();
    let before = cat.get(&cur).unwrap().desired["generation"].clone();
    std::fs::write(d.path().join("store/cell/hamlet").join(&hash).join("bin/hamlet"), "x").unwrap();
    cat.set_fields(&id, cell_fields(json!({ "description": "To be." }))).unwrap();
    let err = cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_SECURITY, "{err}");
    assert_eq!(results(&cat).last().unwrap(), &("refused".to_string(), None));
    assert_eq!(cat.get(&cur).unwrap().desired["generation"], before);
    assert_eq!(std::fs::read_dir(hooks.snaps.path()).unwrap().count(), 1, "a snapshot was taken");
    assert!(cat.applied(&id).unwrap().unwrap().get("description").is_none());
    // Undo takes back the apply that made the cell.
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert!(cat.get(&id).is_err());
}

/// A VM, 2026-11-10: after verify found cell:<name> damaged, `oath diff`
/// and `oath apply cell:<name>` both said in-sync.
#[test]
fn a_damaged_cell_drifts_and_apply_refuses_it_until_it_is_stored_again() {
    let (d, cat) = seeded();
    let (id, hash, hooks) = applied_cell(&d, &cat, json!([]));
    let file = d.path().join("store/cell/hamlet").join(&hash).join("bin/hamlet");
    std::fs::write(&file, "x").unwrap();
    let got = cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.got.clone();
    assert!(is_realization_id(&got) && got != hash, "{got}");
    let drift = cat.diff(Some(&id)).unwrap();
    assert_eq!(drift[0].fields, [("tree".to_string(), json!(hash), json!(got))]);
    let logged = results(&cat).len();
    let err = cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_SECURITY, "{err}");
    let hint = err.hint_str().unwrap();
    assert!(hint.contains("sudo oath store cell:hamlet <dir|file.tar>"), "{hint}");
    assert_eq!(results(&cat)[logged..], [("refused".to_string(), None)]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "x");
    assert_eq!(cat.get(&id).unwrap().meta.status, "error");

    // The same files, stored again, replace the damaged tree; apply links it.
    oath_core::cell::store(d.path(), "hamlet", &d.path().join("src-hamlet")).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["verified"]["ok"], json!(true));
    assert_eq!(obj.meta.status, "in-sync");
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
}

/// A cell whose tree is gone from the store drifts in `tree`, and apply
/// refuses it, before verify and after a boot that observes it not linked.
#[test]
fn a_cell_whose_tree_is_gone_drifts_and_apply_refuses_it() {
    let (d, cat) = seeded();
    let (id, hash, hooks) = applied_cell(&d, &cat, json!([]));
    std::fs::remove_dir_all(d.path().join("store/cell/hamlet").join(&hash)).unwrap();
    for boot in [false, true] {
        if boot {
            let lock = cat.lock().unwrap();
            cat.observe(&lock, &d.path().join("bin")).unwrap();
            drop(lock);
            assert_eq!(cat.get(&id).unwrap().actual["present"], json!(false));
            assert_eq!(cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.got, "missing");
            assert_eq!(cat.get(&id).unwrap().meta.status, "error");
        }
        let drift = cat.diff(Some(&id)).unwrap();
        assert_eq!(drift[0].fields, [("tree".to_string(), json!(hash), json!("missing"))]);
        let err = cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap_err();
        assert!(err.to_string().contains("is not in the store"), "boot {boot}: {err}");
        let hint = err.hint_str().unwrap();
        assert!(hint.contains("sudo oath store cell:hamlet <dir|file.tar>"), "{hint}");
        assert_eq!(results(&cat).last().unwrap(), &("refused".to_string(), None));
    }
}

/// A VM, 2026-11-10: a cell whose tree was gone at boot, stored again and
/// verified, was in-sync while `cell run` refused it as not installed.
#[test]
fn a_cell_not_linked_after_a_boot_is_not_in_sync() {
    let (d, cat) = seeded();
    let (id, hash, hooks) = applied_cell(&d, &cat, json!([]));
    std::fs::remove_dir_all(d.path().join("store/cell/hamlet").join(&hash)).unwrap();
    let lock = cat.lock().unwrap();
    cat.observe(&lock, &d.path().join("bin")).unwrap();
    drop(lock);
    oath_core::cell::store(d.path(), "hamlet", &d.path().join("src-hamlet")).unwrap();
    assert!(cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.ok);
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["present"], json!(false));
    assert_eq!(obj.meta.status, "drift");
    let drift = cat.diff(Some(&id)).unwrap();
    assert_eq!(drift[0].fields, [("tree".to_string(), json!(hash), serde_json::Value::Null)]);
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["present"], json!(true));
    assert_eq!(obj.actual["hash"], json!(hash));
    assert_eq!(obj.meta.status, "in-sync");
}

/// A VM, 2026-11-11: `sudo oath store cell:<name>` put back the tree verify
/// found damaged ("replaced it"), but the cell kept `verified.ok: false`, so
/// it stayed `error`, drifted in `tree` and was in INDEX's store damage
/// until `oath verify` or an apply ran.
#[test]
fn storing_a_cells_tree_again_records_the_check() {
    let (d, cat) = seeded();
    let (id, hash, hooks) = applied_cell(&d, &cat, json!([]));
    let tree = d.path().join("store/cell/hamlet").join(&hash);
    let src = d.path().join("src-hamlet");
    let desired = cat.get(&id).unwrap().desired;
    for case in ["damaged", "gone", "gone at boot"] {
        if case == "damaged" {
            std::fs::write(tree.join("bin/hamlet"), "x").unwrap();
        } else {
            std::fs::remove_dir_all(&tree).unwrap();
        }
        if case == "gone at boot" {
            let lock = cat.lock().unwrap();
            cat.observe(&lock, &d.path().join("bin")).unwrap();
            drop(lock);
        }
        assert!(!cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.ok, "{case}");
        assert_eq!(cat.get(&id).unwrap().meta.status, "error", "{case}");
        assert!(cat.index_text().unwrap().contains("## Store damage"), "{case}");

        assert_eq!(oath_core::cell::store(d.path(), "hamlet", &src).unwrap(), hash);
        let obj = cat.get(&id).unwrap();
        assert_eq!(obj.actual["verified"]["ok"], json!(true), "{case}");
        assert_eq!(obj.desired, desired, "{case}: the store changed the spec");
        assert!(!cat.index_text().unwrap().contains("## Store damage"), "{case}");
        if case == "gone at boot" {
            // Not linked since the boot: drift, not error, until apply links it.
            assert_eq!(obj.meta.status, "drift");
            let drift = cat.diff(Some(&id)).unwrap();
            assert_eq!(
                drift[0].fields,
                [("tree".to_string(), json!(hash), serde_json::Value::Null)]
            );
            cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
        }
        assert_eq!(cat.get(&id).unwrap().meta.status, "in-sync", "{case}");
        assert!(cat.diff(Some(&id)).unwrap().is_empty(), "{case}");
    }
}

/// `oath store pkg:<name>` of the same files records the check as a cell's
/// store does.
#[test]
fn storing_a_packages_tree_again_records_the_check() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let pin = store_files(d.path(), "hello", &["bin/hello"]);
    let id: ObjectId = "pkg:hello".parse().unwrap();
    cat.set_fields(&id, cell_fields(json!({ "present": true, "hash": pin }))).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    std::fs::write(d.path().join("store/pkg/hello").join(&pin).join("bin/hello"), "x").unwrap();
    assert!(!cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.ok);
    assert_eq!(cat.get(&id).unwrap().meta.status, "error");

    let src = d.path().join("src-hello");
    assert_eq!(oath_core::store_pkg(d.path(), "hello", &src).unwrap(), pin);
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["verified"]["ok"], json!(true));
    assert_eq!(obj.meta.status, "in-sync");
    assert!(cat.diff(Some(&id)).unwrap().is_empty());
    assert!(!cat.index_text().unwrap().contains("## Store damage"));
}

/// A VM, 2026-11-12 (`store-damage-is-caught`): the boot's verify hashed
/// pkg:dosfstools before the case damaged it, finished after the case's own
/// verify had found the damage, and wrote `ok` over it.
#[test]
fn a_verify_that_began_first_and_finished_last_leaves_the_newer_finding() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let pin = store_files(d.path(), "hello", &["bin/hello"]);
    let other_pin = store_files(d.path(), "other", &["bin/other"]);
    let id: ObjectId = "pkg:hello".parse().unwrap();
    let other: ObjectId = "pkg:other".parse().unwrap();
    cat.set_fields(&id, cell_fields(json!({ "present": true, "hash": pin }))).unwrap();
    cat.new_object(&other, cell_fields(json!({ "present": true, "hash": other_pin }))).unwrap();
    let both = vec![id.clone(), other.clone()];
    cat.apply(Some(both.clone()), false, &Actor::unknown(), &hooks).unwrap();

    // The boot's verify hashes both trees intact; then one is damaged, and
    // an owner's verify of it finds that and finishes first.
    let boot = cat.hash_trees(Some(both)).unwrap();
    assert!(boot.len() == 2 && boot.iter().all(|v| v.verified.ok), "{boot:?}");
    std::fs::write(d.path().join("store/pkg/hello").join(&pin).join("bin/hello"), "x").unwrap();
    assert!(!cat.verify(Some(vec![id.clone()])).unwrap()[0].verified.ok);
    cat.record_verified(&boot).unwrap();
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["verified"]["ok"], json!(false));
    assert_eq!(obj.meta.status, "error");
    assert!(cat.index_text().unwrap().contains("## Store damage"));
    // Each tree is its own: the other one takes the boot's check.
    let mine = boot.iter().find(|v| v.id == other).unwrap();
    assert_eq!(cat.get(&other).unwrap().actual["verified"]["began"], json!(mine.verified.began));

    // A verify that began before `oath store` put the tree back leaves the
    // store's check.
    let stale = cat.hash_trees(Some(vec![id.clone()])).unwrap();
    assert!(!stale[0].verified.ok);
    assert_eq!(oath_core::store_pkg(d.path(), "hello", &d.path().join("src-hello")).unwrap(), pin);
    cat.record_verified(&stale).unwrap();
    let obj = cat.get(&id).unwrap();
    assert_eq!(obj.actual["verified"]["ok"], json!(true));
    assert_eq!(obj.meta.status, "in-sync");
    assert!(!cat.index_text().unwrap().contains("## Store damage"));
}

/// A verify that began before an apply made a package absent wrote its
/// finding into the absent package's actual, which still held the hash.
#[test]
fn a_verify_across_an_apply_that_makes_a_package_absent_writes_nothing() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let pin = store_files(d.path(), "hello", &["bin/hello"]);
    let id: ObjectId = "pkg:hello".parse().unwrap();
    cat.set_fields(&id, cell_fields(json!({ "present": true, "hash": pin }))).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();

    std::fs::write(d.path().join("store/pkg/hello").join(&pin).join("bin/hello"), "x").unwrap();
    let stale = cat.hash_trees(Some(vec![id.clone()])).unwrap();
    assert!(!stale[0].verified.ok);
    set(&cat, "pkg:hello", "present", json!(false)).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    cat.record_verified(&stale).unwrap();
    let obj = cat.get(&id).unwrap();
    assert!(obj.actual.get("verified").is_none(), "{}", obj.actual);
    assert_ne!(obj.meta.status, "error");
    assert!(!cat.index_text().unwrap().contains("## Store damage"));
}

/// A VM, 2026-11-11: `sudo oath undo` with a cell's tree damaged put the
/// cell's spec back, then failed at its hash, with snap:current where it
/// was and no `undo:N` logged.
#[test]
fn undo_refuses_a_cell_whose_tree_is_damaged_or_gone_and_changes_nothing() {
    let (d, cat) = seeded();
    let (id, hash, hooks) = applied_cell(&d, &cat, json!([]));
    cat.set_fields(&id, cell_fields(json!({ "description": "To be." }))).unwrap();
    cat.apply(Some(vec![id.clone()]), false, &Actor::unknown(), &hooks).unwrap();
    let cur: ObjectId = "snap:current".parse().unwrap();
    let generation = cat.get(&cur).unwrap().desired["generation"].clone();
    let tree = d.path().join("store/cell/hamlet").join(&hash);
    for gone in [false, true] {
        if gone {
            std::fs::remove_dir_all(&tree).unwrap();
        } else {
            std::fs::write(tree.join("bin/hamlet"), "x").unwrap();
        }
        let logged = results(&cat).len();
        let err = cat.undo(&Actor::unknown(), &hooks).unwrap_err();
        if gone {
            assert!(err.to_string().contains("is not in the store"), "{err}");
        } else {
            assert_eq!(err.exit_code(), EXIT_SECURITY, "{err}");
        }
        let hint = err.hint_str().unwrap();
        assert!(hint.contains("sudo oath store cell:hamlet <dir|file.tar>"), "{hint}");
        assert_eq!(results(&cat).len(), logged, "gone {gone}: an undo was logged");
        assert_eq!(cat.get(&cur).unwrap().desired["generation"], generation);
        assert_eq!(cat.get(&id).unwrap().desired["description"], json!("To be."), "gone {gone}");
        assert_eq!(cat.applied(&id).unwrap().unwrap()["description"], json!("To be."));
        oath_core::cell::store(d.path(), "hamlet", &d.path().join("src-hamlet")).unwrap();
    }
    // Stored again, the undo goes through.
    cat.undo(&Actor::unknown(), &hooks).unwrap();
    assert!(cat.applied(&id).unwrap().unwrap().get("description").is_none());
    assert_ne!(cat.get(&cur).unwrap().desired["generation"], generation);
    assert_eq!(cat.get(&id).unwrap().meta.status, "in-sync");
}

#[test]
fn the_kind_explains_itself() {
    let (_d, cat) = seeded();
    assert!(cat.kinds().unwrap().contains(&"cell".to_string()));
    assert!(cat.schema_md("cell").unwrap().contains("oath publish"));
    assert!(cat.schema_json("cell").unwrap().contains("\"needs\""));
    assert!(cat.index_text().unwrap().contains("`cell`"));
}

/// A tree with these files, in the store as `name`: its hash.
fn store_files(root: &std::path::Path, name: &str, files: &[&str]) -> String {
    let t = root.join(format!("src-{name}"));
    for f in files {
        std::fs::create_dir_all(t.join(f).parent().unwrap()).unwrap();
        std::fs::write(t.join(f), format!("{name} {f}\n")).unwrap();
    }
    install_tree(root, name, &t, None, "").unwrap()
}

/// novus, 2026-11-10: two pure-Python build packs each ship `lib/python`,
/// which no package links into `/lib`, so both are on one machine.
#[test]
fn python_build_packs_go_side_by_side() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let mako = store_files(d.path(), "python-mako", &["lib/python/mako/__init__.py"]);
    let safe = store_files(d.path(), "python-markupsafe", &["lib/python/markupsafe/__init__.py"]);
    let pkgs = vec![("python-mako".to_string(), mako.clone()), ("python-markupsafe".into(), safe)];
    assert!(oath_core::link_clashes(d.path(), &pkgs).is_empty());
    let mut ids = Vec::new();
    for (name, hash) in &pkgs {
        let id: ObjectId = format!("pkg:{name}").parse().unwrap();
        let doc = json!({ "present": true, "hash": hash }).as_object().unwrap().clone();
        cat.new_object(&id, doc).unwrap();
        ids.push(id);
    }
    cat.apply(Some(ids), false, &Actor::unknown(), &hooks).unwrap();
    assert!(d.path().join("lib/python").symlink_metadata().is_err());
}

/// `oath add`'s apply that stops part way is undone whole; another's is not.
#[test]
fn undo_if_newest_takes_back_a_half_applied_add() {
    let (d, cat) = tmp();
    let hooks = MemHooks::new(d.path().to_path_buf());
    let a = store_files(d.path(), "tool-a", &["bin/tool"]);
    let b = store_files(d.path(), "tool-b", &["bin/tool"]);
    let ids: Vec<ObjectId> = vec!["pkg:tool-a".parse().unwrap(), "pkg:tool-b".parse().unwrap()];
    for (id, hash) in ids.iter().zip([&a, &b]) {
        let doc = json!({ "present": true, "hash": hash }).as_object().unwrap().clone();
        cat.new_object(id, doc).unwrap();
    }
    let actor = Actor::unknown();
    let e = cat.apply_with(Some(ids.clone()), false, 300, &actor, &hooks).unwrap_err();
    assert!(e.to_string().contains("/bin/tool exists and is not pkg:tool-b"), "{e}");
    assert!(d.path().join("bin/tool").symlink_metadata().is_ok(), "tool-a linked it");
    // Another apply's ids: nothing is undone.
    assert!(cat.undo_if_newest(&ids[..1], &actor, &hooks).unwrap().is_none());
    assert!(cat.undo_if_newest(&ids, &actor, &hooks).unwrap().is_some());
    assert!(d.path().join("bin/tool").symlink_metadata().is_err());
    for id in &ids {
        assert!(cat.get(id).is_err(), "{id} is gone");
    }
    assert!(cat.diff(None).unwrap().is_empty());
}
