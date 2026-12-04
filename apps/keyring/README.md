# keyring

A minimal, always-unlocked Freedesktop Secret Service (`org.freedesktop.secrets`)
D-Bus daemon and CLI for Oath (`pkg:keyring`, `svc:keyring`).

Built against libraries the desk already ships (`pkg:glib` for GDBus and atomic
file writes, `pkg:openssl` for DH-1024/HKDF-SHA256/AES-128-CBC session
transport) with zero extra dependencies.

## What it does

- Claims `org.freedesktop.secrets` on the session bus (`DBUS_SESSION_BUS_ADDRESS`).
- Serves `org.freedesktop.Secret.Service`, `Collection`, `Item` and `Session`.
- Exposes the default collection at `/org/freedesktop/secrets/collection/login`
  and its alias at `/org/freedesktop/secrets/aliases/default`.
- Supports both `plain` and `dh-ietf1024-sha256-aes128-cbc-pkcs7` sessions.
- Persists items atomically in a mode `0600` file under
  `$XDG_DATA_HOME/keyring/secrets.ini` (`~/.local/share/keyring/secrets.ini` by
  default, or `OATH_KEYRING_FILE` / `--file`).

## Security model

This daemon is **always unlocked** and stores secrets unencrypted in a `0600`
file inside `/home` (mode `0700`). It exists so programs running as `home`
(such as `agy`, `gh`, or `codex`) can share credentials across sessions over
the standard Linux Secret Service API without prompts, PAM, or a large desktop
stack. It does **not** protect secrets at rest against disk theft or against
other processes running as `home`—the same posture as `~/.ssh/id_ed25519` or
`~/.claude/.credentials.json`.

## Usage

```sh
keyring serve [--file PATH] [--replace]
keyring set [--label LABEL] [--collection NAME|PATH] [--dh] [--value VAL] KEY=VAL...
keyring get [--collection NAME|PATH] [--dh] KEY=VAL...
keyring ls  [--collection NAME|PATH]
keyring rm  [--collection NAME|PATH] KEY=VAL...
```
