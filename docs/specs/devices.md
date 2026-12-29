# Devices

Devices are hardware the system found, recorded as `dev:*` objects, and
the kernel modules and firmware that make them work. Devices appear as
objects on their own, and modules load by modalias at boot and on
hotplug. Filesystems to mount are `host:local.mounts`, and the HID
devices whose vendor interfaces the seat gets `host:local.seat_hid`;
other device-node rules as fields are the target.

**Status:** built, except device-node rules as fields beyond `seat_hid`.
Discovery and hotplug were built 2026-10-16, mounts 2026-10-23,
`seat_hid` 2026-11-06.

Replaces: T13 (devices), the module and firmware parts of T27 and T38.

## `dev` kind (built)

- The seed has no device objects. PID 1 discovers them from sysfs at
  boot (under the boot lock, after `net0` is named) and again a second
  after a `block`, `net` or `tty` uevent settles (taking the lock
  without waiting; if an apply holds it, two seconds later). Each found
  device gets an object (desired `{ "present": true }`; `present:
  false` is refused); an object whose device is gone is deleted.
- Names are stable: a disk is `disk-` plus its bus path with `:` as
  `.` (`disk-pci-0000.00.1f.2-ata-1`, `disk-pci-0000.00.04.0` for
  virtio, `…-nvme-1`, `…-usb-1-2`); the NIC PID 1 renamed is `net0` and
  any other physical NIC `net1`, `net2`, … in kernel-name order; a
  serial port keeps its kernel name (`ttyS0` when a UART answers,
  `ttyUSB0`, `ttyACM0`). Loop, RAM, zram, dm, md and nbd devices are
  not listed.
- Actual: `present`, `class` (`block`, `net`, `tty`), `node`
  (`/dev/sda`, `/sys/class/net/net0`), the bus `path`, the bound
  `driver`, and `size` (bytes), `model`, `removable` for a disk, `mac`
  for a NIC.
- `net:net0` is the link configuration; `dev:net0` is the inventory
  entry for the same NIC.

## Modules and firmware (built)

- The image ships every module the kernel config builds
  (`modules.order`, 260 today), uncompressed, with depmod's index:
  `modules.dep`, `modules.alias`, `modules.softdep`, `modules.builtin`.
  No list in the tree names a driver.
- **Coldplug.** PID 1 walks `/sys/devices` for `modalias` files,
  matches them against `modules.alias` (fnmatch), and loads each match
  with `finit_module` after its `modules.dep` dependencies and softdep
  `pre:` modules. It repeats while a pass loads something new (a bus
  driver makes new devices appear), up to eight passes. Display drivers
  that replace the firmware framebuffer (amdgpu, i915, xe, nouveau,
  radeon) and everything under `sound/` wait for a second coldplug
  after services start, so sshd is up first; on canto an early amdgpu
  stalls the NIC. Before any display driver loads, PID 1 lets go of the
  boot screen's status (boot-and-install.md). Loaded and failed modules go to `oath logs`.
- **On request.** `/proc/sys/kernel/modprobe` is `/lib/oath/modprobe`,
  a link to PID 1's binary in the initrd and the root. The kernel runs
  it for a filesystem (`fs-btrfs` at the root mount, `fs-vfat`), a code
  page (`nls_cp437`) and the like. `backup-send` uses it for NFS.
- **Static nodes** (built 2026-11-07). A module with a `devname:` alias
  and a fixed `char-major-M-m` or `block-major-M-m` one in
  `modules.alias` (kmod's static nodes, from the same index; Oath has no
  `modules.devname`) gets its node before it loads: before each coldplug,
  PID 1 makes each missing one root:root 0600, as devtmpfs would. The
  first open asks the kernel for `char-major-M-m`, and the helper loads
  the module. Eight today: `uhid` (BlueZ makes an LE pad's or keyboard's
  HID device through it), `uinput`, `fuse`, `net/tun`, `btrfs-control`,
  `rfkill`, `snd/seq`, `snd/timer`. A node made so stays when its module
  unloads. It is boot work: a live PID 1 upgrade (R73) makes none.
