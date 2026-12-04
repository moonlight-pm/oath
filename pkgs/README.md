# pkgs/

Every package that ships in Oath is built from source here (R7 in
[../docs/decisions.md](../docs/decisions.md)), except a pack a seed
profile pins by hash from elsewhere (R28): its owner builds and
publishes it, and it has no directory here (Sola's, in `desk`).

| File | What |
|------|------|
| `<name>/pkg.toml` | version, licence (SPDX), description, upstream sources pinned by sha256 or a `tree` of this repo, the packs it builds with (`build`) and needs at runtime (`run`) |
| `<name>/build.sh` | the build, run by `oath build` in the sandbox: no network, nothing from the build host, only the declared packs |
| `<name>/*` (other files and directories) | configs and patches; the plan sees them under `$FILES` |
| `<name>/<name>.plan` | generated: the exact plan that was built (source pack and every build pack pinned by hash) |
| `lock.json` | what each name resolves to: version, licence, how it was built, plan hash, product hash |
| `keys/<key>.asc` | one upstream's OpenPGP signing key, armored, with where it came from in its `Comment:` |
| `keys/sigstore.json` | Sigstore's trusted root (Fulcio CAs, Rekor keys), verbatim from `sigstore/root-signing` (`targets/trusted_root.json`) |
| `bootstrap.sh`, `bootstrap.nix` | stage 0 and stage 1 on the build host |

## Go programs (R49)

`build = ["go"]`, and `run = ["certs"]` for the CA roots. `pkgs/go-modules.sh
[--cgo] [--tags '…'] <name> <go package>...` pins the go.mod and zip files the go command reads, from
proxy.golang.org, after the line `# Modules, from pkgs/go-modules.sh:` in
`pkg.toml`; run it again after a new release's pin. Where a package has other
sources, the Go release is the last before that line and its patches are in
`patches/go/`; a release with no `go.mod` builds from `<name>/go.mod`. The build reads them through
`GOPROXY=file://$SRC/gomod`, and `go-components` writes `components.json` from
the binary, so advisories cover each linked module. A `replace` by version is pinned
like any other module, and one by path stops the script. A module pinned behind its
fix goes in `<name>/go-updates.txt`, with the CVE beside it; the script takes
it with `go get` and writes `<name>/go.mod` and `go.sum`, which the build copies
over the release's. Drop a line once the release has caught up.

## Before adding a package (R57)

In order: what Oath ships; our own small code in `apps/`; a compiled, signed project
with few dependencies; a large tree last. Say what the cheaper route was and why it
lost. Whatever comes in passes [specs/intake.md](../docs/specs/intake.md):
`--fetch` records it in `intake/<name>.txt` and stops a version under a week old
(`age_because` in `audit.toml` names the advisory for a fix), and a new name or npm
publisher, until `intake/approved.txt`, a person's file, says so; every module of a
new package is a new name. Everything that moved or is new needs a line in `reviews.txt`; `--review <name>` writes what to read.

## Tarballs against tags (R54)

`cargo make pkgs --fetch <name>`, the step for any new pin, sets the tarball
against the git tag that `repo` and `tag` in `audit.toml` name, and writes
`tags/<name>.txt`. Commit it with the pin, and read its diff. A file in the tarball
alone is looked up in the histories of gnulib, GNU config, automake, autoconf,
libtool and gettext, and counted under `from` if it is there, byte for byte; a new
`adds` line is one no repository vouches for, which is where xz's backdoor was. Files in both that differ must be read, and `differs_because` in
`audit.toml` says why; a test fails until it does. `compare_repo` and `compare_tag`
name the tree where `repo` and `tag` are not set; a new package needs them, or
`no_compare` and why. `tag_dir` and `tar_dir` name a tree in a subdirectory. Files
a release bundles from a submodule are counted, not compared (`submodule <path> <n>`).
`compare_files` is for sources that are single files, each to be found in the tag's
tree, and `compare_key` checks that tag's signature (firmware).

## Signatures

Every `[[source]]` either names its upstream's signature or says why it
has none:

```toml
[[source]]
url = "https://ftp.gnu.org/gnu/m4/m4-1.4.21.tar.xz"
sha256 = "f25c…"
sig = "https://ftp.gnu.org/gnu/m4/m4-1.4.21.tar.xz.sig"
key = "m4"                 # pkgs/keys/m4.asc
```

- `decompress = "xz"`: the signature is over the uncompressed file
  (kernel.org's `.tar.sign`).
- `sums = "<url>"`: the signature is over a `sha256sum` list, which
  must name the file with its `sha256` (CMake), or over a JSON release
  manifest whose `platforms.<p>` names it as `binary` with its
  `checksum` (Claude Code).
- `sigstore = "<url>"`, `identity = "<email or URI>"`,
  `issuer = "<OIDC issuer>"`: an upstream that signs only with
  Sigstore (Python). The bundle's certificate must chain to a Fulcio CA
  in `keys/sigstore.json` and name that identity and issuer, its key
  must have signed the pinned sha256, and Rekor's key must have signed
  the log entry (made while the certificate was valid) and the
  checkpoint its inclusion proof leads to.
- `git = "<repository>"`, `tag = "<name>"`, `key = "<key>"`: an upstream that
  signs its git tag and not its tarball (bubblewrap). The tag's signature must check
  out and name this tag, and the tarball must be the tag's tree, file for file.
  `keys/<key>.pub` holds SSH keys, for a tag signed with one.
- `unsigned = "<why>"`: no signature to check. A package-level
  `unsigned` covers all of its sources that have no `sig` (firmware).
- `tree = "apps/<dir>"` (package level): first-party source from this
  repository, not an upstream's. What git tracks or would add there
  goes into the source pack as `src/<dir>/`, so ignored build output
  stays out; the manifest names the tree and the commit.
- `recipe = "<why>"` (package level): the licence does not allow
  redistribution, so the package is a recipe (R23): images and origins
  carry its plan, never its pack, and each machine fetches the one
  `[[source]]` itself and builds it (`oath build plan:<name>`). The
  source pack is that file alone (`src/<file>`, not executable), as a
  machine's fetch makes it; `build` is not prefixed with the base packs
  and may name any locked pack, which a machine that lacks it fetches
  from its origins before building (R35); there are no other files. A
  profile names `pkg:<name>` and `pkg:<name>-src` absent and
  `plan:<name>`; the image fills in their pins (`pkgs/claude-code`).

Every fetch checks the sha256 pin, then the signature (cached under
`build/fetch/sig/`). A key file holds exactly the key that signs the
pinned release, exported minimal from the upstream's own published
key where there is one, else from keyserver.ubuntu.com. To bump a
version, change `url`, `sha256` and `sig` together. If the new release
is signed by a different key, the fetch fails and names that key. The key
goes in `keys/<key>.asc` when the upstream's own site or repository names
its fingerprint, and an agent may do that (R67); a signer the upstream does
not name stops the pin until a person has looked.
A Sigstore identity is pinned the same way: a release signed by
someone else fails and names who signed it. `cargo make pkgs --list`
shows each package's keys or Sigstore identities and its unsigned
sources.

## Bootstrap

`cargo make bootstrap` (hours) builds the toolchain from the pinned
(and signature-checked) sources in `gcc/pkg.toml` and `glibc/pkg.toml`,
and the base tools from their own (R17, R18 in
[../docs/decisions.md](../docs/decisions.md)):

1. **Stage 0**, with the build host's gcc (`nix-shell bootstrap.nix`
   on NixOS; `/bin` on an Oath machine, where stage 1 is still a cross
   build: its build triple is named `x86_64-unknown-linux-gnu`):
   a cross toolchain for `x86_64-oath-linux-gnu`: binutils, a C-only
   GCC, the Linux UAPI headers, glibc, then the whole GCC (C, C++,
   shared libgcc, libstdc++). It starts from an empty prefix every time,
   runs only on the build host and never ships.
2. **Stage 1**, with stage 0: `pkg:gcc` (GCC and binutils for
   `x86_64-pc-linux-gnu`), `pkg:glibc` (stage 0's glibc and headers) and
   the GNU tools: bash, coreutils, sed, grep, gawk, findutils, diffutils,
   patch, tar, gzip, xz, bzip2 and make. These are the base every plan
   builds with (`BASE` in `crates/oath-make/src/pkgs.rs`). The host's
   pkg-config sees nothing during stage 1, so no host library can be
   linked in.

GCC is patched (one define) to name `/lib/ld-linux-x86-64.so.2` as
every program's loader, and glibc installs it there and searches `/lib`;
there is no `/lib64`. `pkg:gcc` reads glibc's headers from
`/oath/store/pkg/glibc/live/include` and finds glibc's startup files and
libraries in `/lib`. After the bootstrap, `gcc/build.sh` and
`glibc/build.sh` rebuild them in the sandbox, and so does each base
tool's own plan.

## Stage 2

`cargo make pkgs [names]` builds packages in dependency order. For each:
fetch and verify the sources; put them (and the package's extra files)
in a `pkg:<name>-src` pack; write `<name>.plan` with the source pack, the
base packs and the packs `build` names, all pinned by hash from
`lock.json`; run `oath build` in the catalog at `~/.local/share/oath`; record the
product in `lock.json`. A package whose plan has not changed is not
rebuilt. With no names, `cargo make pkgs` first rebuilds the base packs
and what they build with (28 packages: the tools, then glibc, then gcc)
round after round until a round builds nothing, at most 5, and then
builds the rest once; after `bootstrap` the first round starts from the
stage-1 seeds. The lock it leaves is settled: every plan names the
products the lock holds. Packages that build each other (glibc and python) use the locked
product of the one asked for, so `cargo make pkgs glibc` builds python
first. `cargo make pkgs --fetch [names]` only fetches and checks
sources.

The sandbox has a `/bin` and a `/lib` link farm of its packs. The
generated script starts with `SRC` (the tarballs), `FILES`, `SOURCES`,
`VERSION`, `JOBS`, `LIVE` (the slot path the pack is used at,
`/oath/store/pkg/<name>/live`), `CC=cc` and friends, and `CPPFLAGS`,
`LDFLAGS` and `PKG_CONFIG_PATH` covering every library pack it builds
with, ahead of whatever a project bundles: one that carries its own copy of a
library Oath ships clears them first (`aws`, `mysql`). Libraries build shared and install under `$LIVE` so their `.pc`
files work in the next sandbox; a package that loads one names it under
`run`, so machines get it too. After each build, every library the
product's programs load (`DT_NEEDED`) must be in its own `lib/`,
glibc's, or a `run` pack's (and what those run with); the build fails
naming the pack that has it. A base pack counts: zstd links liblzma, so
it runs with xz; C++ programs run with gcc (`libstdc++`, `libgcc_s`).
A library only some machines have (a driver's) goes in `[optional]` with
why, `"libcuda.so.1" = "…"`: the file that names it loads only there, and
the package needs no pack for it (`blender`).
Only `<pack>/lib/pkgconfig` is on `PKG_CONFIG_PATH`, so a data-only
pack that installs its `.pc` in `share/pkgconfig` moves it
(wayland-protocols). There is no `/usr`: a Python script meson would run by its
`#!/usr/bin/env` line is made non-executable, so meson runs it with its
own python (libevdev); any other interpreter's `#!` line is rewritten to
its path (xkeyboard-config's perl). Python modules for a build are
packs with `lib/python/<module>` that the build puts on `PYTHONPATH`
(Mesa). Write the result to `/out`. A product
must not name its compiler's store path (`/oath/store/pkg/gcc/<hash>`),
or it changes with every `pkg:gcc`: strip debug info from anything built
with `-g` (python does). Nor may it depend on the builder: the sandbox's
host name is always `build`, a recorded time comes from the source
(nspr), a key is fixed (nss's `.chk` files), and a configure probe of
the builder's kernel is pinned (gnulib's fstatat in coreutils and
findutils), so another builder makes the same product.

`cef/` is Chromium and CEF from source (R40), built by the toolchain
Chromium's own DEPS pins (its Clang, lld, Rust and node, as more
sources), against Oath's glibc and libraries through Chromium's unbundle
toolchain; `build.sh` says how and why each GN argument is set. A build
takes hours.

`rust/` is the vendor's Rust release rather than a source build: its
tarballs are the pinned sources, and its plan points the vendor's
binaries at `/lib`'s loader (they name `/lib64/…`). It builds the Oath
binaries, which are not a directory here: `cargo make build` (or `cargo
make pkgs oath`) packs this tree and every crate in `Cargo.lock` into
`pkg:oath-src` and builds `pkg:oath` with
`crates/oath-make/src/oath-pkg.sh`: static, against glibc's `libc.a`,
linked by `pkg:gcc`. That product follows the tree and is not in the
lock. `kexec` is static too: the installer runs it on the machine being
replaced, whatever its libc.

`node/` is the vendor's Node.js release, pointed at `/lib`'s loader the
same way. A program from npm (`cf/`) is a pack with its own tree (R46):
each tarball npm resolves it to is a `[[source]]` (`file =
"npm/<scope>/<name>-<version>.tgz"`), `build.sh` unpacks them flat into
`libexec/<name>/node_modules` with no npm and no install scripts and
names every one in `components.json`, and `bin/<name>` runs it with
`pkg:node`. A new version is a new set of pins, each checked against
npm's registry signature when it is pinned.

A pack's `lib/` is linked into `/lib` entry by entry, except `pkgconfig`, so
only one pack can have a `lib/cmake`: a build deletes its CMake package, or
moves it to `share/cmake` if another package builds against it (Qt, cmark).

`cargo make pkgs --list` shows every package, its licence and its pins;
`cargo make pkgs --stale`, each one built against something the lock has since
replaced.
`cargo make build` packs the image from the products in `lock.json`:
the profile's packages, and the kernel and its modules from
`pkg:linux` (`linux/`: the fragment and `patches/`).
