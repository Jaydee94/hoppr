//! Configuration loading, saving and defaults for hoppr.
//!
//! The on-disk representation is YAML so users can hand-edit and version-control
//! the file in a central git repository (see [`crate::sync`]). The same struct is
//! also used by the in-app settings editor.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::storage::{self, Access};

const QUALIFIER: &str = "dev";
const ORG: &str = "hoppr";
const APP: &str = "hoppr";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub defaults: Defaults,
    pub sync: Option<SyncConfig>,
    pub categories: Vec<Category>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Defaults {
    /// Default connection command when a host does not provide its own
    /// `cmd` or `command_template`. Supports `{user}`, `{host}`, `{port}`
    /// placeholders. Defaults to plain `ssh`.
    pub command: ConnectCommand,
    /// Default SSH port — only used when the chosen command template
    /// includes the `{port}` placeholder.
    pub port: u16,
    /// Default username when a host omits `user` and `$USER` is empty.
    pub user: Option<String>,
    /// Terminal emulator used by `t` (open in a new window).
    /// When unset, hoppr auto-detects from the environment.
    /// Examples: `"wt"`, `"gnome-terminal"`, `"xterm"`, `"alacritty -e"`.
    pub terminal_command: Option<String>,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            command: ConnectCommand::default(),
            port: 22,
            user: None,
            terminal_command: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum ConnectCommand {
    /// Shorthand: just a program name, hoppr expands the default arguments.
    Program(String),
    /// Full template form. `args` may contain placeholders.
    Template {
        program: String,
        #[serde(default)]
        args: Vec<String>,
    },
}

impl Default for ConnectCommand {
    fn default() -> Self {
        Self::Program("ssh".into())
    }
}

impl ConnectCommand {
    pub fn program(&self) -> &str {
        match self {
            Self::Program(p) => p,
            Self::Template { program, .. } => program,
        }
    }

    /// The template's args. A template without any behaves like the
    /// shorthand, because running the bare program would drop the host.
    pub fn args(&self) -> Option<&[String]> {
        match self {
            Self::Template { args, .. } if !args.is_empty() => Some(args),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct SyncConfig {
    /// Remote git URL hosting the hoppr config (HTTPS or SSH).
    pub repo: Option<String>,
    /// Branch to track. Defaults to `main`.
    pub branch: Option<String>,
    /// File path inside the repo. Defaults to `config.yaml`.
    pub path: Option<String>,
    /// Local clone directory. Defaults to the user data dir.
    pub local: Option<String>,
    /// Automatically pull on startup. Defaults to `true` when sync is enabled.
    pub auto_pull: Option<bool>,
    /// Automatically commit & push when the TUI saves changes.
    /// Defaults to `false` — opt-in.
    pub auto_push: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Category {
    pub name: String,
    pub icon: Option<String>,
    pub hosts: Vec<Host>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Host {
    pub name: String,
    pub ip: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    /// Raw shell command — when set, takes precedence over the template.
    pub cmd: Option<String>,
    /// Per-host override of the default connect command.
    pub command: Option<ConnectCommand>,
}

fn collect_unknown_keys(
    raw: &yaml_serde::Value,
    known: &yaml_serde::Value,
    at: &str,
    unknown: &mut Vec<String>,
) {
    use yaml_serde::Value;
    match (raw, known) {
        (Value::Mapping(raw), Value::Mapping(known)) => {
            for (key, value) in raw {
                let name = key.as_str().unwrap_or("?");
                let path = if at.is_empty() {
                    name.to_string()
                } else {
                    format!("{at}.{name}")
                };
                match known.get(key) {
                    Some(known) => collect_unknown_keys(value, known, &path, unknown),
                    None => unknown.push(path),
                }
            }
        }
        (Value::Sequence(raw), Value::Sequence(known)) => {
            for (i, (raw, known)) in raw.iter().zip(known).enumerate() {
                collect_unknown_keys(raw, known, &format!("{at}[{i}]"), unknown);
            }
        }
        _ => {}
    }
}

/// The file `path` points to, following symlinks. Unlike `canonicalize` this
/// also works while the last link's target does not exist yet.
fn link_target(path: &Path) -> Result<PathBuf> {
    const MAX_LINKS: usize = 40;
    let mut target = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let Ok(next) = fs::read_link(&target) else {
            return Ok(target);
        };
        target = match target.parent() {
            Some(parent) => parent.join(next),
            None => next,
        };
    }
    bail!("too many levels of symlinks: {}", path.display())
}

impl Config {
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::load_from_path(path)
    }

    pub fn load_from_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        storage::load_yaml(path.as_ref(), "config")
    }

    /// Keys in the file at `path` that did not end up in this config, which
    /// was loaded from it. Found by comparing with what a save would write.
    pub fn unknown_keys(&self, path: &Path) -> Result<Vec<String>> {
        let raw: yaml_serde::Value = storage::load_yaml(path, "config")?;
        let known = yaml_serde::to_value(self).context("serialize config")?;
        let mut unknown = Vec::new();
        collect_unknown_keys(&raw, &known, "", &mut unknown);
        Ok(unknown)
    }

    /// Written owner-only: the file can hold a `sync.repo` URL with an
    /// embedded token. A symlinked config (dotfiles repo) is written through
    /// the link instead of being replaced by a regular file.
    pub fn save(&self, path: &Path) -> Result<()> {
        storage::save_yaml(&link_target(path)?, self, "config", Access::OwnerOnly)
    }

    /// Replace the in-memory host inventory (categories + hosts) with the one
    /// pulled from the central repo. Local `defaults` and `sync` settings are
    /// left untouched — those are per-machine.
    pub fn apply_inventory(&mut self, inv: Inventory) {
        self.categories = inv.categories;
    }

    /// Extract the shared subset that gets pushed to the central repo. Sync
    /// configuration and connection defaults stay on the local machine.
    pub fn to_inventory(&self) -> Inventory {
        Inventory {
            categories: self.categories.clone(),
        }
    }
}

/// The shared host inventory — the slice of the configuration that lives in
/// the central git repo so a team can publish a common set of VMs and
/// categories. Unknown fields are tolerated so a repo that still holds a full
/// `Config` snapshot keeps loading (we just pick out `categories`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Inventory {
    pub categories: Vec<Category>,
}

impl Inventory {
    pub fn load_from_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        storage::load_yaml(path.as_ref(), "inventory")
    }

    pub fn parse(yaml: &str) -> Result<Self> {
        storage::parse_yaml(yaml).context("invalid YAML in the committed inventory")
    }

    pub fn save_to_path<P: AsRef<Path>>(&self, path: P) -> Result<()> {
        storage::save_yaml(path.as_ref(), self, "inventory", Access::Inherit)
    }

    /// Three-way merge: what changed from `base` to `ours` applied on top of
    /// `theirs`. Entries are matched by name, so a rename counts as one
    /// removal and one addition. Fails when both sides changed the same
    /// host differently.
    pub fn merge(base: &Self, ours: &Self, theirs: &Self) -> Result<Self> {
        // Repeated names only stand in the way when there is something to
        // combine.
        if let Some(changed) = only_change(base, ours, theirs) {
            return Ok(changed.clone());
        }
        let categories = merge_by_name(
            &base.categories,
            &ours.categories,
            &theirs.categories,
            |category| &category.name,
            |base, ours, theirs| {
                let base = base.cloned().unwrap_or_default();
                let icon = if ours.icon == base.icon {
                    &theirs.icon
                } else {
                    &ours.icon
                };
                Ok(Category {
                    name: ours.name.clone(),
                    icon: icon.clone(),
                    hosts: merge_by_name(
                        &base.hosts,
                        &ours.hosts,
                        &theirs.hosts,
                        |host| &host.name,
                        |_, ours, _| Err(both_changed(&ours.name)),
                    )?,
                })
            },
        )?;
        Ok(Self { categories })
    }
}

/// The side that differs from `base` when at most one does, or either one
/// when both made the same change.
fn only_change<'a, T: PartialEq>(base: &T, ours: &'a T, theirs: &'a T) -> Option<&'a T> {
    if ours == base {
        Some(theirs)
    } else if theirs == base || ours == theirs {
        Some(ours)
    } else {
        None
    }
}

/// Three-way merge of a settings block that is only ever taken as a whole.
pub fn merge_block<T: Clone + PartialEq>(name: &str, base: &T, ours: &T, theirs: &T) -> Result<T> {
    only_change(base, ours, theirs)
        .cloned()
        .ok_or_else(|| anyhow!("the {name} settings were changed both here and in the file"))
}

fn both_changed(name: &str) -> anyhow::Error {
    anyhow!("\"{name}\" was changed both here and by someone else")
}

/// Merge one list level of [`Inventory::merge`]. `resolve` handles an entry
/// that exists on both sides and changed on both.
fn merge_by_name<T: Clone + PartialEq>(
    base: &[T],
    ours: &[T],
    theirs: &[T],
    name: impl Fn(&T) -> &str,
    resolve: impl Fn(Option<&T>, &T, &T) -> Result<T>,
) -> Result<Vec<T>> {
    let find = |list: &'_ [T], wanted: &str| list.iter().position(|item| name(item) == wanted);
    for list in [base, ours, theirs] {
        for (i, item) in list.iter().enumerate() {
            if find(list, name(item)) != Some(i) {
                bail!("two entries are named \"{}\"", name(item));
            }
        }
    }

    let only_ours = ours
        .iter()
        .filter(|item| find(theirs, name(item)).is_none());
    let mut merged = Vec::new();
    for item in theirs.iter().chain(only_ours) {
        let name = name(item);
        let [b, o, t] = [base, ours, theirs].map(|list| find(list, name).map(|i| &list[i]));
        let kept = if o == b {
            t.cloned()
        } else if t == b || o == t {
            o.cloned()
        } else if let (Some(o), Some(t)) = (o, t) {
            Some(resolve(b, o, t)?)
        } else {
            return Err(both_changed(name));
        };
        merged.extend(kept);
    }
    Ok(merged)
}

pub fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from(QUALIFIER, ORG, APP)
}

