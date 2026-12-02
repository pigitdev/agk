use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;

use super::{Cli, Command, print_help};

#[derive(Clone, Copy)]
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
        Ok(Cli::try_parse_from(["agk", self.name()])?.command)
    }
}

const MODES: [Mode; 4] = [Mode::Tui, Mode::Mcp, Mode::Acp, Mode::Help];

pub(super) fn interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

pub(super) fn choose(force: bool) -> Result<Option<Command>> {
    ensure!(
        interactive(),
        "agk launcher requires an interactive terminal"
    );
    let preference = preference_path();

    if !force
        && let Some(path) = preference.as_deref()
        && let Some(mode) = load(path)?
    {
        return mode.command();
    }

    let input = io::stdin();
    let mut output = io::stderr().lock();
    writeln!(output, "Open AGK")?;
    writeln!(output, "  1  Terminal UI")?;
    writeln!(output, "  2  MCP server (stdio)")?;
    writeln!(output, "  3  ACP agent (stdio)")?;
    writeln!(output, "  4  Command help")?;
    let mut line = String::new();
    let mode = loop {
        write!(output, "Choose a mode [1], q to quit: ")?;
        output.flush()?;
        line.clear();
        if input.read_line(&mut line)? == 0 || line.trim() == "q" {
            return Ok(None);
        }
        let choice = match line.trim() {
            "" => Some(Mode::Tui),
            value => value.parse::<usize>().ok().and_then(|index| {
                index
                    .checked_sub(1)
                    .and_then(|index| MODES.get(index).copied())
            }),
        };
        if let Some(mode) = choice {
            break mode;
        }
        writeln!(output, "Choose 1, 2, 3, or 4.")?;
    };

    if let Some(path) = preference {
        write!(output, "Use {} for future launches? [y/N] ", mode.name())?;
        output.flush()?;
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        if matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            save(&path, mode)?;
        }
    }

    mode.command()
}

fn preference_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("AGK_CONFIG_DIR").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path).join("launch-mode"));
    }
    let root = if cfg!(windows) {
        env::var_os("APPDATA").map(PathBuf::from)
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    };
    root.map(|path| path.join("agk").join("launch-mode"))
}

fn load(path: &Path) -> Result<Option<Mode>> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(MODES.into_iter().find(|mode| mode.name() == value.trim())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("Read AGK launcher preference"),
    }
}

fn save(path: &Path, mode: Mode) -> Result<()> {
    let parent = path
        .parent()
        .context("AGK preference directory is required")?;
    fs::create_dir_all(parent).context("Create AGK preference directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    writeln!(file, "{}", mode.name())?;
    file.persist(path)
        .map_err(|error| error.error)
        .context("Save AGK launcher preference")?;
    Ok(())
}
