use std::io::{self, IsTerminal, Stdout, Write, stdout};
use std::sync::{
    Once,
    atomic::{AtomicU8, Ordering},
};

use anyhow::{Result, ensure};
use crossterm::{
    cursor::Show,
    event::{
        DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{
        BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen,
        LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
        supports_keyboard_enhancement,
    },
};
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal, backend::CrosstermBackend};

pub(crate) mod links;

pub(crate) struct Screen {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    mouse: bool,
    enhanced_keyboard: bool,
    title: String,
    linked: Vec<Rect>,
}

const ACTIVE: u8 = 1;
const KEYBOARD: u8 = 2;
static MODES: AtomicU8 = AtomicU8::new(0);

pub(crate) fn copy_transcript_selection(text: &str) -> Result<()> {
    execute!(
        stdout(),
        crossterm::clipboard::CopyToClipboard::to_clipboard_from(text)
    )?;
    Ok(())
}

impl Screen {
    pub fn title(&mut self, title: &str) -> Result<()> {
        if self.title != title {
            execute!(self.terminal.backend_mut(), SetTitle(title))?;
            self.title = title.to_owned();
        }
        Ok(())
    }

    pub fn bell(&mut self) -> Result<()> {
        let output = self.terminal.backend_mut();
        output.write_all(b"\x07")?;
        output.flush()?;
        Ok(())
    }

    pub fn draw(&mut self, render: impl FnOnce(&mut Frame<'_>)) -> Result<()> {
        self.draw_linked(|frame, _| render(frame))
    }

    pub fn draw_linked(
        &mut self,
        render: impl FnOnce(&mut Frame<'_>, &mut links::Links),
    ) -> Result<()> {
        execute!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
        let mut links = links::Links::default();
        let drawn = self
            .terminal
            .draw(|frame| render(frame, &mut links))
            .map(|completed| links.prepare(completed.buffer, &mut self.linked))
            .and_then(|groups| links::LinkCells::draw(groups, self.terminal.backend_mut()));
        let ended = execute!(self.terminal.backend_mut(), EndSynchronizedUpdate);
        drawn?;
        ended?;
        Ok(())
    }

    pub fn clear(&mut self) -> Result<()> {
        // Resizing the fullscreen viewport clears it and invalidates the old
        // render buffer without asking the terminal for its cursor position.
        self.terminal.resize(self.terminal.size()?.into())?;
        Ok(())
    }

    pub fn open(mouse: bool) -> Result<Self> {
        ensure!(
            io::stdin().is_terminal() && stdout().is_terminal(),
            "snout tui requires an interactive terminal"
        );
        install_panic_hook();
        let enhanced_keyboard = supports_keyboard_enhancement().unwrap_or(false);
        activate(mouse, enhanced_keyboard)?;
        let terminal = Terminal::new(CrosstermBackend::new(stdout())).inspect_err(|_| restore())?;
        Ok(Self {
            terminal,
            mouse,
            enhanced_keyboard,
            title: String::new(),
            linked: Vec::new(),
        })
    }

    pub fn relinquish(&self) {
        restore();
    }

    pub fn resume(&mut self) -> Result<()> {
        activate(self.mouse, self.enhanced_keyboard)?;
        self.title.clear();
        self.clear()
    }

    #[cfg(unix)]
    pub fn with_cooked_terminal<T>(
        &mut self,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<Result<T>> {
        self.relinquish();
        let outcome = action();
        self.resume()?;
        Ok(outcome)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore();
    }
}

fn activate(mouse: bool, enhanced_keyboard: bool) -> io::Result<()> {
    enable_raw_mode()?;
    MODES.store(ACTIVE, Ordering::Release);
    let activated = (|| {
        stdout().write_all(b"\x1b[22;2t")?;
        execute!(
            stdout(),
            EnterAlternateScreen,
            Clear(ClearType::All),
            EnableBracketedPaste
        )?;
        if mouse {
            execute!(stdout(), EnableMouseCapture)?;
        }
        execute!(stdout(), EnableFocusChange)?;
        if enhanced_keyboard {
            execute!(
                stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )?;
            MODES.store(ACTIVE | KEYBOARD, Ordering::Release);
        }
        Ok(())
    })();
    if activated.is_err() {
        restore();
    }
    activated
}

fn install_panic_hook() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            previous(info);
        }));
    });
}

fn restore() {
    let modes = MODES.swap(0, Ordering::AcqRel);
    if modes == 0 {
        return;
    }
    if modes & KEYBOARD != 0 {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = disable_raw_mode();
    let _ = execute!(
        stdout(),
        EndSynchronizedUpdate,
        DisableFocusChange,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        Show
    );
    let _ = stdout()
        .write_all(b"\x1b[23;2t")
        .and_then(|()| stdout().flush());
}
