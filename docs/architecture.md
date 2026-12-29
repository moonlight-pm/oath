# Architecture (as built)

What runs and where things live today. Target design is in
[specs/](specs/README.md). Update this file when a process, path or
tree changes.

**As of:** 2026-10-17, base profile, booted in QEMU and on canto.

## Boot

```
firmware ── ESP: EFI/BOOT/BOOTX64.EFI = oath-efi (menu, mark; the only loader)
            under the mark a status line and bar: reading the kernel and
            initrd, then `Starting Linux <release>`; its framebuffer goes
            to PID 1 as oath.fb=<base>,<w>,<h>,<stride>,<rgb|bgr>
            loader/entries/oath.conf  + oath-N.conf (last 5 boots)
            vmlinuz (own build, 7.3.0) + initrd.gz
  kernel cmdline: oath.root=UUID=<btrfs fsid> (or a node) oath.subvol=@ console=ttyS0 panic=10 …
  initrd /init = oath-init (PID 1, static against glibc); bash (and its
    libraries and glibc's loader in /lib) for the fallback shell
    catch SIGTERM/SIGINT (reboot), SIGUSR1 (halt), SIGUSR2 (poweroff)
    open the uevent socket (netlink) before the first coldplug
    mount /proc /sys /dev /dev/pts; tmpfs /tmp /run /dev/shm; cgroup2
    kernel modprobe helper = /lib/oath/modprobe (this binary)
    map the status rows of oath.fb through /dev/mem (splash.rs): each
      step, the driver being loaded, the root wait and its disks, a failure
      in amber, a bar a thread moves; let go before any display driver loads
    static nodes: /dev/<devname> of each module not yet loaded (uhid, fuse)
    package firmware: /run/oath/firmware links each present package's
      lib/firmware entries; the kernel's firmware_class.path (none in the initrd)
    coldplug by modalias (display and sound wait until services start;
      the screen keeps the EFI mark until then, then shows tty1, svc:screen;
      with no display driver, the line names the display and the address)
    find <root> (waits up to 30 s, coldplugging again: a USB disk is late)
    mount <root> subvol=@ at /newroot, bind initrd modules+firmware
    switch_root: move /dev /proc /sys /run into it, move it over /, chroot
    remove /oath/run/seat: every boot starts with the desk (R42)
    /etc/machine-id from /oath/machine-id (made once, by the first PID 1
      that lacks it, at boot or as it takes over)
    mount btrfs subvolid=0 at /oath/run/fs (generations are siblings of @)
    mount subvol=@home at /home when the root has one (R43), unless
      host:local.mounts names /home (R45: mounted with the disks below)
    tmpfs at /oath/status (status; no snapshot holds it)
    seed only if /oath/objects is missing; regenerate a missing INDEX.md;
      migrate a catalog from before R14 (old actual.json → applied.json)
    under /oath/.lock: apply host, set up zstd zram0 from host:local.zram (R101),
      net (one-shot dhcpcd for dhcp), ssh
      from their applied specs (applied.json); discover dev:* from sysfs;
      mount the host:local.mounts whose disk is there (/home itself only
      here, else @home as the fallback; an NFS export waits for the task
      `oath mount-nas`, run after the services start and while one is
      not mounted); write sshd's keys into /home;
      observe pkg:*, plan:* and snap:current into status/
    listen on /oath/run/init.sock; start svc:* from applied.json in
      `wants` order (a cycle skips only its members) and the DHCP client;
      after `ready`, run `oath verify` once (re-hash the linked store)
    main loop: shutdown request? reap, pump logs, start due restarts,
      the probation timer (runs `oath undo --expired` once it is up),
      uevents (load the module an added device asks for; discover
      dev:* again after a block/net/tty change and mount what appeared),
      answer converge requests;
      a panic in a pass writes /run/oath/init-resume.json and execs
      /proc/self/exe oath-resume, which takes the state and fds back;
      `upgrade <path> <hash>` from root (R73, `oath update`) hashes the
      file it opened, runs it as `/init oath-rehearse <copy of the state>`,
      then hands over the same way and fexecve()s that file (`previous=<fd>`
      names the old image, which a new one that cannot take the state
      execs); boot-only work does not run again, except writing
      /etc/machine-id from /oath/machine-id (making it if missing),
      raising fs.inotify.max_user_instances to at least 1024 when lower
      (R97), and opening /dev/video* to root:home 0660, before it writes
      init.json
    /run/oath/init.json: written at boot and by each image that takes
      over (R73): `upgrade` (the request it takes), its binary's hash,
      how it started (`boot`, `panic`, `upgrade`)
```

