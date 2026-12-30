use crate::error::{validate_package_name, Result, WaxError};
use clap::{Args, Subcommand};
use std::process::Command;

#[derive(Args)]
pub struct Services {
    /// Manage system units instead of per-user services.
    #[arg(long, global = true, conflicts_with = "user")]
    system: bool,
    /// Manage units in the current user's systemd session.
    #[arg(long, global = true)]
    user: bool,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// List service units and their startup configuration.
    List,
    /// Start now and enable at login or boot.
    Start { name: String },
    /// Stop now and disable automatic startup.
    Stop { name: String },
    /// Restart an existing service.
    Restart { name: String },
    /// Show service state and recent log entries.
    #[command(alias = "info")]
    Status { name: String },
}

impl Services {
    pub fn run(self) -> Result<()> {
        let (args, name): (&[&str], _) = match self.action.unwrap_or(Action::List) {
            Action::List => (&["list-unit-files", "--type=service"], None),
            Action::Start { name } => (&["enable", "--now"], Some(name)),
            Action::Stop { name } => (&["disable", "--now"], Some(name)),
            Action::Restart { name } => (&["restart"], Some(name)),
            Action::Status { name } => (&["status"], Some(name)),
        };
        let tailscale = matches!(name.as_deref(), Some("tailscale" | "tailscaled"));
        let system =
            self.system || (!self.user && (crate::sudo::is_running_as_root() || tailscale));
        let mut cmd = Command::new("systemctl");
        cmd.arg(if system { "--system" } else { "--user" })
            .arg("--no-pager")
            .args(args);
        if let Some(name) = name {
            validate_package_name(&name)?;
            if name.contains('/') || name.starts_with('-') {
                return Err(WaxError::InvalidInput(format!(
                    "Invalid service name: {name}"
                )));
            }
            let unit = if tailscale { "tailscaled" } else { &name };
            let unit = format!("{}.service", unit.trim_end_matches(".service"));
            // Never register a user-writable bottle as a root service.
            if system || name.ends_with(".service") {
                cmd.arg(unit);
            } else {
                let file = format!("sh.brew.{name}.service");
                let home = crate::ui::dirs::home_dir()?;
                let prefixes = [
                    home.join(".local/wax"),
                    home.join(".linuxbrew"),
                    "/home/linuxbrew/.linuxbrew".into(),
                    "/usr/local".into(),
                ];
                let bottle = prefixes
                    .iter()
                    .map(|p| p.join("opt").join(&name).join(&file))
                    .find(|p| p.is_file());
                match bottle {
                    Some(path) if args[0] == "enable" => cmd.arg(path),
                    Some(_) => cmd.arg(file),
                    None => cmd.arg(unit),
                };
            }
        }
        let status = cmd
            .status()
            .map_err(|e| WaxError::ServiceError(format!("Cannot run systemctl: {e}")))?;
        if !status.success() {
            return Err(WaxError::ServiceError(format!(
                "systemctl {} failed ({status})",
                args[0]
            )));
        }
        Ok(())
    }
}
