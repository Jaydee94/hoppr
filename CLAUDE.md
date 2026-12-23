# CLAUDE.md

Guidance for Claude Code when working on this repository.

## Project

`hoppr` is a Rust TUI launcher for SSH and other remote shells.
Stack: **Rust 2024** (MSRV 1.88), **ratatui 0.30**, **crossterm**, **clap 4**, **git2** (vendored libgit2 + libssh2 + OpenSSL — both HTTPS and SSH repo URLs work without a system `git`/`ssh`), **yaml_serde**.

The binary is a single crate. There is no library target.

## Source layout

```
src/
  main.rs        entry point + CLI dispatch + TUI event loop (browse-mode keys)
  input.rs       key handling for the settings editor (per-view handlers, save + sync actions)
  cli.rs         clap argument and subcommand definitions
  config.rs      YAML schema (Config, Defaults, SyncConfig, Category, Host, Inventory)
  storage.rs     shared YAML file persistence (tolerant load, atomic write-then-rename save)
  connect.rs     builds the std::process::Command that launches the remote shell
  terminal.rs    detects a terminal emulator and opens a connection in a new window
  sync.rs        git2-backed central-repo clone / pull-and-merge / commit-and-push
  history.rs     persisted list of recent connections
  favorites.rs   persisted set of starred hosts
  app.rs         TUI application state (focus, search, selection, editor handle)
  editor.rs      modal in-TUI settings editor (forms, validation)
  ui.rs          ratatui render functions, layout, popups
  theme.rs       design tokens (color palette + style helpers)
assets/          logo.svg, banner.svg, icon.svg, demo.svg, demo.tape
docs/            long-form documentation (English only)
```

## How to run things

```bash
cargo build              # debug build
cargo test               # run all tests
cargo clippy --all-targets -- -D warnings
cargo fmt --all
cargo run -- --help      # check CLI surface
```

`cargo build` takes ~90 s cold because of vendored libgit2 + openssl. Subsequent rebuilds are < 5 s.

## Conventions

### Conventional Commits — required

Every commit message must follow [Conventional Commits](https://www.conventionalcommits.org/):

```
<type>[optional scope]: <description>

[body]

[footer]
```

Allowed types: `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `chore`, `ci`, `build`, `style`, `revert`.
Breaking changes use `!` after the type (e.g. `feat!: drop ssh fallback`) **and** a `BREAKING CHANGE:` footer.

The manual release workflow (see [`docs/development.md`](docs/development.md)) derives the next version from these commits and auto-generates `CHANGELOG.md` and the GitHub release notes from them.

### English only

All commits, code comments, docs, error messages and PR descriptions are written in English. If you encounter non-English material that pre-dates this convention, translate it as part of the next reasonable commit.

### Docs sync — non-negotiable

**Before every commit + push**, review whether the changes affect public behavior, configuration, CLI surface, keybindings, or design tokens. If yes, update the relevant file under `docs/` and `README.md` in the same commit. README stays short — long-form goes in `docs/`.

### Code style

- No comments that describe *what* the code does — leave that to identifiers.
- Comments may explain *why* when the reason is non-obvious (invariant, workaround, subtle interaction).
- No `// TODO` left in `main` — open an issue instead.
- Public APIs get doc comments (`///`) only when the contract is non-trivial.
- One module = one responsibility. Don't make `app.rs` know how to build a git2 signature.

### Errors

- `anyhow::Result` at boundaries (CLI entry points, sync operations).
- `Context::context` is mandatory when surfacing a filesystem or git operation — the user needs to see *which path* / *which remote* failed.
- Inside library-style modules (`connect.rs`, `config.rs`), prefer a specific error enum only when callers need to match — otherwise `anyhow` is fine since this is a binary crate. (`thiserror` is not a dependency; add it only together with the first such enum.)

### TUI

- All visual styling lives in `src/theme.rs`. Don't hard-code colors elsewhere.
- The render path must stay allocation-light per frame — avoid building large `Vec`s in tight loops if state can be cached on `App`.
- The event loop polls at 200 ms; expensive work (sync, IO) belongs off the render thread or behind a one-shot action.

## CI / release

- **CI** (`.github/workflows/ci.yml`) runs fmt, clippy with `-D warnings`, tests, and a release build on every push and PR.
- **Release** (`.github/workflows/release.yml`) is **manual only** — `workflow_dispatch` — and driven by semantic-release (`.releaserc`). The version is derived from the Conventional Commits since the last `v*` tag (`feat` → minor, `fix`/`perf`/`chore` → patch, breaking → major); with no qualifying commit nothing is released. The only input is `dry_run` (stop after planning).

  On a non-dry run it:
  1. runs semantic-release in dry-run mode to plan the next version,
  2. builds binaries for Linux x86_64 + aarch64 (musl), macOS x86_64 + aarch64, Windows x86_64,
  3. runs semantic-release for real: aborts if the planned version changed, updates `Cargo.toml`, `Cargo.lock`, prepends to `CHANGELOG.md`,
  4. commits `chore(release): vX.Y.Z [skip ci]`, tags `vX.Y.Z`, and pushes both,
  5. creates the GitHub Release with grouped notes and attaches every archive + `checksums.txt`.

Never push to a release branch directly — open a PR, get it merged into `main`, then trigger the release workflow.

## Test guidance

- Each module owns its own `#[cfg(test)] mod tests`.
- Integration-ish tests that need a filesystem use `tempfile::TempDir`.
- `ui.rs` has a smoke test that renders into a `TestBackend` — keep it cheap, no flaky assertions on whitespace.
- Never write a test that requires network or an SSH agent.

## Common pitfalls

- Every on-disk store (config, inventory, history, favorites) is saved through `storage::save_yaml`, which stages a sibling `.tmp` file and renames it over the target. A save is atomic per file, but nothing coordinates it with a concurrent pull — don't write the tracked file from `sync.rs` mid-pull.
- While sync is active the tracked file in the clone owns the categories, not `config.yaml`. Only write it when `App::inventory_source` names it; anything else can replace the team's inventory.
- `git2` credential callbacks try, in order: SSH agent, `~/.ssh/id_*`, `$HOPPR_GIT_USER`/`$HOPPR_GIT_TOKEN`, then the OS git credential helper. Tests that touch sync must not depend on real credentials.
- `yaml_serde` does not preserve comments. The central-repo workflow assumes the source-of-truth is the YAML graph, not its formatting.

## Files Claude should treat as guardrails

- `commitlint.config.cjs` — commit message rules
- `rust-toolchain.toml` — toolchain channel (`stable`) and components
- `.github/workflows/*.yml` — CI + release surface
- `.releaserc` — semantic-release config (version rules, release notes, assets)

Modifying these files requires the matching update to `docs/development.md`.