- Parameters: amdgpu always gets `si_support=1 cik_support=1`, and
  `nvidia_drm` `modeset=1 fbdev=1`; then the machine's
  `host:local.module_options` (one machine's hardware workarounds,
  never a default: novus's `NVreg_EnableGpuFirmware=0`, R34); then
  `module.key=value` on the kernel command line, as kmod does. A later
  value wins.
- **Modules a package brings** (R34, built 2026-10-25; `nvidia.ko` loads in QEMU and finds no GPU, 2026-10-29):
  a present package's `lib/modules/<release>/` with an index of its own
  (`modules.dep` naming each module's needs, which may be pkg:linux's
  modules; `modules.alias`, `modules.softdep`) joins PID 1's index, read
  from its applied spec and the store, so it loads by modalias like the
  kernel's. pkg:linux's own tree is the base. The initrd has no catalog,
  so such modules load in the pass after services start, as display
  drivers do. `pkg:nvidia` is the first: built by the build host (on the
  machine, as a recipe, before R89) against
  `pkg:linux-build`, the kernel's prepared tree, at pkg:linux's config,
  compiler and `Module.symvers`, so its vermagic is pkg:linux's.
  NVIDIA's driver makes no device nodes, so once `/proc/driver/nvidia`
  is there PID 1 makes `/dev/nvidiactl`, `/dev/nvidia<N>`,
  `/dev/nvidia-modeset` and `/dev/nvidia-uvm(-tools)` 0666, as it opens
  render nodes.
- **Firmware a package brings** (built 2026-11-08): before each coldplug
  PID 1 links each top-level entry of a present package's `lib/firmware`
  (but pkg:firmware's and pkg:linux's) into `/run/oath/firmware`, and
  sets the kernel's `firmware_class.path` to it, which the kernel
  searches before `/lib/firmware`. NVIDIA's closed driver finds its GSP
  firmware (`nvidia/595.104.02/gsp_ga10x.bin`) there and runs on it,
  unless the machine turns it off (novus's `NVreg_EnableGpuFirmware=0`):
  koeurax's RTX 4060 has run on it since 2026-11-08.
  A link whose package moved follows it at the next pass.
- Firmware is `pkg:firmware`: linux-firmware blobs from tag 20260916,
  each pinned by sha256 in `pkgs/firmware/pkg.toml` (today tg3, SI
  Pitcairn for amdgpu and radeon, and the Bluetooth of Intel's AX210,
  `ibt-0041-0041`, and AX211, `ibt-1040-0041`). Modules and firmware are in the
  initrd and bind-mounted over the root's `/lib/modules` and
  `/lib/firmware` so the deferred pass can load them. A machine that
  needs another blob gets a line there.
- devtmpfs populates `/dev`. There is no udev. After every discovery
  pass PID 1 sets `/dev/null`, `zero`, `full`, `tty`, `ptmx`, `random`
  and `urandom` to mode 0666, whatever devtmpfs made them, and the GPU
  render nodes (`/dev/dri/renderD*`) too, again whenever a `drm` device
  is added: GL clients open them themselves. Sound nodes (`/dev/snd/*`)
  are root:home 0660, again whenever a `sound` device is added, so the
  desk's PipeWire opens them as `home` (R22). Camera nodes (every
  numbered V4L2 node `/dev/video<N>` listed under `/sys/class/video4linux`)
  are root:home 0660 too, at boot, whenever a `video4linux` device is
  added, and on PID 1 take-over (R73), so any process as `home` (browser,
  desk apps) opens V4L2 cameras directly while `work` and `void` do not;
  `/dev/media*` stays root's. Game controllers are root:home 0660 too
  (R30), again whenever an `input` or `hidraw` device is added: each
  input device joydev took (it has a `js*`), its `js*` and `event*`
  nodes, and the `hidraw*` of its HID device; `/dev/uinput`, a static
  node (c 10:223) whose first open loads `uinput`, is root:home 0660.
  So is each
  `hidraw*` of a device `host:local.seat_hid` lists by `vendor:product`
  (R71), when that interface's report descriptor has a vendor-defined
  top-level collection (usage page 0xFF00 to 0xFFFF) and no keyboard,
  keypad, mouse, pointer or digitizer one: a program as `home` speaks the
  device's own protocol (a wireless mouse's battery) and reads no keys or
  motion (R44). It follows the device across plugs, whatever its number;
  `oath apply` grants and takes back at once, and a `hidraw*` the seat no
  longer gets is root:root 0600 again. `/dev/kvm` is
  root:home 0660 too (R33), so a build host's QEMU runs as `home` with
  KVM; devtmpfs makes it when coldplug loads `kvm-intel` or `kvm-amd`
  for the CPU, and a machine without virtualization has none. Display (`card*`)
  and other input nodes stay root's 0600; seatd opens those for the
  desk (R20).