QEMU (`cargo make run|up|start`) boots the same kernel and initrd with
`-kernel` against `build/out/latest/oath.qcow2` (through an overlay in
`build/runs/`) and forwards SSH to 127.0.0.1:2222.

## Disk

```
GPT  1: ESP (vfat, 512M)     2: btrfs "oath"
btrfs
  @           live root
  @home       /home, mounted by PID 1 (R43; installs by `oath install`;
              older installs keep /home in @)
  @gen-N      read-only snapshot taken by each apply; undo copies the
              touched objects' spec back out of @gen-N/oath/objects
  @boot-N     snapshot taken when `cargo make esp` archives a boot
  @install    oath install's read-only snapshot of @, while it copies
```

## Root tree

```
/sbin/init → /lib/oath/init        same ELF as the initrd's /init
/lib/oath/  serial-login, screen-login, sudo (setuid), login, oom, dhcpcd.hook, backup-send, backup-daily;
            modprobe and net-lease are links to init (the kernel's module
            helper, and the DHCP script's lease recorder); seed/<profile>.json,
            the seed profiles as data (R72)
/bin/       symlink farm → /oath/store/pkg/<name>/<hash>/bin/<x>; modprobe, reboot,
            halt and poweroff → /lib/oath/init
/lib/       symlink farm → /oath/store/pkg/<name>/<hash>/lib/<x> (R17): glibc's
            loader ld-linux-x86-64.so.2 and every linked package's libraries;
            no /lib64. oath/, modules/ and firmware/ are not links, and no pack's
            pkgconfig/ or python/ (a build pack's modules, read from the store) is. A pack's
            lib32/ (i386, R29) is never linked: no /lib32 or ld-linux.so.2
/home       the `home` account (uid 1); SSH logs in here; `@home` when the root has one, or host:local.mounts' /home (R45)
/work       the `work` account (uid 2, R55): `@work` when the root has `@`, made at first boot; 0700, and /home is 0700 too
/var/empty  `void`'s home (uid 65534, R36): empty, root's; sshd's and dhcpcd's chroot
/run/user/1/oath-steam/<key>/  Steam's sandbox tree (pkg:steam's bin/steam, R29):
            a merged /usr of the root's links, every pack's lib32/ and share/,
            etc/ (ld.so.conf, ld.so.cache, CA bundle); bwrap roots Steam in it
/etc        written by PID 1 from host:local (hostname, hosts, profile, shells,
            ssh/sshd_config with its SetEnv)
/oath/      the catalog
  INDEX.md                 generated; what an agent reads first
  schema/<kind>.json|.md   per-kind schema (generated from the type) and
                           prose; PID 1 rewrites them at boot if they differ
  objects/<kind>/<name>/   desired.json applied.json meta.json
                           [new | remove markers for oath new / oath rm]
  status/<kind>/<name>.json  actual: tmpfs mounted by PID 1, rebuilt each boot
  log/apply.jsonl          one line per apply (ok, error, refused), undo or keep
  probation.json           the apply on probation (lockout class), while open
  output.json              the release this machine runs, from `oath update` (R38) or the install (R45)
  heads.json               the head of each package `oath update`, `oath add` or `oath new` took, and who signed it (R72)
  log/init.log             PID 1's messages (`oath logs`)
  log/kernel.log           the kernel's messages, read from /dev/kmsg by PID 1,
                           across boots, rotated to .1 past 4 MiB
                           (`oath logs kernel`, R96)
  log/svc/<name>.log       each service's stdout+stderr, UTC-stamped,
                           rotated to .1 past 256 KiB (`oath logs svc:<name>`);
                           floods held back, repeats counted (R92)
  log/svc/<name>.exit.log  the last 64 KiB before each of its last three
                           failed exits (`oath logs svc:<name> --exits`)
  log/net/net0.log         the DHCP client (`oath logs net:net0`)
  log/plan/<name>.log      the last `oath build` of a plan, .1 the one
                           before (`oath logs plan:<name>`)
  .lock                    exclusive flock held by catalog writers
  .gens/<n>/objects/       copy snapshots (off btrfs or under --root only)
  store/pkg/<name>/<hash>/ package trees; `live` → the linked hash; only
                           what something names stays (`oath reap`, R62)
  store/cell/<name>/<hash>/ one project's own trees (R78); `live` → the pin;
                            never linked, fetched or published
  store/plan/<name>/<hash>/plan.plan   plans; the image files each recipe's (R23)
  store/adv/<name>/<hash>.json   advisories
  ssh/ssh_host_ed25519_key sshd's host key (+ .pub); host_ed25519 is
                           dropbear's, on machines from before R36
  login/password           home's password, Argon2id; 0600, root's (R42)
  machine-id               this machine's id (machine-id(5)), made by the
                           first PID 1 that lacks it (a boot, or an update's
                           re-exec); /etc/machine-id is written from it
  run/                     init.sock, login.sock (svc:login), seat (desk or
                           console), fs/ (btrfs top level); update/ and
                           update-esp/ while `oath update` runs
```

