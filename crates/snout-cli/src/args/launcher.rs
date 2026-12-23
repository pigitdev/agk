use std::fs;
use std::io::{self, IsTerminal};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use clap::Parser;

use super::{Cli, Command, preferences, print_help};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Tui,
    Mcp,
    Acp,
    Help,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Tui => "tui",
            Self::Mcp => "mcp",
            Self::Acp => "acp",
            Self::Help => "help",
        }
    }

    fn command(self) -> Result<Option<Command>> {
        if matches!(self, Self::Help) {
            print_help()?;
            return Ok(None);
        }
        Ok(Cli::try_parse_from(["snout", self.name()])?.command)
    }
}

const MODES: [Mode; 4] = [Mode::Tui, Mode::Mcp, Mode::Acp, Mode::Help];

pub(super) fn interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

pub(super) fn choose(force: bool) -> Result<Option<Command>> {
    ensure!(
        interactive(),
        "snout launcher requires an interactive terminal"
    );
    let config = preferences::config_directory();
    let preference = config.as_ref().map(|root| root.join("launch-mode"));

    let previous = preference.as_deref().map(load).transpose()?.flatten();
    if !force && let Some(mode) = previous {
        return mode.command();
    }

    let choices = [
        snout_tui::Interface {
            label: "Terminal UI",
            description: "Chat, models, and sessions",
        },
        snout_tui::Interface {
            label: "MCP server",
            description: "Model and session discovery on stdio",
        },
        snout_tui::Interface {
            label: "ACP agent",
            description: "Connect an editor on stdio",
        },
        snout_tui::Interface {
            label: "Command help",
            description: "Show CLI commands and options",
        },
    ];
    let saved = previous.and_then(|mode| MODES.iter().position(|candidate| *candidate == mode));
    let theme = config.map(|root| root.join("theme.json"));
    let Some((selected, remember)) = snout_tui::choose_interface_with_theme(
        &choices,
        saved,
        preference.is_some(),
        preferences::load_theme(theme.as_deref()),
    )?
    else {
        return Ok(None);
    };
    let mode = MODES[selected];
    if remember && let Some(path) = preference {
        preferences::save(&path, format!("{}\n", mode.name()).as_bytes())
            .context("Save Snout launcher preference")?;
    }

    mode.command()
}

fn load(path: &Path) -> Result<Option<Mode>> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(MODES.into_iter().find(|mode| mode.name() == value.trim())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("Read Snout launcher preference"),
    }
}
