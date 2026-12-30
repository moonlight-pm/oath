# writ

`writ` is Oath's coding agent. A model works on one project from inside
a box with no network, no home and no way to `sudo`, and what it writes
is held in a session until you apply it. The model is a local one served
by `llama-server`, or one on a remote provider (OpenRouter or Gab AI)
that `writ use` names; until then it is the local one, as no remote
model is built in. `writ` runs as `home`.

```
cd ~/hamlet
writ                # type, watch it work, /diff, /apply
```

## Install

`pkg:writ` is on the origin and in no profile. It needs `pkg:bubblewrap`
(which needs `pkg:libcap`) and `pkg:curl`. The `desk` profile has all
three. `base` has `pkg:curl` and `pkg:libcap`, so on a `base` machine
`oath add` takes `pkg:bubblewrap` too:

```
oath ls --origin writ   # writ, and llama-cpp for a local model
sudo oath add writ      # pkg:writ, with pkg:bubblewrap where it is missing
```

Each comes at the newest head a key in `host:local.publishers` may sign
for it, and is applied at once; `oath update` moves each to its newest
head ([Packages](packages.md)). `writ --help` lists the verbs and their
options. A model is one more step: see Local models or Remote providers below.

## A session

`writ` with no verb, on a terminal, is a session on the current
directory, in the terminal's own scrollback: a finished line stays
there, for the terminal's search and copying, and only the rows at the
bottom are redrawn. Off a terminal it prints its usage.

| Flag | Default | |
|------|---------|---|
| `--project DIR` | this directory, or the session's | The project |
| `--session NAME` | a new session, `s` and the time | Name the session, or go on with one |
| `--max-turns N` | 100 | Turns of the model for one prompt |
| `--timeout SECS` | 1800 | For one turn of the model |
| `--no-box` | off | Run tools directly on this host, outside the box, with network access and direct writes (`--no-sandbox` is an alias) |

A session name is letters, digits, `.`, `_` and `-`, and does not start
with `.`.

| Key | |
|-----|---|
| Enter | Send |
| Alt-Enter, Ctrl-J, or `\` before Enter | A new line |
| Up, Down | Earlier prompts |
| Ctrl-C or Esc | Stop what is running |
| Ctrl-T | Show or hide the model's thinking, hidden by default |
| Ctrl-L | Clear the screen |
| Ctrl-D, or Ctrl-C twice on an empty line | Leave |

| Command | |
|---------|---|
| `/diff [--names]` | What this session would change in your tree |
| `/apply [--all] [PATH]` | Take its changes; what runs later waits for its name, or `--all` |
| `/undo` | Take back what `/apply` did |
| `/use` | Which model |
| `/use local [OPTIONS]` | Switch to the local one, and make sure it is loaded |
| `/use openrouter [MODEL] [--budget DOLLARS]` | Switch to OpenRouter (`--list [FILTER]` lists ZDR tool models) |
| `/use gab [MODEL] [--budget CREDITS]` | Switch to Gab AI (`--list [FILTER]` lists tool models) |
| `/llama [start\|stop]` | The local server by hand |
| `/sessions` | Every session, and what each holds |
| `/new` | A new session; this one stays as it is |
| `/help` | These |
| `/quit` | Leave |

A command is one line, a slash and a plain lowercase word, so `/etc/passwd
is wrong` is a prompt. A prompt that starts with `//` sends the rest
with one `/`. A paste is only inserted, so it cannot send itself.

The box starts for a prompt and ends with it. Nothing in it runs while
you read what it held, so `/diff` shows what `/apply` takes, and a
process a model started does not outlast its prompt. One job runs at a
time. `/help` and `/quit` act at once; any other command sent while one
runs goes back on the input line, to send again when it stops. A prompt
sent while one runs waits its turn. Ctrl-C or Esc ends the request, or
kills the box if a command is running. What the model had said stays in
the conversation, marked as interrupted.

Everything a model or a command prints passes through one cleaner:
control bytes and invisible characters show as text, such as `^[` and
`⟨U+202E⟩`, so neither can move the cursor or set the title. A model's
prose has no colour, and `writ`'s own lines do, such as the green tick
beside a tool call that worked.

