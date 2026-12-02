use std::io::{self, IsTerminal, Stdout, stdout};

use anyhow::{Result, ensure};
use crossterm::{
    cursor::Show,
    event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture},
    execute,
    terminal::{
        Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
        enable_raw_mode,
    },
};
use ratatui::{Terminal, backend::CrosstermBackend};

pub(crate) struct Screen {
    pub terminal: Terminal<CrosstermBackend<Stdout>>,
}

pub(crate) fn copy_transcript_selection(text: &str) -> Result<()> {
    execute!(
        stdout(),
        crossterm::clipboard::CopyToClipboard::to_clipboard_from(text)
    )?;
    Ok(())
}

impl Screen {
    pub fn open(mouse: bool) -> Result<Self> {
        ensure!(
            io::stdin().is_terminal() && stdout().is_terminal(),
            "agk tui requires an interactive terminal"
        );
        enable_raw_mode()?;
        let terminal = (|| {
            execute!(
                stdout(),
                EnterAlternateScreen,
                Clear(ClearType::All),
                EnableBracketedPaste
            )?;
            if mouse {
                execute!(stdout(), EnableMouseCapture)?;
            }
            Terminal::new(CrosstermBackend::new(stdout()))
        })();
        match terminal {
            Ok(terminal) => Ok(Self { terminal }),
            Err(error) => {
                restore();
                Err(error.into())
            }
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore();
    }
}

fn restore() {
    let _ = disable_raw_mode();
    let _ = execute!(
        stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        Show
    );
}
