# novus

Overwrite this file when facts change; do not append a diary.

- **Role:** Joshua's daily machine. It runs Oath since 2026-10-30,
  installed by `oath install` from the stick (R43); it was on NixOS 25.11
  before, and Oath's build host until 2026-10-28, when Oath work moved
  to buccina (R39). Nothing changes it or writes its disks without
  Joshua's word.
- **Hardware:** ASUS ProArt X570-Creator WiFi, Ryzen 9 5950X (16 cores,
  32 threads), 128 GB. NVIDIA RTX 3090 Ti (GA102, `10de:2203`) on a
  custom water loop. Realtek ALC1220 audio and the card's HDMI audio.
  Intel AX210 Wi-Fi and Bluetooth, Thunderbolt 4 (Maple Ridge), Nuvoton
  NCT6798D fan and sensor chip, a USB LifeCam Cinema.
- **Network:** the cable is in the Intel I225-V (`igc`,
  `04:42:1a:e7:35:6f`, at 1 Gb/s), DHCP 10.0.0.5. The Aquantia AQC113
  10 GbE (`atlantic`, `04:42:1a:e7:35:6e`) and the Wi-Fi have no link.
- **Disks:** three SATA SSDs, named here by serial: node names change
  between boots (with the stick in, and from NixOS). WD Blue 500 GB
  `21385X801116`: Oath, a 512 MiB ESP `OATHESP` and btrfs `oath` (`@`,
  `@home`), root `UUID=9dbab7bb-c5a7-4996-9b3d-b47a35a0a684`. WD Blue
  2 TB `21351E801362`: NixOS's ESP (2 GiB) and btrfs `home` (`@home`
  with NixOS's `/home/joshua`, `@snapshots`); NixOS's `/etc`, `/root`,
  `/var/lib` (MySQL's data, Redis, samba, Bluetooth) and `/opt/sola`'s
  `share`, `extra` and `nix` are in `/home/joshua/nixos-root` there,
  with `etc-resolved` (the `/nix/store` links followed), copied from the
  stick before the install. SPCC 4 TB `AA250217S304TB00619`: btrfs
  `storage` (`@data`, `@backups`, NixOS's hourly btrbk target).
- **Firmware:** ASUS (AMI). After the install `BootOrder` is `Boot0000`
  `Oath` (the 500 GB's ESP), then `Boot0001` `UEFI OS`, the firmware's
  own entry (AMI's `BO` tag in its optional data) for the fallback
  loader on the 2 TB's NixOS ESP. The install's preview listed `UEFI
  OS` to remove, yet it was there after the reset, and Oath was not
  first: Joshua moved it up in the firmware's setup. Removing the 2 TB's
  ESP (or its `\EFI\BOOT\BOOTX64.EFI`) should end the `UEFI OS` entry.
- **Home (R45):** `/home` is `@oath-home` on the 2 TB's btrfs `home`
  (`UUID=580d861c-4b96-4017-856c-0b55ff4e58ce`, beside NixOS's `@home`
  and `@snapshots`, untouched), set in `host:local.mounts` with
  `subvol=@oath-home,noatime,compress=zstd:1` and mounted by PID 1 at
  boot since 2026-10-30 23:55Z. canto's session made it and copied /home
  in; buccina's re-synced it before the boot. The 500 GB's `@home` and
  the files in `@`'s /home (the mount point) were deleted at Joshua's
  word the same day; the generation and boot snapshots of `@` from before
  (`@gen-1`–`3`, `@boot-1`–`2`) still hold that /home until they rotate
  out. NixOS's home (`@home` on the same 2 TB, with `joshua/`) is
  mounted read-only at `/mnt/nixos-home` for now (generation 4), with
  `X-mount.idmap=b:1000:1:1`: NixOS's uid 1000 reads as `home`, other
  owners as `void`, nothing on disk changes. Next: Joshua copies what he
  picks from it (or the 4 TB's backups) into /home. Generation 5 added
  `DBUS_SYSTEM_BUS_ADDRESS` to `host:local.env`, as the desk profile now has.
- **BAR1 is 256 MiB** (`0x7fe0000000`, Resizable BAR off in the firmware;
  BAR3 follows it at `0x7ff0000000`). A dma-buf a process maps goes through
  it. On 2026-12-07 the picture froze twice (10:03 and 10:29 MST) while
  Chromium renderers mapped video frames: `nvidia-drm` logged `caller
  __nv_drm_gem_nvkms_map … mapping multiple BARs` (its glue ioremaps
  whatever address RM returns for the buffer's size, with no check against
  the BAR's end), then `Failed to map NvKmsKapiMemory`, and the first time
  Xid 31 on four processes with an IOMMU fault at `0x42c2c2c2c200`, pixel
  bytes where a page table was. Only a reboot cleared it. NVIDIA tracks
  BAR1 running out as bug 5762513 (forum thread 353598) with no fixed
  driver through 620.70.06, and advises Resizable BAR. Sola's browser runs
  CEF with `disable-gpu-memory-buffer-video-frames` since that day, so its
  renderers map none; Steam's and Battle.net's CEF still may. `svc:kmsg`
  (`dmesg --follow --time-format iso`, made by hand 2026-11-21) lost the
  first fault's lines to copies of one line within five minutes: this
  machine's PID 1 is from before R92. Joshua's answers, 2026-12-14:
  Resizable BAR goes on in the firmware, which is his to set (the card
  offers BAR1 up to 32 GB, `resource1_resize` `ffc0`; the board is an ASUS
  ProArt X570-CREATOR WIFI, BIOS 1505, booted by UEFI with BAR1 already
  above 4 GB); `pkg:nvidia` refuses such a map (R95) and PID 1 keeps the
  kernel's log (R96), both in releases this machine has not taken, and
  its update is "not yet". When it runs R96, `svc:kmsg` goes. R95's check
  has run on no NVIDIA card: try it here first (map dumb buffers until
  BAR1 is full; the kernel's log then says `Refusing to map`).
- **GPU (R34):** NVIDIA 595.104.02 (`pkg:nvidia` `48b78914`, a recipe in
  the `desk` profile) with GSP off (`NVreg_EnableGpuFirmware=0`, in
  `host:local.module_options`), capped by `svc:gpu-power` at 250 W with
  the core clock locked to 210–1500 MHz, as NixOS ran it after repeated
  Xid 79 ("fallen off the bus") crashes; `svc:gpu-power` runs once per
  boot and exits 0, so it shows `stopped`. The kernel has no other
  display driver (no simpledrm, efifb or nouveau), so without
  `pkg:nvidia` the screen stays dark. The desk draws on the card
  through libglvnd, NVIDIA's GBM backend and its Vulkan driver (R41);
  the monitor is a Dell U4025QW on DP-2, and its speakers (the card's
  DP audio) were NixOS's default sink.
- **Board (R41):** fans on the NCT6798D (`nct6775`, loaded by
  `svc:fan-curve`), temperatures from ASUS's EC (`asus_ec_sensors`, by
  DMI alias). NixOS's fancontrol ramps fans 1–5 and 7 from PWM 100 at a
  T_Sensor (the loop) of 32 °C to 255 at 42 °C; `svc:fan-curve` does the
  same every 5 s and gives the fans back to the board when stopped.
- **Bluetooth:** the AX210's (`btintel`, `ibt-0041-0041`). Paired on
  NixOS: an Xbox Wireless Controller (`68:6C:E6:31:87:67`) and Sony
  WH-CH520 headphones (`14:06:A7:0E:A5:DA`); Oath's BlueZ has its own
  pairings, so each pairs again; NixOS's are in
  `nixos-root/var/lib/bluetooth`.
- **Overlay:** [novus.json](novus.json): hostname, Mountain time, the
  GPU settings, the fan curve, `/home` on the 2 TB's `@oath-home`
  (`/mnt/nixos-home` is temporary, not in it).
- **Oath on it:** installed 2026-10-30 by `oath install 21385X801116
  --confirm` from the stick: desk output `cf238ebe3360` (never published)
  at generation 0, with no `/oath/output.json` (R45 makes installs write
  one). Joshua's `sudo oath update --confirm` then moved it to the older
  published `fed6fb141a5e` (generation 1, 22:39Z), whose PID 1 has no
  `@home`. At 23:54Z buccina updated it to `86dd0d999ce4` (generation 2:
  `pkg:oath`, `pkg:rivulet`), set /home (generation 3) and rebooted it.
  On 2026-10-31 at 01:45Z it took `c40249fd9724` (generation 6: Sola
  `25f2be60`), its `svc:sola-kvm` became the server (generation 7), and
  it rebooted: PID 1 the output's, in sync, 21 services, the desk on the
  card. The same night (2026-10-31, from buccina, at Joshua's word) it
  built the recipes `pkg:claude-code` 2.1.292 (generation 8) and
  `pkg:grok-build` 1.0.70 (9), and took `pkg:node` 26.13.0 (10),
  `pkg:gh` 2.103.3 (11) and `pkg:cf` 1.0.0-beta.26 (12) from the origin
  by hash (R46); none restarted the desk. `gh` and `cf` are not signed
  in. Its Sola session built `plan:steam` (`e51b70b4…`, to the pin
  `1dfe7cf2…`) and made `pkg:steam` present (generation 13). Later on
  2026-10-31 it took Release A (`940c5d970175`, keeping its Sola pins),
  then Release B (`dd0f847aa9c9`, generation 25: Sola master `92815a65`
  split) and `svc:sola-sessions` (26); only `sola-bus` and `sola-call`
  restarted. `oath build plan:sola-<app>` had left the ten app objects
  absent, so Sola's session removed them before the update (now the update
  makes such a package present, R47). On 2026-11-01 (Sola's session) it
  updated to `3c4a23053b7a` (generation 37: Linux 7.3.1, CEF 156.0.15,
  expat's CVE patches) with `--keep` on its 13 Sola packages, took a Sola
  overlay from master@9e448fbd (`pkg:sola` `70f8c566f1f3`, `sola-browser`
  `19f362d85958`, `sola-design` `6849b21745f1`, every app; the code of
  c1bde1c4, built locally) and rebooted at Joshua's word. Since then a Sola
  overlay from its light-mode commits, now on master (the code of 8022d965,
  built locally: `pkg:sola` `5e077a2a695b`), and `keep_children` on
  `svc:sola-session` by hand (generation 40). An update swaps the overlay for
  the release's pins; `--keep` must take all 15 or none (the bus's Tab
  payload changed). Joshua took `ab9ff2a9213f` (generation 89) and then `f6011e8a6d9a`, and it booted
  2026-11-06 01:54Z; Sola's session removed `pkg:sola-build` (generation 90). On 2026-11-07, at
  Joshua's word, `sudo oath update --confirm --reboot --keep pkg:sola-browser` took it to desk
  `6c8d38bd54c4` (R72, R73; generation 97): its Sola pins are master@0c99a6a5's, which holds the
  overlays it ran (next@45d19f15, next@7545d519), but not `pkg:sola-browser` `2e210093af88` from
  next@33d869a8 (the wheel no longer zooms), kept as an overlay with its `pkg:cef` need moved to
  156.0.26. Generation 98 put its own key, `oath@novus` (`~/.config/oath/sign_ed25519`, made by Sola's
  session), in `host:local.publishers` beside buccina's; since generation 131 (Joshua, 2026-11-10) as `names="*"`, any package's head. Sola's publish of
  2026-11-10 01:44Z applied its heads here: all 17 Sola packages from master@cf0e2d40 (`pkg:sola`
  `90ca782c6acc`, the new `pkg:sola-kvm` `0e0a8d721a46`, `pkg:sola-browser` `58281b23ab33`), which the
  `desk` profile pins, so `pkg:sola-browser` is no longer an overlay.
  **Running now** (read 2026-11-21): desk `cd27b297c381`, taken 2026-11-21 at Joshua's word by
  `sudo oath update --confirm` with `--keep` for each of Sola's 18 packages, overlays from
  `next@301dfd1c` (generation 195, no reboot; codex, cloudflared, llama-cpp and vim moved). It put
  `/etc/egl` in place: the 2026-11-19 update to `319b03c43be0` ran `42a8028ae7bf`'s `oath`, from
  before R89, which left it out, so from the 2026-11-21 boot (generation 193) NVIDIA's EGL had no
  GBM or X platforms and Proton games ran at about 2 fps under Xwayland on Mesa (fixed for later
  ROOT_FILES in `d5200b9`); rivulet aborted on 2026-11-22 at 17:02Z (SIGABRT, its log rotated away by the restart's flood, no NVIDIA error in the kernel log), and the Xwayland PID 1 restarted with it loads NVIDIA's GBM and X EGL platforms; at 17:08Z rivulet cut off `sola-river` as unresponsive, which spun on its dead connection (one line at about 270 KiB/s, blocked on its log pipe) until a reboot at 17:18Z, the same generation (R92 is PID 1's side of it, Sola fixes `sola-river`). Generation 196: `pkg:claude-code` 2.1.323 `a198de245f8b` from
  master@24ea158, built here (`oath build plan:claude-code`), an overlay until a release pins it.
  Generation 234 (2026-12-16, Joshua's word, no reboot): `pkg:antigravity-cli` 1.5.31
  `sha256-07aadd2a8436` (`agy`) from `master@9db7e36d`, filed and built locally to the pin
  (replacing 1.5.10 `2b87d7de93ed` of generation 207); overlay over release `93aba65ec2a4` until
  `oath update` takes `4097fe10dd2e`; `agy --version` prints `1.5.31`.
  Generation 250 (2026-12-24, Joshua's word, no reboot): `pkg:ffmpeg` 9.1 (`sha256-650b0834134b`)
  via `sudo oath add ffmpeg`. Generation 251 (2026-12-26, Joshua's word, no reboot): `pkg:writ`
  `sha256-e709eac3c548` from `master@23dcdcfd` (`--no-box`, R99; remote providers OpenRouter +
  Gab AI, R100) from its head (signed by `oath@buccina`, recorded via `oath update --record`).
  Generation 253 (2026-12-26, Joshua's word, no reboot): `pkg:codex` 0.180.0
  `sha256-2049a56c0fe2` from `master@9e6bd972`, filed and built locally from its recipe
  (7-day age gate waived by Joshua; Sigstore-verified); `codex --version` prints `codex-cli 0.180.0`.
  **Running now** (2026-12-30, Joshua's word): desk `8f2f4c367f64` (commit `69f0d00d`, generation
  259, taken by `sudo oath update --confirm --keep pkg:sola --keep pkg:sola-browser` via live R73
  PID 1 re-exec, no reboot, running Linux 7.3.10): moves `pkg:oath` to `sha256-09a693541baf`
  (PID 1 opens `/dev/video0` and `/dev/video1` to `root:home 0660` immediately on take-over,
  keeping `/dev/media0` `root:root 0600`) and `pkg:rsync` to `sha256-4a8fd8978cec`; keeps R101
  zram swap (`host:local.zram` `"auto"`, 16 GiB zstd `/dev/zram0`), `CONFIG_PSI` /
  `CONFIG_LRU_GEN`, `svc:oom`, NVIDIA sleep preflight, R95 (`pkg:nvidia` `sha256-bd7e3935902f`),
  R96 (`oath logs kernel`), R97, and `pkg:claude-code` `sha256-7029efc95e1a`; preserves overlays
  `pkg:sola` `sha256-5c2451f38e45` and `pkg:sola-browser` `sha256-88f836367ef9` (`next@900fd6ee`).
  Hand-made `svc:kmsg` is still present and can now be removed since PID 1 runs R96.
  Generation 261 (2026-12-30, Joshua's word, no reboot): `pkg:llama-cpp` `b13660`
  (`sha256-1d1cd14e5ebd`) and `pkg:writ` (`sha256-48d22eaf892f`, `--draft` / `--no-draft` DFlash-2
  support) from `master@e676c84f` (heads signed by `oath@buccina`, recorded via
  `oath update --record`). `~/.local/share/writ/models/` also holds
  `Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf` (15.69 GB, sha256 `ded20b3bb3e9…`) and
  `dflash-Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf` (1.88 GB, sha256 `f60ab6dee108…`), beside the
  existing Qwen models. Live test (2026-12-31): Glimmer 1.5 alone at `--context 32768 --cpu-moe 0`
  (`--gpu-share 90`) loaded in 8 s using `14,961 MiB` VRAM, generated at `39.6 tok/s` (`201 tok/s`
  warm prompt eval), and made well-formed tool calls (`writ ask --tool`). With DFlash-2 enabled it
  needs `~17.4 GiB` total (weights + draft KV/compute) and OOM'd at `7.5 GiB` desktop VRAM (`16.7 GiB`
  free); `~/.config/writ/local.json` is set to Glimmer 1.5 (`--no-draft`, 32k context).
  Before it, desk `42a8028ae7bf` (2026-11-12), generation 165; generations 157–159 that night applied `pkg:sola-projects`, `pkg:bun` and
  `pkg:sola-terminal`. Oath's agent sessions run in its checkout since 2026-11-12 (R39 as
  amended); builds and publishing stay on buccina. On 2026-11-15, at Joshua's word, two overlays
  for the drop-down terminal over a fullscreen game: `pkg:sola` `726866d18ddf` from
  next@a8192517 (Sola's session), then `pkg:rivulet` `ae3ea11c0706` from master@dc481d40
  (generation 164, a plain apply that restarted the desk). rivulet's pack is its head since
  2026-11-16 (published from buccina), so `oath get` calls it an overlay only until `sudo oath
  update --record --confirm` here, which waits on Joshua's word (R32); `pkg:sola` has no head, and
  `oath update` replaces it. On 2026-11-16, at Joshua's word (R91), `pkg:libclang` `f81b2c945f17`
  from master@ae1190c9 (built on buccina), by `oath store`, `oath new` and a plain apply
  (generation 165): a build pack for Sola's Signal spike, in no profile and with no head yet.
  `host:local.seat_hid` (R71) is `["3554:f510"]`, the LAMZU 4K receiver, at Joshua's word (generation 99, 2026-11-07): its vendor channel `/dev/hidraw5` is `root:home 0660`, its mouse and keyboard channels (`hidraw3`, `hidraw6`) stay root's. `pkg:lzo` removed by hand at Joshua's word (generation 67). `pkg:certs` `sha256-eea759cd350d` and `pkg:cloudflared` `sha256-b0e034a2f347`, from master@b099589, added by hand at Joshua's word (generation 68, 2026-11-03); neither is in the profile. `pkg:llama-cpp` b11960 (`sha256-0908155920628b60`, from master@cf2448e) and `pkg:writ` 0.1.0 (`sha256-0fcb55acfa02`, from master@5c4bce3, fetched from the origin, generation 88, 2026-11-05), overlays in no profile, added at Joshua's word; testing may use up to half the GPU (R66). No `svc:llama` and no server left running: `writ` is the session on a terminal (R69), which loads ISTA's Qwen3.8 27B `IQ3_XXS-mtp` with MTP drafting on (`--mtp`; Joshua's choice, 2026-11-05; sha256 `63f29a2189a6` as Hugging Face lists it), from `~/.local/share/writ/models`, the only model there, as `work` at a 40% share when a prompt needs it (R68; `~/.config/writ/local.json`), and `/llama stop` frees it. It holds 12.5 GiB; the first prompt after a load waits about 80–100 s, and then it answers at 20–25 tokens/s. The other trial files and Qwen3.5 9B, 65 GB, were deleted at Joshua's word the same day. No OpenRouter key yet (`writ key`).
- **Blender (R94):** `pkg:blender` 5.3.0 (`sha256-b343a94d0a1f…`) from its head, by
  `sudo oath add blender` on 2026-12-04 at Joshua's word (generation 216). That day it
  opened a window on `wayland-1` with no X display named, drew through Vulkan on the
  RTX 3090 Ti (NVIDIA 595.104.02), rendered the viewport and an EEVEE frame, and Cycles
  rendered through both CUDA and OptiX. OpenImageDenoise's CUDA device finds
  `libcuda.so.1` in `/lib`; denoising on the GPU was not timed against the CPU.
- **Steam (R29):** Valve's 64-bit client (publicbeta, steamrt64) since
  2026-10-31, its webhelper on ANGLE over NVIDIA's GL 4.5; Joshua signs
  in; no game run yet. `pkg:nvidia` `b9d52386…` (DLSS's DLLs, the
  32-bit GBM backend) and `pkg:mesa-i386` `bff1d8ec…` are in the
  published `bafa2d030a0a`, not here yet.
- **KVM (R44):** `svc:sola-kvm` runs `sola-kvm server`, capturing through
  rivulet (no `/dev/input`), with NixOS's `~/.config/sola-kvm/config.toml`
  (canto 10.0.0.3:4242 to the right, bottom-aligned, 1920×1080 beside
  5120×2160). Paired with canto by hand through buccina on 2026-10-31:
  novus's key `0050bb7e…`, canto's `eeeb2d40…`; the link and the
  clipboard channel came up. Ctrl+Alt+Esc brings the cursor home.
- **SSH:** `ssh:local` has buccina's, canto's and `root@hub`'s keys.
  `home` has an ed25519 key (`/home/.ssh/id_ed25519`, `home@novus`, made
  2026-10-30) that buccina's `ssh:local` lists (2026-10-31, Joshua), so
  `ssh buccina` logs in (the local DNS names it; its host key is pinned
  in `~/.ssh/known_hosts` by name and address); `~/.ssh/config` names
  10.0.0.3 for `canto`; `ssh dulcia` works by the local DNS, its host key
  pinned in `~/.ssh/known_hosts` (2026-11-06). Both live in `/home`, outside the catalog. buccina reaches it with
  `ssh novus`: its `~/.ssh/known_hosts` and `build/novus-oath.known_hosts` hold the
  host key the install printed, ending `Suecii`. canto's
  `~/.ssh/novus-oath.known_hosts` still has the old stick's key.
- **The stick:** Joshua's Samsung Type-C 128 GB (`090c:1000`, serial
  `0354422110003481`), rewritten 2026-11-12 by `cargo make install --local`
  from buccina with `base` release `c1d413829997` and
  [aulos.json](aulos.json): hostname `aulos`, Mountain time, buccina's and
  novus's SSH keys. It installed aulos ([aulos.md](aulos.md)) and boots as
  `aulos` on any machine. Before it, it held desk output `06e0194eb4f3`,
  which installed koeurax; on koeurax's ASUS board it boots from the
  firmware's menu (F8) from a back-panel port, since behind the keyboard's
  USB 2.0 hub it resets four times and never becomes a disk.