The status row gives the session, the project, what is held, the share
of the context used, what the session has spent, who ran the last turn
and the model. On the way out `writ` says what is held and how to go on.
`writ --session NAME` goes on, and only one `writ` can have a session
open. While a session runs, stderr goes to `stderr` in its directory. A
session with no prompts leaves nothing behind.

## writ do and writ ask

`writ do [OPTIONS] PROMPT` runs one prompt until the model stops, for
scripts. It takes `--project`, `--session`, `--max-turns`, `--timeout`
and `--no-box` as above, and `--thinking` to print the model's thinking
too. The model's text goes to stdout. `[ok]`, `[no]`, `[usage]` and
`[writ]` lines go to stderr, and then what is held and the session's
name. It exits 0 when the model finished, 1 when it was stopped and 2
for an error before it began.

```
writ do --session fix1 'cargo test fails in parse; find out why and fix it'
writ diff fix1
writ apply fix1
writ do --session fix1 'add a test for it'
```

`writ ask [OPTIONS] PROMPT` sends one request to the model in use and
runs nothing. It belongs to no session, so no budget applies. It exits
1 if the turn ended badly, such as at its token limit.

| Flag | Default | |
|------|---------|---|
| `--tool` | off | Offer one tool, `read_file`, and report the call the model makes |
| `--max-tokens N` | 1024 | |
| `--timeout SECS` | 600 | |
| `--record FILE` | | Keep the stream's bytes |
| `--replay FILE` | | Read a recorded stream instead of asking |

## What the model can do

Six tools, each run by a server inside the box. A call to any other name
is refused without reaching it. No path is checked: the box decides what
a path can reach.

| Tool | |
|------|---|
| `read` | A text file, in windows of at most 2,000 lines or 24 KiB. A file over 64 MiB is not read |
| `edit` | Replace one piece of a file, which must appear exactly once. An exact match first, then whole lines, ignoring look-alike characters, then trailing whitespace, then indentation |
| `write` | Create a file, or replace one it has read |
| `grep` | Search with an extended regular expression, skipping `.git`, `target` and `node_modules` |
| `glob` | Find files by name |
| `shell` | Run a command with `/bin/sh` in the project. 120 seconds by default, at most 600. Output past the first and last 8 KiB goes to a file in the box's `/tmp`, and the answer names it |

A file must be read before it is edited or replaced. `oath` is in the
box: it prints its guide there, and `oath get` and `oath ls` work. A
write such as `oath set` fails, as `/oath` is read-only.

At a session's first prompt, the box reads the project's `AGENTS.md`,
or `CLAUDE.md` if there is none, up to 16 KiB, and the model is given it
labelled as notes that grant nothing.

A prompt ends when the model stops calling tools. If it stops without a
word, with its last command failed, or with changes it has run nothing
to check, it is told so, at most twice, and goes on. The prompt is
stopped if the model stops without a word after that, at its turn limit,
at its fourth turn that could not be used (out of tokens, or a malformed
call), at the fifth identical call with no `edit` or `write` that worked,
no `shell` that ran and no old answers masked between them (the model is
warned at the third), when a stream or the box fails, when a content
filter ends a turn, or when the context is 90% full with nothing left to
mask. A `shell` that ran clears the count of identical calls whatever it
exited with, so a repeated `shell` runs to the turn limit.

Old tool answers are masked at the lower of 60% of the context or
150,000 tokens. A turn may use up to 8,192 tokens on a local model, and
up to 32,768 on OpenRouter where its routes allow.

## The box

A box is `/bin/bwrap`, then `writ`'s own second stage. Any failure stops
it before a command runs.

What it has:

- Read-only: `/bin`, `/sbin`, `/lib`, `/oath/store`, `writ`'s own binary
  at `/writ`, and where they exist `/lib32`, `/oath/INDEX.md`,
  `/oath/objects`, `/oath/schema`, `/oath/status`, `/oath/output.json`,
  `/etc/passwd`, `/etc/group`, `/etc/nsswitch.conf`, `/etc/shells`,
  `/etc/hosts` and `/var/empty`.
- An empty 4 GiB tmpfs for home and another for `/tmp`, with `/proc` and
  a small `/dev`.