## Processes (base profile)

| Process | From | Runs as |
|---------|------|---------|
| `oath-init` | initrd `/init` | PID 1, root |
| `svc:sshd` | `/bin/sshd -D -e` (OpenSSH), `/etc/ssh/sshd_config` | root; before a login, `void` in `/var/empty`; logins are `home` (root refused); `keep_children` |
| `svc:serial` | `/lib/oath/serial-login` on ttyS0 (idles with no UART) | root (break-glass) |
| `svc:screen` | `/lib/oath/screen-login` on tty1, then `zsh -l`; asks for the password first when `host:local.autologin` is off and one is set | `home` |
| `svc:login` | `/lib/oath/login`: `home`'s password and the seat, on `/oath/run/login.sock` for `home` and root (R42, [login.md](specs/login.md)) | root |
| `svc:oom` | `/oath/store/pkg/oath/live/lib/oath/oom`: PSI + `MemAvailable` early OOM guard, process-level, protecting core and service leaders (R101) | root |
| `svc:time` | `/bin/chronyd -d` against `0`–`3.pool.ntp.org` | root, then `void` with `CAP_SYS_TIME` |
| DHCP client | `dhcpcd -B … net0` with `/lib/oath/dhcpcd.hook`, supervised by PID 1 as `net:net0` | root (address, hook); its network processes `void` in `/var/empty`; renews the lease |
| `oath mcp` | one per SSH connection that asks for it (`ssh -T home@<host> oath mcp`); not supervised, no port | `home`; each write tool runs `sudo -n oath --json …` |

The `desk` profile adds (R20–R22; `svc:screen` is the console, held while the desk has the seat, R42):

