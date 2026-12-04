# apps/ — first-party programs that ship as `pkg:*`

We wrote these. They are not the OS control plane (`crates/`), not
patched upstream (`forks/`), and not borrowed prebuilts (`image/`).

Each directory is the store tree for `pkg:<name>`:

```
apps/<name>/bin/<name>  →  /oath/store/pkg/<name>/<hash>/bin/<name>
```

That layout **is** the pack. Oath does not ship a recipe language;
authors produce this tree however they want. Realization id is
SHA-256 of `oath-tree-v1`; store is `/oath/store/pkg/<name>/<hash>/`;
pin on `desired.hash`. Host cache:

```
cargo make store --name hello --from apps/hello --tar
cargo make publish --dest <dir>
```

writes `~/.local/share/oath/store/pkg/hello/<hash>/` and an optional `.tar`,
then copies the tars into an origin tree at `<dir>` (without `--dest`,
publish uploads to the default origin, R25).

Optional, next to `bin/`:

```
apps/<name>/libexec/oath-backup-quiesce
apps/<name>/libexec/oath-backup-thaw
```

`/lib/oath/backup-send` runs those executables on present packs
around its snapshot. No hook is the default (crash-consistent).

| Path | Catalog | Notes |
|------|---------|--------|
| `hello/` | `pkg:hello` | example pack tree for `cargo make store` (not in the image) |
| `hello-src/` | `pkg:hello-src` | C source for the compile plan (`apps/hello.plan`) |
| `hello.plan` | `plan:hello` | compile `hello.c` with `pkg:gcc`, `pkg:glibc`, `pkg:bash`, `pkg:coreutils` and what they run with |
| `reloc-src/` | `pkg:reloc-src` | upstream prefix tree for the relocate plan |
| `reloc.plan` | `plan:reloc` | relocate `hello-1.0/hello` into `/out/bin/reloc` |
| `rivulet/` | `pkg:rivulet` (`pkgs/rivulet`) | the compositor: River 0.4.5 ported to C (R19); see [rivulet/README.md](rivulet/README.md) |
| `keyring/` | `pkg:keyring` (`pkgs/keyring`) | Freedesktop Secret Service (`org.freedesktop.secrets`) daemon and CLI, always unlocked, stored in a 0600 file; C11 on `pkg:glib` and `pkg:openssl` (R93); see [keyring/README.md](keyring/README.md) |
| `cell/` | `pkg:cell` | run a container image over `crun` and `pasta`, Go's standard library only (R59); source, built by `pkgs/cell` |
| `route/` | `pkg:route` | an HTTP router by host and path, Go's standard library only (R59); source, built by `pkgs/route` |
| `writ/` | `pkg:writ` | the coding agent, Rust's standard library only (R64); so far its box, `writ check` and `writ run`, a local model in a box, on the CPU or a GPU, `writ use local`, `writ llama` and `writ ask`, as `work` (R65, R66, R68), a model on OpenRouter, `writ key` and `writ use openrouter` (R70), and the agent, `writ` on a terminal or `writ do` in a script, with its writes held for `diff`, `apply` and `undo`; see [docs/specs/writ.md](../docs/specs/writ.md) |
| `fetchme/` | `pkg:fetchme` | single-file payload the harness serves; fetch cases make `pkg:fetchme` with `url` `http://10.0.2.2:18765/fetchme` |

The pins in `hello.plan` and `reloc.plan` name products in
`pkgs/lock.json` (as of 2026-11-10); re-pin them when those change.
Build them on the build host with `cargo make store` for the source
pack, then `oath --root ~/.local/share/oath build --file apps/hello.plan`.
