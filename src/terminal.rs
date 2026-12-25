//! Spawns a connection command in a new terminal window.
//!
//! Detection order (when no `terminal_command` is configured):
//!   1. Windows Terminal — `$WT_SESSION` is set
//!   2. iTerm2 — `$TERM_PROGRAM == "iTerm.app"`
//!   3. macOS Terminal — `$TERM_PROGRAM == "Apple_Terminal"`
//!   4. GNOME Terminal — `$GNOME_DESKTOP_SESSION_ID` is set
//!   5. Konsole — `$XDG_CURRENT_DESKTOP` contains "KDE"
//!   6. xterm — last-resort fallback on Linux/BSD

use std::{
    env,
    process::{Command, Stdio},
};

use anyhow::{Result, bail};

use crate::connect::shell_join;

#[derive(Debug, Clone)]
enum Backend {
    WindowsTerminal,
    MacOSTerminal,
    ITerm2,
    GnomeTerminal,
    Konsole,
    Xterm,
    Custom(String),
}

pub struct TerminalLauncher {
    backend: Option<Backend>,
}

impl TerminalLauncher {
    /// Detect the available terminal. `config_override` takes precedence.
    pub fn detect(config_override: Option<&str>) -> Self {
        if let Some(cmd) = config_override.map(str::trim).filter(|s| !s.is_empty()) {
            return Self {
                backend: Some(backend_for(cmd)),
            };
        }
        Self {
            backend: detect_backend(),
        }
    }

    /// Returns `true` when a terminal emulator is available.
    pub fn is_available(&self) -> bool {
        self.backend.is_some()
    }

    /// Spawn `argv` (program + args) in a new terminal window, detached.
    pub fn spawn(&self, argv: &[String]) -> Result<()> {
        let Some(ref backend) = self.backend else {
            bail!(
                "no terminal emulator detected — set defaults.terminal_command in config \
                 (e.g. \"wt\", \"gnome-terminal\", \"xterm\")"
            );
        };

        // Detached from our terminal: anything printed there would land in
        // the middle of the TUI.
        window_command(backend, argv)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
}

/// The backend for a configured `terminal_command`. A bare name of a terminal
/// hoppr knows gets the flags that terminal needs in front of a command.
fn backend_for(terminal_command: &str) -> Backend {
    match terminal_command {
        "wt" | "wt.exe" => Backend::WindowsTerminal,
        "gnome-terminal" => Backend::GnomeTerminal,
        "konsole" => Backend::Konsole,
        "xterm" => Backend::Xterm,
        other => Backend::Custom(other.to_owned()),
    }
}

fn window_command(backend: &Backend, argv: &[String]) -> Command {
    let mut command;
    match backend {
        Backend::WindowsTerminal if is_wsl() => {
            // WSL execution aliases (wt.exe) don't work directly inside a WSL
            // distribution — use cmd.exe as a trampoline. -w 0 targets the
            // most-recently-used WT window so a new tab opens there, not a new window.
            command = Command::new("cmd.exe");
            command.args(["/c", "wt.exe", "-w", "0", "nt"]);
            if let Ok(distro) = env::var("WSL_DISTRO_NAME") {
                command.args(["-p", distro.as_str()]);
            }
            command.args(["wsl.exe", "--"]).args(argv);
        }
        Backend::WindowsTerminal => {
            command = Command::new("wt");
            command.args(["new-tab", "--"]).args(argv);
        }
        Backend::MacOSTerminal => {
            let cmd_str = applescript_escape(&shell_join(argv));
            command = Command::new("osascript");
            command.arg("-e").arg(format!(
                "tell application \"Terminal\" to do script \"{cmd_str}\""
            ));
        }
        Backend::ITerm2 => {
            let cmd_str = applescript_escape(&shell_join(argv));
            command = Command::new("osascript");
            command.arg("-e").arg(format!(
                "tell application \"iTerm\" to create window with default profile \
                 command \"{cmd_str}\""
            ));
        }
        Backend::GnomeTerminal => {
            command = Command::new("gnome-terminal");
            command.arg("--").args(argv);
        }
        Backend::Konsole => {
            command = Command::new("konsole");
            command.arg("-e").args(argv);
        }
        Backend::Xterm => {
            command = Command::new("xterm");
            command.arg("-e").args(argv);
        }
        Backend::Custom(terminal_command) => {
            let mut parts = terminal_command.split_whitespace();
            command = Command::new(parts.next().unwrap_or_default());
            command.args(parts).args(argv);
        }
    }
    command
}

fn is_wsl() -> bool {
    std::fs::read_to_string("/proc/version").is_ok_and(|v| v.to_lowercase().contains("microsoft"))
}

fn detect_backend() -> Option<Backend> {
    if env::var("WT_SESSION").is_ok() {
        return Some(Backend::WindowsTerminal);
    }

    if let Ok(term_prog) = env::var("TERM_PROGRAM") {
        if term_prog == "iTerm.app" {
            return Some(Backend::ITerm2);
        }
        if term_prog == "Apple_Terminal" {
            return Some(Backend::MacOSTerminal);
        }
    }

    if env::var("GNOME_DESKTOP_SESSION_ID").is_ok() {
        return Some(Backend::GnomeTerminal);
    }

    if let Ok(desktop) = env::var("XDG_CURRENT_DESKTOP")
        && desktop.to_uppercase().contains("KDE")
    {
        return Some(Backend::Konsole);
    }

    if Command::new("xterm").arg("-version").output().is_ok() {
        return Some(Backend::Xterm);
    }

    None
}

fn applescript_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_override_is_used() {
        let launcher = TerminalLauncher::detect(Some("myterm"));
        assert!(launcher.is_available());
        assert!(matches!(launcher.backend, Some(Backend::Custom(_))));
    }

    #[test]
    fn known_terminal_names_get_the_flag_before_the_command() {
        let argv = ["ssh", "host"].map(String::from);
        let args_for = |name: &str| -> Vec<String> {
            window_command(&backend_for(name), &argv)
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(args_for("xterm"), ["-e", "ssh", "host"]);
        assert_eq!(args_for("gnome-terminal"), ["--", "ssh", "host"]);
        assert_eq!(args_for("alacritty -e"), ["-e", "ssh", "host"]);
    }

    #[test]
    fn empty_override_falls_through_to_detection() {
        let launcher = TerminalLauncher::detect(Some(""));
        // We can't assert is_available since CI has no terminal, but at least it
        // shouldn't panic and should not use Custom.
        assert!(!matches!(launcher.backend, Some(Backend::Custom(_))));
    }

    #[test]
    fn applescript_escape_protects_quotes_and_backslashes() {
        assert_eq!(applescript_escape(r#"a\"b"#), r#"a\\\"b"#);
    }
}