pub fn default_config_path() -> PathBuf {
    if let Some(dirs) = project_dirs() {
        return dirs.config_dir().join("config.yaml");
    }
    PathBuf::from("config.yaml")
}

pub fn default_sync_local() -> PathBuf {
    if let Some(dirs) = project_dirs() {
        return dirs.data_dir().join("config-repo");
    }
    PathBuf::from(".hoppr/config-repo")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn load_returns_default_when_file_missing() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("missing.yaml");
        let cfg = Config::load_or_default(&path).expect("missing file should be ok");
        assert!(cfg.categories.is_empty());
    }

    #[test]
    fn load_parses_valid_yaml() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("config.yaml");
        fs::write(
            &path,
            r#"
defaults:
  command: ssh
  port: 2022
categories:
  - name: Infrastructure
    icon: "🚀"
    hosts:
      - name: gateway
        ip: 10.0.0.1
        user: admin
        port: 2222
"#,
        )
        .expect("write yaml");

        let cfg = Config::load_from_path(&path).expect("parse yaml");
        assert_eq!(cfg.categories.len(), 1);
        assert_eq!(cfg.categories[0].hosts[0].name, "gateway");
        assert_eq!(cfg.categories[0].hosts[0].port, Some(2222));
        assert_eq!(cfg.defaults.port, 2022);
        assert_eq!(cfg.defaults.command.program(), "ssh");
    }

    #[test]
    fn unknown_keys_are_named_with_their_place() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("config.yaml");
        fs::write(
            &path,
            "categorys: []\ndefaults: {command: {program: ssh, arg: [x]}}\nsync:\n\
             categories:\n- name: a\n  hosts:\n  - {name: h, adress: 1.1.1.1}\n",
        )
        .expect("write");
        let config = Config::load_from_path(&path).expect("load");
        assert_eq!(
            config.unknown_keys(&path).expect("compare"),
            [
                "categorys",
                "defaults.command.arg",
                "categories[0].hosts[0].adress"
            ]
        );
    }

    #[test]
    fn template_command_round_trips() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("config.yaml");
        fs::write(
            &path,
            r#"
defaults:
  command:
    program: mosh
    args: ["--", "{user}@{host}"]
categories: []
"#,
        )
        .expect("write yaml");

        let cfg = Config::load_from_path(&path).expect("parse yaml");
        assert_eq!(cfg.defaults.command.program(), "mosh");
        assert_eq!(cfg.defaults.command.args().unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn save_writes_through_a_symlink() {
        let tmp = TempDir::new().expect("tempdir");
        let real = tmp.path().join("dotfiles.yaml");
        let link = tmp.path().join("config.yaml");
        fs::write(&real, "").expect("write");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let mut cfg = Config::default();
        cfg.defaults.port = 2200;
        cfg.save(&link).expect("save");
        assert!(link.is_symlink());
        assert_eq!(
            Config::load_from_path(&real).expect("load").defaults.port,
            2200
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_creates_the_target_of_a_dangling_symlink() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("tempdir");
        let link = tmp.path().join("config.yaml");
        symlink("dotfiles/link.yaml", &link).expect("symlink");
        fs::create_dir(tmp.path().join("dotfiles")).expect("mkdir");
        symlink("real.yaml", tmp.path().join("dotfiles/link.yaml")).expect("symlink");

        Config::default().save(&link).expect("save");
        assert!(link.is_symlink());
        assert!(tmp.path().join("dotfiles/link.yaml").is_symlink());
        assert!(tmp.path().join("dotfiles/real.yaml").is_file());

        let cycle = tmp.path().join("cycle.yaml");
        symlink("cycle.yaml", &cycle).expect("symlink");
        Config::default().save(&cycle).expect_err("no target");
        assert!(cycle.is_symlink());
    }

    #[test]
    fn inventory_picks_only_categories_from_full_config() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("hoppr.yaml");
        fs::write(
            &path,
            r#"
defaults:
  command: ssh
  port: 4242
sync:
  repo: git@example.com:team/cfg.git
categories:
  - name: prod
    icon: "🛰"
    hosts:
      - name: app-1
        ip: 10.0.0.10
        user: ops
"#,
        )
        .expect("write yaml");

        let inv = Inventory::load_from_path(&path).expect("load inventory");
        assert_eq!(inv.categories.len(), 1);
        assert_eq!(inv.categories[0].hosts[0].name, "app-1");
    }

    #[test]
    fn apply_inventory_keeps_local_defaults_and_sync() {
        let mut cfg = Config {
            defaults: Defaults {
                command: ConnectCommand::Program("mosh".into()),
                port: 2222,
                user: Some("me".into()),
                terminal_command: None,
            },
            sync: Some(SyncConfig {
                repo: Some("git@example.com:team/cfg.git".into()),
                ..Default::default()
            }),
            categories: vec![Category {
                name: "stale".into(),
                ..Default::default()
            }],
        };

        let inv = Inventory {
            categories: vec![Category {
                name: "fresh".into(),
                icon: None,
                hosts: vec![Host {
                    name: "edge".into(),
                    ip: "10.0.0.5".into(),
                    ..Default::default()
                }],
            }],
        };
        cfg.apply_inventory(inv);

        assert_eq!(cfg.categories.len(), 1);
        assert_eq!(cfg.categories[0].name, "fresh");
        assert_eq!(cfg.defaults.port, 2222);
        assert_eq!(cfg.defaults.command.program(), "mosh");
        assert!(cfg.sync.as_ref().and_then(|s| s.repo.as_deref()).is_some());
    }

    fn inventory(categories: &[(&str, &[(&str, &str)])]) -> Inventory {
        Inventory {
            categories: categories
                .iter()
                .map(|(name, hosts)| Category {
                    name: (*name).into(),
                    icon: None,
                    hosts: hosts
                        .iter()
                        .map(|(name, ip)| Host {
                            name: (*name).into(),
                            ip: (*ip).into(),
                            ..Host::default()
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    #[test]
    fn merge_combines_independent_changes() {
        let base = inventory(&[("prod", &[("a", "1"), ("b", "2"), ("c", "3")])]);
        let ours = inventory(&[("prod", &[("a", "9"), ("b", "2"), ("ours", "4")])]);
        let theirs = inventory(&[
            ("prod", &[("a", "1"), ("c", "3"), ("theirs", "5")]),
            ("lab", &[]),
        ]);
        assert_eq!(
            Inventory::merge(&base, &ours, &theirs).expect("no conflict"),
            inventory(&[
                ("prod", &[("a", "9"), ("theirs", "5"), ("ours", "4")]),
                ("lab", &[]),
            ])
        );
    }

    #[test]
    fn merge_refuses_conflicting_changes() {
        let base = inventory(&[("prod", &[("a", "1")])]);
        let ours = inventory(&[("prod", &[("a", "2")])]);
        for theirs in [
            inventory(&[("prod", &[("a", "3")])]),
            inventory(&[("prod", &[])]),
            inventory(&[]),
        ] {
            assert!(Inventory::merge(&base, &ours, &theirs).is_err());
            assert!(Inventory::merge(&base, &theirs, &ours).is_err());
        }
        let twice = inventory(&[("prod", &[("a", "1"), ("a", "2")])]);
        assert!(Inventory::merge(&base, &twice, &ours).is_err());
    }

    #[test]
    fn inventory_round_trips_via_disk() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("nested").join("hoppr.yaml");
        let inv = Inventory {
            categories: vec![Category {
                name: "lab".into(),
                icon: Some("🧪".into()),
                hosts: vec![Host {
                    name: "bench".into(),
                    ip: "192.168.0.42".into(),
                    user: Some("alice".into()),
                    port: Some(2222),
                    cmd: None,
                    command: None,
                }],
            }],
        };
        inv.save_to_path(&path).expect("save inventory");
        let reloaded = Inventory::load_from_path(&path).expect("reload inventory");
        assert_eq!(reloaded.categories.len(), 1);
        assert_eq!(reloaded.categories[0].hosts[0].port, Some(2222));
    }

    #[test]
    fn save_then_load_round_trips() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("nested").join("config.yaml");
        let mut cfg = Config::default();
        cfg.categories.push(Category {
            name: "ops".into(),
            icon: Some("⚙".into()),
            hosts: vec![Host {
                name: "edge".into(),
                ip: "10.0.0.5".into(),
                user: Some("root".into()),
                port: Some(22),
                cmd: None,
                command: None,
            }],
        });

        cfg.save(&path).expect("save");
        let loaded = Config::load_from_path(&path).expect("reload");
        assert_eq!(loaded.categories[0].hosts[0].name, "edge");
    }
}