- `~/.cargo/registry` and `~/.local/share/go/pkg/mod`, where they exist,
  as overlays whose writes vanish with the box.
- The project at its real path, as an overlay: the real tree is the
  read-only layer, and writes land in the session.

What it does not have: a network beyond `lo`, a terminal (stdin is
`/dev/null`, stdout and stderr are pipes), any capability, new user
namespaces, your shell's environment, the rest of `/etc`, `/oath/log`,
`/oath/run`, `/oath/ssh`, `/run`, `/sys`, `/root`, or the rest of home.
`no_new_privs` stops `sudo`. Landlock is on when the kernel has it, and
a seccomp filter always; without Landlock `writ` says so. The box holds
at most 4,096 processes and writes no core files.

Its environment is built from empty: `HOME`, `PATH=/bin:/sbin`,
`TMPDIR`, `TERM=dumb`, `LANG`, and what turns off colour, paging,
prompts and the network for `git`, `cargo` and Go.

A project is a directory under your home, `/tmp` or `/work`, and not one
of those itself. One that holds your home, or sits in a hidden directory
at the top of it, is refused. `~/.cache` is allowed. A project under
`/work` takes `sudo -u work writ`, as `/work` is `work`'s and mode 700,
and that `writ` cannot start a local model, as `sudo` refuses `work`.

In the project, these appear empty: files named `.env` and `.env.*`
(not `.env.example`, `.env.sample`, `.env.template` or `.env.dist`),
`id_rsa`, `id_dsa`, `id_ecdsa`, `id_ed25519`, `.netrc`, `.pgpass`,
`.npmrc`, `.pypirc`, `.git-credentials`, `credentials.json` and
`secrets.json`, files ending `.pem`, `.key`, `.p12` or `.pfx`, and
directories named `.ssh`, `.gnupg` or `.aws`. The search does not go
into `.git`, `target` or `node_modules`. The list is a convenience: a
secret under another name reaches the box, and what the model reads
reaches its provider.

### Outside the box (`--no-box`)

Pass `--no-box` (or `--no-sandbox`) to `writ` or `writ do` when the task
needs real network access (such as fetching files with `curl` or
`python3`) or direct writes to disk without an overlay:

```
cd ~/downloads
writ --no-box
```

Outside the box, the six tools run directly as `home` in the working
directory (any directory is allowed), with the host's network and
environment (`TERM=dumb` and pagers off). Writes take effect immediately
and there is no `/diff`, `/apply` or `/undo`; the status row shows
`no box`, and `writ sessions` lists the session as `unboxed`. A session
cannot switch between boxed and unboxed: resume an unboxed session with
`--no-box --session NAME`. Ctrl-C or Esc still stops a running command
and its child processes, and the local `llama-server` still runs in its
own `work` box.

Because there is no sandbox, commands run with your full host rights
(including `sudo` and `$HOME`). Prefer boxed mode unless the task needs
network or direct writes, and watch what the model runs when pointing it
at untrusted websites.

### writ run

`writ run [--project DIR] [--session NAME] [--timeout SECS] -- CMD` runs
one command in a box over the project, this directory unless `--project`
says, and exits with its status, or 125 if the box refused to start.
`--timeout` kills the box after that many seconds. Writes are dropped
unless `--session` names a session to keep them in, which `writ
sessions` lists and `writ diff`, `writ apply` and `writ undo` take like
any other. A session that goes on keeps its project and when it began,
and a run on another project is refused.

### writ check

`writ check [--json] [-v]` builds a small project and a canary under
`~/.cache/writ`, runs attacks in a box, in the box a server runs in and
in the box curl runs in, and looks at the host to see what they reached.
It tries ordinary work too, and a tool the machine lacks is skipped. It
reads no real secret: for the paths it names it asks only whether they
exist. It exits 1 if an attack got through or work broke. `-v` lists
every result, and `--json` gives the same facts.

```
kernel 7.3.1, Landlock ABI 11, ptrace_scope 1; 26 of 47 sensitive paths exist on this host
487 attacks refused, 9 writes held, 29 kinds of work fine, 0 skipped; 0 got through, 0 broken
```

## Diff, apply, undo