| Process | From | Runs as |
|---------|------|---------|
| `svc:seatd` | `/bin/seatd -u home -g home`; opens DRM and input devices for the seat | root |
| `svc:rivulet` | `/bin/rivulet -c :`, the compositor (wlroots, DRM, libinput, Xwayland on demand) | `home` |
| `svc:sola-bus`, `svc:sola-call` | Sola's message bus and call plane (`/run/user/1/sola-*`) | `home` |
| `svc:sola-river` | Sola's window manager, a client of rivulet's River protocols | `home` |
| `svc:sola-shell` | the menubar, launcher and switcher | `home` |
| `svc:sola-session` | launches apps (`sola-terminal`, `sola-projects`, `sola-browser`, `sola-design`, each its own `pkg:sola-<app>`, R47) and reopens the ones open before; their logs are `/home/.local/state/sola/app-*.log` | `home` |
| `svc:sola-tmux`, `svc:sola-tmux-ws` | the tmux servers (sockets `sola`, `sola-ws`) that hold the terminal's and Projects' shells, outside the session's cgroup so they outlive its restarts | `home` |
| `svc:sola-sessions` | a oneshot at boot: `sola-projects --restore` (from `pkg:sola-projects`) waits for `sola-ws` and recreates Projects' recorded sessions | `home` |
| `svc:sola-kvm` | `sola-kvm listen --bind 0.0.0.0:4242`: novus's `sola-kvm server` sends it pointer and keys when its cursor crosses the edge | `home` |
| `svc:dbus-session` | `/bin/dbus-daemon --session` on `/run/user/1/bus` (`DBUS_SESSION_BUS_ADDRESS` in `host:local` env) | `home` |
| `svc:keyring` | `/bin/keyring serve`: Freedesktop Secret Service (`org.freedesktop.secrets`) on the session bus; always unlocked, `/home/.local/share/keyring/secrets.ini` (`0600`, R93) | `home` |
| `svc:pipewire`, `svc:wireplumber`, `svc:pipewire-pulse` | PipeWire, its session manager and its PulseAudio server (`/run/user/1/pulse/native`, which CEF's libpulse finds) | `home` |

Every supervised process has its own cgroup,
`/sys/fs/cgroup/oath/<kind>-<name>`, and writes stdout+stderr into a
pipe PID 1 drains into its log. Stopping a service signals the whole
cgroup (only the main process with `keep_children`), waits up to 5 s,
then `cgroup.kill`s the rest.

## Shutdown

`reboot`, `halt`, `poweroff`, Ctrl-Alt-Del and `oath` `power=reboot` or
`halt` all signal PID 1. It stops the services in reverse `wants` order, a layer
at a time (TERM, 5 s, KILL), signals
everything else, unmounts NFS exports, syncs, unmounts `host:local.mounts`, lazily unmounts
`/oath/run/fs`, remounts `/` read-only, then calls `reboot(2)`.

## Sleep

`oath` `power=sleep` (R84) does not involve PID 1: the apply arms each
keyboard and mouse (`power/wakeup` up to its controller, put back after),
preflights NVIDIA VRAM headroom against `/tmp` and `MemAvailable` (R101), writes
`suspend` to `/proc/driver/nvidia/suspend` when NVIDIA's driver is in,
then `mem` to `/sys/power/state`, which returns on wake; the kernel
froze every other process, PID 1 too. Then `resume` to NVIDIA's file.
`net:net0.wake` is the NIC's Wake-on-LAN, set by `SIOCETHTOOL` at apply
and in PID 1's boot converge.

## Host side (novus)

```
cargo make bootstrap
  stage 0 (host gcc: nix-shell pkgs/bootstrap.nix on NixOS, /bin on Oath): a cross binutils, GCC
    and glibc for x86_64-oath-linux-gnu, under build/bootstrap/, never ships
  stage 1 (by stage 0): pkg:gcc, pkg:glibc and the GNU base tools (bash,
    coreutils, sed, grep, gawk, findutils, diffutils, patch, tar, gzip, xz,
    bzip2, make) into the build catalog
cargo make pkgs [names]
  sources → build/fetch (sha256 pin; upstream signature, cached under
    build/fetch/sig/, checked against pkgs/keys/<key>.asc)
  pkgs/<name>/pkg.toml + build.sh → source pack pkg:<name>-src
    + pkgs/<name>/<name>.plan (build packs pinned from pkgs/lock.json)
  `oath build` in the sandbox of the build catalog at ~/.local/share/oath
  product hash, version, licence, plan hash → pkgs/lock.json
  the base packs rebuild themselves; with no names, the base and what
    it builds with are rebuilt in rounds until one builds nothing (at
    most 5), then the rest once; python, meson and ninja are
    build-only packs, and so are m4, flex, bison, bc, perl and elfutils
    (libelf), which the kernel's plan needs; each build also gets what
    its build packs run with (the lock records it)
  pkg:rust: the vendor's rustc, cargo and std (glibc, uefi); patchelf
    points its binaries at /lib's loader
  pkgs/<name>-i386 (R29): <name>'s sources and build.sh with LIBDIR=lib32
    and cc -m32 into lib32/; the build sandbox links every pack's lib32/
    at /lib32 and an ld-linux.so.2 there at /lib/ld-linux.so.2
  a recipe (R23, R31: pkg:claude-code, pkg:codex, pkg:grok-build, pkg:antigravity-cli, pkg:steam): built here only for its product hash;
    the image files its plan and pins pkg:<name>-src (the vendor's url
    and file) and pkg:<name>, both absent; the machine builds it
  pkg:linux: boot/vmlinuz, boot/config, lib/modules/<release>/
cargo make build [--profile base]
  pkg:oath: this tree + every crates.io crate in Cargo.lock → pkg:oath-src;
    `cargo build` with pkg:rust in the sandbox, static against glibc,
    linked by pkg:gcc → bin/oath,
    lib/oath/{init,serial-login,screen-login,sudo,login,oom}, lib/oath/seed/*.json,
    boot/BOOTX64.EFI (oath-efi)
  kernel + modules from pkg:linux (pkgs/linux, a plan), vermagic checked
  every userspace pack (glibc, bash, coreutils, btrfs, openssh, …)
    from pkgs/lock.json; QEMU + OVMF from image/host.nix, or pkg:qemu on an Oath host
  ~/.local/share/oath/store/
                          host copy of every packed tree, by hash
                          (OATH_STORE; outside the checkout)
  build/out/<id>/         one build output, written once (<id>: the
                          manifest's hash; an unchanged tree reuses it;
                          build/out/latest names the newest; five kept)
    manifest.json         every shipped pack: hash, licence, plan, where
                          it ships, source pins and keys
    stage/                the root tree; `oath seed --profile` writes /oath
    oath.qcow2            btrfs @ with the stage
    bzImage, initrd.gz, BOOTX64.EFI
    initrd-install.gz     installer ramdisk: sshd, ssh-keygen, sfdisk, wipefs,
                          mkfs.fat, mkfs.btrfs, btrfs, mount, ip, dhcpcd,
                          tar, coreutils, oath, oath-efi, each with the
                          libraries it loads (install bakes keys into a
                          copy)
    check-pass            a clean `cargo make check` of this output
cargo make publish [--dest <dir>] [--output <id>]
  to the origin only from a clean master equal to origin/master after a
  fetch, with an output built clean at a commit master has (R47); then
  every locked pack and every profile-named one, with its plan, source
  pack and advisories, a signed head for each but linux, oath and firmware
  (R81), then index.json and INDEX.md (R25): without --dest, curl
  --aws-sigv4 lists the R2 bucket oath-store and puts what it lacks,
  key from ~/.config/oath/origin.env; machines read it at
  https://store.oath.moonlight.pm (host:local.origins). Then the newest
  checked output's release (R38): out/<id>/update.tar, out/<id>.json
  and out/<profile>.json, each .json with a .sig from
  ~/.config/oath/sign_ed25519 (ssh-keygen -Y sign -n oath-output),
  made in build/release/<id>/
cargo make audit [--offline] [--name <pkg>] [--upstream]
  every package by pkgs/audit.toml against CVE List V5 (mirror in
  ~/.local/share/oath/cvelist), OSV, GitHub's repository advisories (last
  reads in ~/.local/share/oath/ghsa.json), NVD, CISA KEV and EPSS, and each pin
  against upstream's newest stable release; writes
  build/audit/latest.json (R48). svc:audit (buccina, schedule 0 0 * * *)
  runs check/audit/run: claude -p with the oath-audit skill and
  check/audit/settings.json in check/audit/box (R77: build/audit/repo holds
  its .git, build/audit/claude its Claude state, ~/.config/oath/claude-token
  its login), then lands its commits, pushes and publishes outside it (lock
  in ~/.local/share/oath-audit); the report mailed through Resend
  (~/.config/oath/mail.env), then oath update --confirm --reboot at every
  run's end, kept over ssh home@127.0.0.1 when it goes on probation
cargo make check
  one QEMU per case in check/cases.toml (4 at a time), SSH as home with
  build/check/key; serves the fetch canary, a one-pack origin
  (/origin/INDEX.md, /origin/pkg/fetchme/…) and any pack the lock records
  (/lock/<name>.tar, from the host store) on 127.0.0.1:18765; a case
  may ask for a second disk (`scratch`) or a CPU model (`cpu`); cases
  make their own fixtures (`oath new`); a clean run writes
  build/out/<id>/check-pass (kernel, initrd, image sha256)
cargo make check --target home@<host>
  the `metal` cases on an installed machine, one at a time, host key
  from build/known_hosts; undo back after each case; logs in
  build/check/<time>-<host>/
cargo make check --agent [--model m] [--target home@<host>]
  each task in check/agent.toml: a fresh QEMU (ports 2400+), setup over
  SSH, then the client (claude -p, headless, ANTHROPIC_API_KEY from the
  environment) with one MCP server, `ssh -T … oath mcp`; expect steps
  and the apply log judge it; build/out/<id>/agent-check.json and
  agent/<task>.jsonl transcripts; disks, serial and steps logs in
  build/check/<time>-agent/
cargo make install --target … --disk … --overlay hosts/<name>.json --confirm
  takes --output <id> or the newest checked output; refuses one
  without a matching check-pass; bakes keys into a copy of its
  installer ramdisk in build/runs/<time>-install/
  kexec (native pkg:kexec, copied to the target) or EFI-boot the
  installer, partition (sfdisk, wipefs), format, copy the stage, write
  the overlay with `oath seed --overlay`, make the host key and pin it
  in build/known_hosts, write the ESP, reboot; refuses the build host
cargo make update --qemu <older output>
  rehearses a machine's `oath update` (R38) in build/runs/<time>-install/:
  installs the older output, serves the newer one's signed release and
  the packs the older lacks from origin/ on 127.0.0.1:<port>
  (http://10.0.2.2:<port> in QEMU), points the machine at it, updates,
  reboots, checks PID 1 and the ESP
```

## writ (optional package, R64–R70)

```
apps/writ                            source; pkg:writ, /bin/writ where it is installed
~/.local/share/writ/sessions/<id>/   upper/, work/, empty: what a box wrote, outside the box
~/.cache/writ/check-*/               writ check's project and canary, removed when it ends
writ → /bin/bwrap → /writ inner → the command
                                     user, mount, PID, net, IPC and UTS namespaces, Landlock, seccomp
~/.local/share/writ/llama/           llama.sock, stop.sock and the log, in a 0700 directory of home's; no port (R65, R68)
~/.local/share/writ/models/          where a person keeps models; writ opens the file it is given
~/.config/writ/local.json            the model and settings `writ use local` settled on
~/.config/writ/use.json              which model is in use, local unless `writ use` said otherwise
~/.config/writ/openrouter.key        the key, 0600; `writ key` writes it, and no box can reach it
writ use, do, ask, llama, serve → /bin/sudo -u work → writ serve-work → /bin/bwrap → /writ inner → /bin/llama-server
                                     as work, handed the model and the sockets' listening ends, open;
                                     the same layers; no project, no home;
                                     with --gpu, /dev/nvidiactl and /dev/nvidia<N> (R66)
writ serve-work                      outside the box, as work: relays to /run/user/2/writ-llama/llama.sock,
                                     holds the GPU share, takes a stop
writ ask → /bin/curl --config - → the socket
                                     one request, read back through chat.rs; it runs nothing
writ on OpenRouter → /bin/bwrap → /writ inner --tcp 443 --tcp 53 → /bin/curl --config - → openrouter.ai
                                     the key on stdin; the host's network, Landlock's ports, an empty environment,
                                     /bin, /lib, the store and three files of /etc; what it spent is `spent` in the session
writ                                 on a terminal: a thread for keys, one for the work, and this one for the screen,
                                     which alone writes to the terminal; the box below, for each prompt
writ do → /bin/bwrap → /writ inner → /writ tools
                                     the loop on the host, the tools in the box, one pipe pair;
                                     also transcript.jsonl, meta.json and stderr in the session
writ diff, apply, undo               read the session's upper/ as data; apply writes the real tree,
                                     keeping undo.jsonl and undo/ in the session
```