## Hotplug (built)

PID 1 opens a `NETLINK_KOBJECT_UEVENT` socket before the first
coldplug (4 MiB buffer, so boot's burst is kept) and drains it every
loop. An `add` with a `MODALIAS` loads what the alias resolves to, with
the coldplug index, display and sound included (boot is over); each
load is logged `hotplug: <module> for <alias>`. Block, net and tty
events schedule discovery. devtmpfs makes the nodes. Every kernel
uevent is passed on, unchanged, to netlink group 4, where udevd would
rebroadcast it: libudev-zero's monitors listen there, so libinput sees
input devices come and go, wlroots sees a GPU appear and WirePlumber a
sound card. A batch's nodes are made the seat's (render, sound, camera and pad
nodes) before its events are passed on, so a listener can open what it
hears of. When a card's control device (`controlC<N>`) is added, PID 1
writes `change` to the card's `uevent`, as udev's sound rules do: the
card is announced again once it is whole, and libudev-zero marks it
`SOUND_INITIALIZED`, which PipeWire waits for. Until 2026-10-27 a card
that appeared after WirePlumber started (buccina's HDA, which registers
after i915) was never taken.

## Mounts (built)

`host:local.mounts` maps a path under `/mnt` or `/home`, or `/home`
itself (R45), to a `source`
(`LABEL=`, `UUID=`, `PARTLABEL=` or `PARTUUID=`; never `/dev/sdX`,
which moves between ports and boots; or an NFS export, below) and
mount(8) `options`. util-linux
does the work: `findfs` says whether the source is plugged in, `mount`
and `umount` act. A mount is outside `@`, so no generation holds what
is on it.

- At boot, after `dev:*` discovery, PID 1 mounts each entry whose
  source is present (making the directory) and logs `mount: <path>
  (<source>)`; one whose disk is absent is logged `waits for`. After
  every later discovery (a block uevent, then a second's settle) it
  mounts what appeared. It unmounts nothing until shutdown, which
  unmounts them deepest first before `/` goes read-only.
- `oath apply` mounts new entries, remounts one whose options changed
  (an option taken out stays until the next mount), and unmounts one
  that left the map or changed its source; a busy path is an apply
  error. An absent disk is not: apply prints `<path> waits for
  <source>`. `oath undo` converges the same way.
- Status (`oath get host:local --actual`) lists only what is mounted.
- `/home` itself (R45, built 2026-10-30) is home on another volume.
  PID 1 mounts it only at boot, at the same point, before `ensure_home`,
  sshd's keys (`ssh:local`) and the first service, and does not mount
  `@home` (R43) then. Apply and later discoveries leave `/home` alone:
  apply prints `/home is <source> from the next boot` while the entry is
  not what is mounted there (the topmost mount's device and `subvol=`).
  A source missing or failing at boot: PID 1 mounts `@home` (or leaves
  `@`'s /home), logs `mount: /home is not <source> this boot`, and
  writes the keys there. Shutdown unmounts it after what is under it.
  Check case `home-mount`.

### NFS exports (built 2026-11-12, R90)

A `source` of `host:/path` (`nas:/mnt/alpha`; the host a name or an
IPv4 address) is an NFS export. No package mounts it: the kernel's
client (`nfs`, `nfsv4`, `sunrpc`, all in `pkg:linux`) takes `mount -i
-t nfs`, with no mount.nfs, nfs-utils, libtirpc, rpcbind or idmapd
(R57). The kernel resolves no name, so Oath does: `getent ahostsv4`,
then a TCP connect to port 2049 within 2 s. A name that does not
resolve, or a server that does not answer, waits, as an unplugged disk
does. Then it loads `nfsv4` and mounts with the entry's options plus
`addr=<the address>` and, unless they name `vers=`, `vers=4.1`, so the
kernel's defaults hold: `hard`, TCP, `sec=sys` with numeric ids.

- An export cannot be `/home` itself.
- `oath apply` mounts it in its own process, and mounts it again
  (unmount, mount) when its options change: NFS takes few options on
  a remount.
- PID 1 never mounts one in its own loop, since a server can keep
  `mount` waiting. It runs `oath mount-nas` (hidden, root) as a task on
  its first pass after boot, once the services have started, and again
  while an export is not mounted: a minute apart, doubling to 16
  minutes, and at once after an `oath apply`. The task takes the
  catalog's lock, so it never mounts beside an apply; when the lock is
  taken it leaves the export to the next try. When the task ends, PID 1
  writes what is mounted into status. At boot it logs an export as
  waiting until then.
- Shutdown unmounts exports before its `sync`, which would wait on a
  hard mount's server for as long as that takes. One whose server does
  not answer three tries (2 s each, a second apart) is shut down first
  (`/sys/fs/nfs/<dev>/shutdown`, logged `shutdown: <path>: its server
  … does not answer`): its unwritten pages fail and the unmount goes
  on. dhcpcd runs with `-p`, so the address and routes stay up through
  all of this. Tried on buccina 2026-11-12: a reboot with the NAS
  answering, and one with its address pointed at a MAC that is not
  there, which went on 13 s after the services stopped.
- Ids: the kernel sends the caller's uid and gid. A server that maps
  every client user to one (TrueNAS's mapall; the NAS's `alpha` maps
  them to root) gives every local user that one's rights, so the mount
  point's path is the only guard: under `/home` (0700, `home`'s) only
  `home` and root reach it; under `/mnt` every user does, `work` and
  `void` too.

## Unix floor (built)

Not catalog objects: tmpfs on `/tmp`, `/dev/shm`, `/run`; cgroup2 on
`/sys/fs/cgroup`; `/dev/pts` with mode 666 so `home` can open a PTY;
`/dev/tty1` owned by `home` (0600) for `svc:screen`;
`/dev/fd` and the stdio links; `/etc/machine-id`, written at every boot,
and by a PID 1 that takes over by re-exec, from this machine's own id in
`/oath/machine-id` (32 random hex digits, made by the first PID 1 that
lacks it; `oath install` does not copy it).

## Known defects

- NICs other than `net0` are listed but not configured: one NIC, until
  a machine needs more (network-and-ssh.md).
- A disk pulled out while mounted stays in the mount table until
  shutdown, or an apply that takes its entry out.

## Target

- **Rules as fields.** Ownership and mode of device nodes (sound for
  the desk) become fields on catalog objects, not code in PID 1.

## Courage test

On a machine with hardware the image has never seen named, the NIC
comes up and `oath ls --kind dev` lists the disk and NIC with real
nodes.