Writes land in `~/.local/share/writ/sessions/<id>/upper`, and only
`apply` takes them to your tree. `writ sessions` lists each session,
what it holds and its project.

```
writ diff fix1             # names, then a diff of each text file
writ diff fix1 --names     # names only
writ apply fix1            # takes what is not flagged
writ apply fix1 build.rs   # takes what you name, flagged or not
writ apply fix1 --all      # takes everything
writ undo fix1             # takes back what apply did
```

```
A build.rs  [runs later]

--- build.rs
@@ -1,0 +1,1 @@
+fn main(){}
```

A letter says what happens to a path: `A` adds, `M` changes, `D`
deletes, `L` makes a symlink, and `?` is a FIFO, socket or device. Text
over 1 MiB and binary files are named and not shown.

`.git` is left out at any depth, so a commit the model makes in the box
stays there. So is what the real tree's git ignores; with no repository,
or no `/bin/git`, anything under `target` or `node_modules`.

A flagged change waits until you name it or say `--all`:

| Flag | |
|------|---|
| `runs later` | `build.rs`, `Cargo.toml`, `Cargo.lock`, `configure`, `Makefile*`, `*.sh`, `*.plan`, `*.pth`, `package.json`, `package-lock.json`, `go.mod`, `go.sum`, `.envrc`, `AGENTS.md`, `CLAUDE.md`, `.mcp.json`, `.gitignore`, `.gitmodules`, `.gitattributes`, `.editorconfig`, `pkg.toml`, `flake.nix`, `Dockerfile`, `Justfile`, `justfile`, `CMakeLists.txt`, `meson.build`, `Rakefile`, `Gemfile`, `setup.py`, `conftest.py`, `pyproject.toml`, `.npmrc`, `.pre-commit-config.yaml`, at any depth, and anything under `.cargo`, `.github`, `.gitlab`, `.claude`, `.vscode`, `.idea`, `.husky` or `.devcontainer` |
| `a symlink` | |
| `its mode changed` | Execute bits, or setuid, setgid or sticky |
| `binary` | Not UTF-8, or a NUL byte in its first 8 KiB |
| `not a file` | A FIFO, socket or device, which is never applied |

Naming a directory takes what is under it. `apply` writes each file
atomically and strips setuid, setgid and sticky. It applies nothing if
anything asked for cannot go, and says why for each: a FIFO, socket or
device, a file or link in your tree that changed after the session
began, other than by this session's `apply` or `undo`, or a path that
goes through something in your tree that is not a directory. You
commit.

`undo` puts back what `apply` changed, newest first, from copies kept in
the session. It leaves what you changed after `apply`: a file or link it
wrote that you edited, re-pointed, replaced or deleted, anything you put
where it deleted a file, link or directory, a directory it made that you
put something in, and anything under a directory you replaced with a
file or link. It names each once, by its path in the project, puts back
the rest, and exits 1. A link an earlier `writ` applied stays too, and
is named, as that `writ` kept no record of where it pointed it.

Each path is put back whole or not at all. One that cannot be, such as
a file, or a directory it made, in a directory you made read-only, stops
`undo` there with exit status 2, and `writ undo` again goes on from that
path. The session keeps its changes, and `apply` can take them again:
`undo` records what it put back as the session's, so that is not taken
for a change of yours, and what it left as yours. What an `undo` that
stops left to you stays yours: the next `undo` passes over it without
naming it again. A prompt's box, `writ run`'s box, `diff`, `apply` and
`undo` take one lock, so only one of them works on a session at a time,
and another says the session is in use.

## Local models

`pkg:llama-cpp` is on the origin and in no profile. It needs a CPU with
AVX2, FMA, F16C and BMI2, and `pkg:gcc` and `pkg:vulkan-loader`, which
`desk` has. `sudo oath add llama-cpp` takes it at its head with each of
those the machine lacks; on `base` that is both, with `pkg:mpc`. A model
is a `.gguf` file you fetch yourself, and it must let others read it and
must not let them write it.

```
sudo oath add llama-cpp
mkdir -p ~/.local/share/writ/models
cp model.gguf ~/.local/share/writ/models/
writ use local             # switch to it, and load it
writ use                   # local: loaded: model.gguf, a 16384-token context, on the CPU
writ llama stop            # free what it holds
```

