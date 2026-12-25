# Central repo sync

`hoppr` can keep a shared **inventory** — categories and hosts — in a private git repository so a team works off the same set of VMs while each member keeps their own local preferences.

## What is shared, what is local

| lives in the synced repo (shared) | lives in the local `config.yaml` (per-machine) |
| --------------------------------- | ---------------------------------------------- |
| `categories[]` (with their hosts) | `sync` settings (URL, branch, path, auto-pull) |
|                                   | `defaults` (default `command`, port, user)     |

The synced file is an **inventory**, not a full configuration. Connection defaults, the sync stanza itself, and any other per-user setting never leave the local machine. New team members bootstrap by setting their own `sync.repo` and getting the team's hosts populated on first launch.

## How it works

When `sync.repo` is set, every launch of `hoppr` does:

1. If `~/.local/share/hoppr/config-repo` (or your `sync.local`) doesn't exist, **clone** it.
2. Otherwise, **pull** the configured branch (skipped when `auto_pull: false`). Edits you have not pushed yet are merged back on top of what was pulled.
3. Read the tracked file **in the clone** and use its `categories`. This also happens when the pull was skipped or failed, so you see the last known state offline.
4. Continue with the merged configuration (local `defaults` + shared `categories`).

**The file in the clone is the source of truth for hosts.** The in-TUI editor saves host and category edits there, where they wait as an uncommitted change (`! unpushed`) until `hoppr sync push` or `auto_push: true` publishes them. Your `defaults` and `sync` stanzas stay out of the repo.

`categories` in your local `config.yaml` are neither shown nor shared while sync is active, and hoppr leaves them untouched. The one exception is a repo that does not contain the tracked file yet: the first push seeds it from them. To add your own hosts to an existing inventory, enter them in the TUI or edit the file in the clone (`hoppr sync status` prints the path).

### When two people edit at the same time

`push` pulls first and merges per host, matched by category and host name. Different hosts never get in each other's way. If both sides changed the *same* host differently, or a category or host name occurs twice, hoppr stops with an error that names it and changes nothing. Resolve it by hand in the clone directory, for example with `git stash && git pull && git stash pop`.

Saving in the TUI merges the same way: hosts that another hoppr pulled or saved since this window loaded the list are kept. If the same host was changed in both places, nothing is saved and the host is named. Discard the edit and restart hoppr to see the current version.

git operations use **libgit2** (vendored, with bundled libssh2 + OpenSSL). Both HTTPS (`https://…`) and SSH (`git@host:…` / `ssh://…`) repo URLs are supported, and there is no runtime dependency on the system `git` / `ssh` binaries.

## First-time setup from the TUI

Open settings with `e`, pick **Central repo sync**, fill in the Repo URL (and optionally branch / path / local clone path). The `auto-pull` and `auto-push` rows render as checkboxes (`[●] On` / `[○] Off`); press `Space` (or `Enter`) on the focused row to flip them — no need to type `true`/`false` by hand.

Three action buttons sit underneath the form. Tab/↑↓ moves focus through them; `Enter` activates the focused button. Each button carries a one-line caption under its label so the side effects are obvious at a glance.

### What each button does

- **[Test]** — _read-only probe._ Runs a credentialed `ls-remote` against the URL currently in the form. Nothing is written to disk, so you can confirm SSH keys / tokens before committing the config.
- **[Pull now]** — _apply + pull._ Applies the form and then clones (first run) or pulls, even with `auto_pull: false`. Refused while category or host edits are unsaved, because the pulled list would replace them. The latest inventory is loaded into the running session as soon as the network call finishes. The local `config.yaml` is **not** rewritten.
- **[Save & push]** — _write + push if auto._ Applies the form and writes the local config to disk. When `auto-push` is on, the inventory is committed and pushed upstream in the same step. The push blocks the UI for the length of the git round-trip; `Saved · pushing …` is shown meanwhile and the status bar reports the outcome. If the push fails the config is still written: the editor footer reads `Saved locally · push failed` and the status bar carries the error. `Ctrl+S` does the same from any field of the form. If the form does not validate, the error is shown and nothing is written.

Pressing `Enter` while focused on a plain text field still applies the form silently — and triggers an auto-clone if `sync.local` is missing — so the form remains usable for keyboard-only flows.

## Configuration

```yaml
sync:
  repo: git@github.com:you/hoppr-inventory.git  # required to enable sync
  branch: main                                  # default: main
  path: config.yaml                             # default: config.yaml — points at the inventory file in the repo
  local: ~/.local/share/hoppr/config-repo       # default: platform data dir
  auto_pull: true                               # default: true
  auto_push: false                              # default: false
```

| field       | default                              | notes                                                                 |
| ----------- | ------------------------------------ | --------------------------------------------------------------------- |
| `repo`      | _none_                               | When unset, sync is disabled. HTTPS or SSH URL.                       |
| `branch`    | `main`                               | Must already exist on the remote, with at least one commit.           |
| `path`      | `config.yaml`                        | Inventory file path inside the repo. Multiple roles can share one repo with different file paths. |
| `local`     | platform data dir                    | Where hoppr clones the repo. `~` expansion is supported.              |
| `auto_pull` | `true` when `repo` is set            | Set to `false` to bypass the pull on every launch.                    |
| `auto_push` | `false`                              | When `true`, in-TUI saves are committed and pushed automatically.     |

## Inventory file format

The synced file contains only the shared categories:

