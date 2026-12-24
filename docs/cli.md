# CLI

Every interactive action has a matching subcommand so `hoppr` is fully scriptable.

```text
hoppr [GLOBAL FLAGS] [SUBCOMMAND]
```

If no subcommand is given, `hoppr` launches the TUI.

## Global flags

| flag                    | env             | meaning                                          |
| ----------------------- | --------------- | ------------------------------------------------ |
| `-c, --config <PATH>`   | `HOPPR_CONFIG`  | Use this config file instead of the default.     |
| `--no-sync`             |                 | Skip the central-repo pull on this invocation.   |
| `--sync`                |                 | Pull even with `auto_pull: false`.               |

`--config` is accepted anywhere on the command line. The short form `-c <PATH>` is only valid **before** the subcommand, because subcommands may give `-c` their own meaning (`hoppr list -c` is `--category`); `--help` therefore lists only `--config`. Passing both `-c` and `--config` is an error. Either flag overrides `HOPPR_CONFIG`.

```bash
hoppr -c ./demo.yaml list -c prod        # config file, then category filter
hoppr list --config ./demo.yaml -c prod  # same thing
```

## Subcommands

### `hoppr` / `hoppr tui`

Launches the interactive TUI. See [`docs/keybindings.md`](keybindings.md).

### `hoppr connect <query>`

Headless connect to a single host without opening the TUI.

```bash
hoppr connect prod-gateway
hoppr connect prod/gateway     # category/host form
hoppr connect 10.4.0.10        # match by IP
hoppr connect db --user ops --port 2200
hoppr connect db --command mosh --dry-run
```

| flag             | meaning                                                  |
| ---------------- | -------------------------------------------------------- |
| `-u, --user`     | Override the user from config.                           |
| `-p, --port`     | Override the port.                                       |
| `--command`      | Override the program (e.g. `mosh`, `telnet`).            |
| `--dry-run`      | Print the resolved command instead of executing it, quoted for a POSIX shell. |

`--command` also replaces a host's raw `cmd`. `--user` and `--port` cannot change a raw `cmd`; without `--command` they are refused for such a host.

Matching: exact name → exact IP → `category/name` form → fuzzy match across name + IP. Names may contain `/` themselves; a query with a `/` is never matched fuzzily.

### `hoppr list` / `hoppr ls`

List configured hosts.

```bash
hoppr list
hoppr list --category prod
hoppr list --format json
```

| flag                  | values                              | default  |
| --------------------- | ----------------------------------- | -------- |
| `-c, --category`      | substring                           | _all_    |
| `-o, --format`        | `table` · `json` · `yaml` · `plain` | `table`  |

`--format yaml` prints the matching categories together with the `defaults` and `sync` stanzas. Like `hoppr config show`, it strips credentials from `sync.repo` (see below).

### `hoppr config`

| subcommand            | effect                                                    |
| --------------------- | --------------------------------------------------------- |
| `hoppr config path`   | Print the active config file path.                        |
| `hoppr config show`   | Dump the resolved YAML to stdout.                         |
| `hoppr config edit`   | Open the file in `$VISUAL` / `$EDITOR`, which may carry arguments (`code --wait`) but no spaces in the program path. |
| `hoppr config init`   | Write a starter config. Use `--force` to overwrite.       |

`hoppr config show` (and `hoppr list --format yaml`) is meant for reading, not for restoring a config: credentials embedded in the `sync.repo` URL are stripped, so `https://user:token@host/team/hosts.git` is printed as `https://host/team/hosts.git` and `ssh://git:password@host/team/hosts.git` as `ssh://git@host/team/hosts.git`. The file named by `hoppr config path` is the source of truth — copy that file, not the dump, when you move a config to another machine.

### `hoppr sync`

See [`docs/sync.md`](sync.md) for the full story.

| subcommand               | effect                                                  |
| ------------------------ | ------------------------------------------------------- |
| `hoppr sync pull`        | Clone (if missing) and pull, even with `auto_pull: false`. |
| `hoppr sync push`        | Pull, merge unpushed host edits, commit and push.       |
| `hoppr sync status`      | Print repo URL, branch, local clone path and dirtiness. |

### `hoppr history`

Show the connection history (last 50 connections, most recent first). A host has one entry per category + name + IP, moved to the top each time you connect; the same machine listed under two categories keeps an entry for each. Connections from the TUI and from `hoppr connect` are both recorded, except those that end with exit code `255`: that is how `ssh` reports a connection that failed or was lost.

`table` output shows local time; `json` and `yaml` stay in UTC.

```bash
hoppr history
hoppr history --limit 10
hoppr history --format json
```

| flag           | values                              | default  |
| -------------- | ----------------------------------- | -------- |
| `-n, --limit`  | integer                             | `20`     |
| `-o, --format` | `table` · `json` · `yaml` · `plain` | `table`  |

History is stored locally at:

| OS      | Path                                                                |
| ------- | ------------------------------------------------------------------- |
| Linux   | `$XDG_DATA_HOME/hoppr/history.yaml`                                 |
| macOS   | `~/Library/Application Support/dev.hoppr.hoppr/history.yaml`       |
| Windows | `%APPDATA%\hoppr\hoppr\data\history.yaml`                           |

History is never synced to the central git repo — it is per-machine.

### `hoppr completions <shell>`

Emit a shell completion script.

```bash
hoppr completions bash > /etc/bash_completion.d/hoppr
hoppr completions zsh  > ~/.zsh/completions/_hoppr
hoppr completions fish > ~/.config/fish/completions/hoppr.fish
```

Supported: `bash`, `zsh`, `fish`, `elvish`, `powershell`.

## Exit codes

| code    | meaning                                                                                  |
| ------- | ---------------------------------------------------------------------------------------- |
| `0`     | success — including `--help`, `--version` and `hoppr connect --dry-run`                  |
| `1`     | runtime error (see stderr): unreadable config, no host matched, sync failure, a program that could not be started |
| `2`     | usage error (see stderr): unknown flag or subcommand, missing or invalid argument        |
| *other* | `hoppr connect` only: the exit code of the remote-shell program                          |

`hoppr connect` exits with the exit code of the program it ran, so a script can tell a failed connection from a clean one (`ssh` itself returns `255` on a connection error, otherwise the remote command's status). If the program was killed by a signal, the code is `128 + signal` on Unix; if no code is available at all, it is `1`. A `1` or `2` can therefore also come from the program itself. Connecting from inside the TUI never ends hoppr, whatever the program returned. On Unix that includes `Ctrl+C` while the connection is being set up.