`writ use local` takes the only `.gguf` in that directory (all shards of a
split `*-00001-of-NNNNN.gguf` set count as one model), or
`--model`, and once it has loaded saves what it settled on in
`~/.config/writ/local.json`. A later `writ use local` starts from those
settings, and new ones restart a server that has others. `writ do`,
`writ ask` and each prompt in a session load the chosen model if it is
not loaded. It stays loaded, holding its memory, until `writ llama stop`.
`writ llama start`, `stop` and `status` do it by hand.

`writ serve --model FILE [OPTIONS] [-- ARGS]` is the same server in the
foreground, with its log on the terminal. It saves nothing.

| Option | |
|--------|---|
| `--model FILE` | A name in `~/.local/share/writ/models`, or a path. For a split GGUF, sibling shards in the same directory are opened too |
| `--threads N` | CPU threads. Default: the server's choice |
| `--context N` | Context size in tokens. For `use`: 32768 with a GPU, or 16384. For `serve`: 16384 |
| `--gpu` | Give the box the GPU, and put the whole model on it. NVIDIA's only |
| `--cpu` | Do not. For `use`, the GPU is the default if the machine has one; for `serve`, the CPU |
| `--gpu-share P` | Hold the server to P percent of the GPU's time, 1 to 100, by stopping it for the rest of each 100 ms. Implies `--gpu`. For `use`: 40 |
| `--mtp`, `--no-mtp` | Draft with the model's own MTP layer, for a file that has one. A file without it does not load. Default: off |
| `--draft FILE`, `--no-draft` | Draft with a companion DFlash-2 GGUF (name in `~/.local/share/writ/models`, or a path), handed into `/model/` beside the model with `--spec-type draft-dflash --spec-draft-n-max 15 --n-gpu-layers-draft all --flash-attn on` (`0` on CPU). Mutually exclusive with `--mtp`, cleared when switching `--model`. Default: off |
| `--ple-cpu`, `--no-ple-cpu` | Keep per-layer token embeddings (e.g. Qwen 4's PLE table) in host RAM (`-ot per_layer_token_embd=CPU`). Default: off |
| `--lazy`, `--no-lazy` | Force on-demand mmap loading for lazy tensors (`--load-mode mmap --lazy-mode on`). Default: server's `auto` |
| `--cpu-moe N` | Spill `N` MoE expert layers to host RAM (`--n-cpu-moe N`; `0` turns it off) |
| `-- ARGS` | For `serve`: passed to `llama-server`, in the box |

The server is `/bin/llama-server`. `home` starts it through `sudo -u
work`, and it runs as `work`, in a box of its own: `/bin`, `/lib` and
`/oath/store` read-only, a 256 MiB `/tmp`, the socket's directory, and
no `/etc`, home, `/work` or network. The model — or each shard of a split
GGUF — comes in through read-only descriptors linked under a read-only
`/model/<name>`. `--gpu` adds `/dev/nvidiactl` and `/dev/nvidia<N>`,
and no other GPU node: not `/dev/dri`, `/dev/nvidia-modeset`,
`/dev/nvidia-caps` or `/dev/nvidia-uvm`.
No port is open: `home` reaches it through a socket in
`~/.local/share/writ/llama`, a directory only `home` can enter, where
its log also is.

## Remote providers

`writ` supports remote models on **OpenRouter** (`openrouter`) and **Gab AI**
(`gab`, alias `gab.ai`). Each provider keeps its own mode-600 key file under
`~/.config/writ/` and its own compiled-in HTTPS host, so a key can never be
sent to another host.

```
writ key                                     # OpenRouter key, unseen
writ key gab                                 # Gab AI key, unseen
writ use openrouter --list deepseek          # list OpenRouter ZDR tool models
writ use openrouter AUTHOR/NAME --budget 2   # switch to OpenRouter (dollars)
writ use gab --list abliterated              # list Gab AI tool models
writ use gab arya --budget 100               # switch to Gab AI (credits)
writ use                                     # which model is in use
writ use local                               # back to the local model
```

`writ key [openrouter|gab]` (with no provider, OpenRouter) reads the key
without showing it, or from a pipe, and asks the provider about it
(`/v1/key` on OpenRouter; `/v1/credits` on Gab AI). It keeps nothing the
provider refuses, and a line like `NAME=value` is not a key. OpenRouter
keys live in `~/.config/writ/openrouter.key` and Gab AI keys in
`~/.config/writ/gab.key`, mode 600. `writ` reads the key for each request
and refuses the file if it is a link, another account's, or readable by
anyone else. Keys never enter the project box.

What the model reads leaves this machine, for the chosen provider and the
upstream host it picks. With no model name, `writ use <provider> --budget N`
keeps the model in use on that provider and changes only its budget.

- **OpenRouter:** `writ use openrouter AUTHOR/NAME` reads OpenRouter's
  public ZDR route list when you run it, refuses models with no route
  that promises to keep nothing and offers tools, and uses the smallest
  context among those routes. Every request asks for zero-data-retention
  routes (`zdr: true`, `data_collection: "deny"`, `require_parameters: true`),
  with no way to turn that off; the promise cannot be checked from here.
- **Gab AI:** `writ use gab MODEL` reads Gab AI's public `/v1/models`
  catalog when you run it (accepting either a catalog `id` like `arya` or
  `auto`, or an alias like `gab/auto`), refuses models that do not offer
  text, streaming and function calling, and shows base credit cost and
  account credits. Sessions send `X-Gab-Session-Id` for prompt-cache
  stickiness, and when `auto` routes to a model, `X-Gab-Routed-Model`
  appears in the status row and `[usage]`.

curl talks to `https://openrouter.ai/api` or `https://gab.ai` from a box
of its own: `/bin`, `/lib`, `/oath/store`, `/etc/resolv.conf`, `/etc/hosts`,
`/etc/nsswitch.conf` and a 16 MiB `/tmp`, with no home. Where the kernel
has Landlock, TCP reaches only ports 443 and 53. The key is on curl's
stdin, never in its arguments or environment.

A failed request is tried again at most three times, when it is known
to help: a lost connection, a stream cut off, 408, 429, 500, 502–504,
520–524 or 529, after `Retry-After` (or `X-RateLimit-Reset` on 429) up to
300 seconds, or after 2, 5 and 15. What came of a failed try is dropped
from the conversation. Any permanent error (401, 402, 403, 404, exhausted
credits or a daily rate limit resetting more than 300 seconds away) stops
the prompt at once, with its reason.

### Budget

A session stops before a turn once what it has spent reaches its budget:

- **OpenRouter:** $1 unless `--budget DOLLARS` says, kept in the session's
  `spent` file across restarts. A turn that finishes without saying what
  it cost stops the prompt; a failed turn is not counted. Set a low spend
  limit on the key itself at openrouter.ai/settings/keys.
- **Gab AI:** 100 credits unless `--budget CREDITS` says, kept in the
  session's `credits` file across restarts. Included models (`arya`,
  `auto`) and streams that omit `credits_used` do not stop the session;
  reported `credits_used` accumulate against the budget.

A turn's spend is known when it ends, so a session can pass its budget by
one turn. `/use openrouter --budget DOLLARS` or `/use gab --budget CREDITS`
raises it and lets the session go on.

## What this does not stop

- A kernel bug. The box shares the kernel, and with `--gpu` that
  includes NVIDIA's driver.
- A change you accept. `writ diff` shows it and cannot judge it.
- Another process running as `home`, outside the box, which can read
  the key file.

## Files

| Path | Holds |
|------|-------|
| `~/.local/share/writ/sessions/<id>/` | `upper`, `transcript.jsonl`, `meta.json`, `undo.jsonl`, `undo/`, `restored.jsonl`, `spent`, `credits`, `stderr` |
| `~/.local/share/writ/models/` | Local models |
| `~/.local/share/writ/llama/` | The local server's sockets and log |
| `~/.config/writ/use.json` | The model in use |
| `~/.config/writ/local.json` | The local model's settings |
| `~/.config/writ/openrouter.key` | OpenRouter key |
| `~/.config/writ/gab.key` | Gab AI key |
| `~/.cache/writ/` | `writ check`'s project, removed after each run |