```yaml
categories:
  - name: Production
    icon: "🚀"
    hosts:
      - name: prod-gateway
        ip: 10.4.0.1
        user: deploy
      - name: prod-db
        ip: 10.4.0.10
        user: ops
  - name: Staging
    hosts:
      - name: stage-1
        ip: 10.5.0.1
```

Any additional top-level keys in the file (left over from an older full-config layout, for example) are ignored — only `categories` is read.

## Credentials

The credential callback tries, in order:

1. The running SSH agent (any key it has loaded).
2. Each private key in `~/.ssh`, one after the other: `id_ed25519`, `id_rsa`, `id_ecdsa`, `id_dsa`, then any other `id_*` file (not `*.pub`) in name order.
3. `HOPPR_GIT_USER` + `HOPPR_GIT_TOKEN` environment variables (for HTTPS).
4. The OS git credential helper (`credential.helper` from your global git config).
5. Default credentials.

Each source is offered once. When the server rejects one (or no agent is running), hoppr moves on to the next; when all of them have been rejected the operation fails with `every available credential was rejected`. Only the sources that fit the transport are used — steps 1–2 for SSH remotes, steps 3–4 for HTTPS.

SSH passphrase-protected keys are only usable via the agent — load them with `ssh-add` first.

## CLI

```bash
hoppr sync pull                      # one-shot pull, even with auto_pull: false
hoppr sync push -m "feat: add lab"   # pull, merge, commit + push
hoppr sync status                    # show repo / branch / dirty
hoppr --no-sync                      # bypass auto-pull for one launch
hoppr --sync ls                      # opt-in to a sync even with auto_pull: false
```

## Status chip glyphs

The sync chip in the footer encodes its state with a glyph **and** a colour, so it stays readable for colourblind users:

| glyph        | colour  | meaning                                                    |
| ------------ | ------- | ---------------------------------------------------------- |
| `⊘ sync off` | muted   | `sync.repo` is unset — no sync configured.                 |
| `⊘ sync skipped` | muted | `auto_pull: false` (or `--no-sync`) bypassed the pull.    |
| `✕ sync error` | red    | The pull or push attempt failed; check the status line.    |
| `✓ synced`   | green   | Pull succeeded; the local clone is at the remote tip.      |
| `↻ synced`   | accent  | Pull pulled new commits that changed the inventory.        |
| `! unpushed` | warning | Suffix added when saved host edits are not pushed yet.     |

## Safety

- A pull moves the clone to the remote tip and re-applies unpushed host edits. During the switch the previous file is kept as `<path>.unpushed` in the clone. If hoppr is interrupted there, later pulls refuse to run until you have copied what you need from that file and deleted it.
- hoppr only ever publishes the tracked file. If the clone holds local commits that touch *other* files, pull and push stop until you push or drop them with git; other *staged* files stop a push. Uncommitted edits of other files only stop a pull that would overwrite them.
- If the tracked file was deleted from the clone, hoppr reports it instead of seeding the repo from your local `config.yaml`.
- A push that fails (offline, rejected, raced) leaves your edit as an unpushed change. Run it again.
- The clone has to match `sync.repo` and `sync.branch`. After changing either, hoppr refuses to read from or push to the old clone until you remove it or set a different `sync.local`.
- An unreachable server is given up on after 5 s without a connection or 10 s without a response; hoppr then continues with the last known inventory.
- A corrupt upstream file is reported as an error and is not merged into unpushed edits.
- Writes go via a `*.tmp` sibling + rename, so an interrupted save can't truncate your config.
- The saved config file is created with mode `0600` on Unix, so it is never readable by other users, not even while it is being written.
- Credentials embedded in the repo URL are redacted in error messages and `hoppr sync status` output: an HTTP(S) URL loses its whole `user:token@` part, any other `scheme://` URL (`ssh://`, `git://`, …) keeps the user name and loses only `:password`.
- On Unix the clone's `.git/config`, which holds the repo URL, is kept at mode `0600`. The clone directory is closed to other users while that file is written.
- Absolute `sync.path` values and those containing `..` segments are rejected — hoppr falls back to `config.yaml`.
- If `sync.local` exists but isn't a usable git repo (most commonly the half-cloned residue of a failed first run), hoppr wipes the directory and re-clones on the next start — provided it's empty or only contains a broken `.git/`. Directories with unrelated files are left alone and a clear error is surfaced so user data is never clobbered.

### Trust boundary

Anyone with write access to the sync repo can land a host entry with a raw
`cmd:` field, which is executed via `sh -c` when you connect to that host.
**Treat the sync repo as a code-execution surface** — restrict write access to
the same trust circle that has shell access to your machines, and review
diffs as carefully as you'd review a `.bashrc` change.

### Upgrading with `sync.path: ./…`

Versions up to 1.2.4 never merged team changes when `sync.path` started with `./`. Such a clone may show an outdated list as an unpushed edit, and pushing it would remove the hosts it is missing. Before the first push, check `git diff` in the clone and drop the leftovers with `git checkout -- <file>`.

## Recommended layout

Teams typically keep a single private repo with role-scoped inventories:

```
my-hoppr-inventory/
  prod.yaml         # what the on-call rotation needs
  lab.yaml          # what every engineer can hop into
  jump-hosts.yaml   # bastions only
```

…then each machine points its `sync.path` at the inventory file relevant to that role. Connection defaults and the `sync` stanza stay in the machine's local `config.yaml` and never reach the repo.
