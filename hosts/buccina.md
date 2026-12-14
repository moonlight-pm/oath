# buccina

Overwrite this file when facts change; do not append a diary.

- **Hardware:** Dell OptiPlex 5000 Micro. Intel Core i7-12700T (12
  cores, 20 threads), 64 GB. SK hynix PC801 NVMe, 1 TB (`nvme0n1`; GPT:
  512 MiB ESP + btrfs `@`). Intel e1000e Ethernet. No monitor or
  keyboard attached.
- **Boot order:** the reinstall changed the NVMe's partition IDs, and
  the firmware then put an old `--usb` installer stick (`Boot0004`)
  first; on 2026-10-26 `BootOrder` was set to `0000 0004 0001 0002 0003`
  from Oath through efivarfs, and Joshua pulled the stick. `Boot0000` is
  the NVMe's `\EFI\Boot\BootX64.efi`, which is `oath-efi`.
- **Network:** DHCP, 10.0.0.149 (MAC `08:92:04:e3:29:15`, `net0`).
  Reach: `ssh home@10.0.0.149`, host key pinned in `build/known_hosts`.
- **Overlay:** [buccina.json](buccina.json) — hostname and Mountain time.
- **Role:** where Oath work happens (R39, Joshua 2026-10-28; builds
  since 2026-10-26): agent sessions, the checkout, self-host, checks
  and publishing, so canto stays free for Sola R&D and novus is
  Joshua's desk. Claude Code 2.1.292 was built here on 2026-10-28
  (`oath build plan:claude-code`, generation 100: novus's pack); not
  signed in by Joshua on 2026-10-28. Codex 0.164.0 was built here on 2026-11-02
  (`oath build plan:codex`, generation 158), as it ships. Go run by hand uses
  `GOPATH=/home/.local/share/go` (`~/.config/go/env`), not `~/go`. Reach: `ssh home@10.0.0.149`
  (DHCP; Joshua adds it to the local DNS).
- **SSH to and from canto** (Joshua, 2026-10-28): `ssh canto` uses
  `home@buccina` (`/home/.ssh/id_ed25519`, which canto's `ssh:local`
  lists; `~/.ssh/config` names 10.0.0.3, and canto's host key is pinned
  in `~/.ssh/known_hosts`). `ssh:local` here lists `home@canto`
  (generation 101) and `home@novus` (generation 108, 2026-10-31, Joshua)
  beside Joshua's `root@hub` and the Wicket deploy key.
  Agents install, update, reboot and wipe it without asking (Joshua,
  2026-10-26).
- **By hand, 2026-11-09, in no profile (R82):** `pkg:aws` `sha256-df1507709e80…` (generation 185), `pkg:mysql` `sha256-bd37c1e35e2c…` (generation 181), `pkg:postgresql` `sha256-1025492e6e7e…` with `pkg:icu` and `pkg:libxml2` (generation 179), each from `aws-cli@d2e61b0` with its uncommitted work, since merged to master. Neither database has a server running.
- **Heads it took (R72):** `/oath/heads.json` was first written 2026-11-09 by `oath update --record --confirm` (from master's build): the 155 heads it runs; 21 packages run another pin.
- **Heads it publishes (R72):** generation 175 (2026-11-08) applied the 13 packages Minecraft runs with (`prismlauncher`, `jre-21`, the Qt modules, `certs` and the small libraries), from master `24ca3bb` and `57dc661`, because `oath publish` publishes this machine's pin. buccina runs none of them.
- **Running now** (read 2026-12-14): output `e58caf4a1bf4` (the 2026-12-12 audit's
  `desk`: llama.cpp and pango 1.58.3 over Linux 7.3.8, perl 5.44.0, node 26.15.0 and
  dbus 1.16.6 of the nights before), generation 219 with `pkg:ffmpeg` 9.1 from
  its head (the 12-13 run); none of those nights moved sshd, so the runner's own
  keep has not yet met a real probation. Before it `bcd0394c1ee0` (the 2026-12-03 audit's
  second `desk`, from a run started by hand: OpenSSL 4.0.4, Linux 7.3.7, libffi
  3.8.2 over the midnight release's CEF 158.0.6, glibc `556261af` and Qt 6.12.1),
  taken at that run's end: generation 209 (212 since the login-key change below),
  20 packages, every package with a head at it (181), in sync. openssh's pack moved, so it went on probation at 23:31Z and
  was kept from novus 12 s later. Before it `3b83f0b7c66a` (generation 208,
  midnight 12-03, no probation), `700cc1af0210` (generation 207, 12-01) and
  `0884d7aa3781` (generation 206, 11-30, by hand and kept from novus, after
  generations 201 to 205 were undone: each moved sshd's program and nobody ran
  `sudo oath keep`).
- **Kept up to date** (Joshua, 2026-11-30: "keep buccina, at least, always up to
  date. Allow it to reboot at will"): `check/audit/run` ends every run with
  `sudo oath update --confirm --reboot`, whatever the hour. An update that moves
  sshd's program goes on probation, and the runner keeps it itself over `ssh
  home@127.0.0.1` (Joshua, 2026-12-03): `ssh:local` lists `home@buccina`
  (`/home/.ssh/id_ed25519`, generation 210), and `~/.ssh/known_hosts` pins its own
  host key as `127.0.0.1`. Tried that day by dropping a throwaway login key under
  a 90 s probation: kept in 6 s (generation 212).
- **Self-host:** `/home/Projects/Oath`, the working checkout (R39):
  `origin` is `git@github.com:moonlight-pm/oath.git` (novus pushed to
  it until 2026-10-28). Its GitHub key is `/home/.ssh/github_ed25519`
  (`home@buccina (github)`, on Joshua's account as "buccina
  (home@buccina)", 2026-10-28; `~/.ssh/config` names it for
  github.com); git commits as Joshua Kifer. The trial stick's host key
  is in `build/novus-oath.known_hosts`. Scripts and logs:
  `build/selfhost.sh` in tmux session `selfhost`; log
  `build/selfhost.log`, result `build/selfhost-result.txt`. Run 1
  (2026-10-26, `c5615fb`): bootstrap 32 min, `pkgs` 1 h 52 min, 158 of
  163 products as committed. Run 2 (`b34d189`, 2026-10-26 23:43Z to
  02:07Z): the same times, 163 of 163 as committed. Security sweep
  (2026-10-27, `build/buildhost.sh` in tmux `buildhost`, log
  `build/buildhost.log`): `pkgs -j 4` from the committed lock gave the
  162 products novus got; the 135 after the base took 26 min.
- **Publisher (R38):** buccina publishes the outputs machines pull.
  Its signing key is `/home/.config/oath/sign_ed25519` (made
  2026-10-28; public half `oath@buccina`,
  `SHA256:PjyzPel8Vz4kHkbMUpFUEWigcvdJs4uOs71fMxBzF9w`, in the `base`
  profile's `host:local.publishers`). The bucket's write key is
  `/home/.config/oath/origin.env` (mode 600), a copy of novus's token
  "oath-store publish (novus)" (Joshua, 2026-10-28). Published on
  2026-10-28: `3b2d49886ff7` (20:51Z, the first), `1fa3b09a85ca`,
  `0c6eebe617d2` and `e433824d38d0` (22:33Z); on 2026-10-29
  `36de66963ac1` and `c4cd226761d3` (18:14Z, the first whose release
  lists Sola's pins); on 2026-10-30 `fdecb1ec3d68` (01:21Z; R41 and
  R42) and `fed6fb141a5e` (13:58Z; the update builds recipes and
  spares the seat, 63 cases); each after the QEMU cases (61, then 62) and a `cargo make
  update --qemu` from the one machines ran (`--oath-first` for
  `fdecb1ec3d68`, from `c4cd226761d3` and `e433824d38d0`).
