//! Copying text to the system clipboard.
//!
//! The system clipboard can block (an X11 owner that never answers, a busy
//! clipboard manager), so copies run on one background thread. That thread
//! also keeps the clipboard open, because on X11 the text is served from this
//! process until another program takes the clipboard. When the system
//! clipboard isn't reachable, such as over SSH, the terminal is asked to copy
//! instead with OSC 52, which nothing can confirm.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::thread;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// How a copy ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Copied {
    /// The system clipboard holds the text.
    System { chars: usize },
    /// The system clipboard isn't reachable; the text comes back so the
    /// terminal can be asked to copy it.
    Unavailable { text: String, reason: String },
}

struct Worker {
    requests: mpsc::Sender<String>,
    results: UnboundedReceiver<Copied>,
}

/// The default clipboard has no thread and copies nothing: the app starts
/// one when it runs, and tests keep this one so they never touch the
/// clipboard of the machine running them. It only reports how many
/// characters each copy had.
#[derive(Default)]
pub(crate) struct Clipboard {
    worker: Option<Worker>,
    pending: usize,
    ready: VecDeque<Copied>,
}

impl Clipboard {
    /// Start the copy thread. Over SSH the system clipboard belongs to the
    /// remote machine, so `remote` sends every copy to the terminal instead.
    pub(crate) fn start(remote: bool) -> Self {
        let (requests, incoming) = mpsc::channel::<String>();
        let (outcomes, results) = unbounded_channel();
        // If the thread can't start, its end of the channel is gone and every
        // copy comes back for the terminal to make.
        let _ = thread::Builder::new()
            .name("clipboard".to_owned())
            .spawn(move || serve(incoming, &outcomes, remote));
        Self {
            worker: Some(Worker { requests, results }),
            pending: 0,
            ready: VecDeque::new(),
        }
    }

    /// Copy `text`. How it ended comes from [`Clipboard::next`].
    pub(crate) fn copy(&mut self, text: String) {
        let Some(worker) = &self.worker else {
            self.ready.push_back(Copied::System {
                chars: text.chars().count(),
            });
            return;
        };
        match worker.requests.send(text) {
            Ok(()) => self.pending += 1,
            Err(failed) => self.ready.push_back(Copied::Unavailable {
                text: failed.0,
                reason: "the clipboard thread stopped".to_owned(),
            }),
        }
    }

    /// Whether a copy hasn't been reported yet.
    pub(crate) fn is_copying(&self) -> bool {
        self.pending > 0 || !self.ready.is_empty()
    }

    /// How the next copy ended.
    pub(crate) async fn next(&mut self) -> Copied {
        if let Some(copied) = self.ready.pop_front() {
            return copied;
        }
        let received = match &mut self.worker {
            Some(worker) if self.pending > 0 => worker.results.recv().await,
            _ => std::future::pending().await,
        };
        self.pending = self.pending.saturating_sub(1);
        received.unwrap_or_else(|| Copied::Unavailable {
            text: String::new(),
            reason: "the clipboard thread stopped".to_owned(),
        })
    }
}

fn serve(incoming: mpsc::Receiver<String>, outcomes: &UnboundedSender<Copied>, remote: bool) {
    let mut clipboard: Option<arboard::Clipboard> = None;
    for text in incoming {
        let outcome = if remote {
            Copied::Unavailable {
                text,
                reason: "over SSH the terminal copies".to_owned(),
            }
        } else {
            copy_with(&mut clipboard, text)
        };
        if outcomes.send(outcome).is_err() {
            return;
        }
    }
}

fn copy_with(clipboard: &mut Option<arboard::Clipboard>, text: String) -> Copied {
    let open = match clipboard {
        Some(open) => open,
        None => match arboard::Clipboard::new() {
            Ok(opened) => clipboard.insert(opened),
            Err(error) => {
                return Copied::Unavailable {
                    text,
                    reason: error.to_string(),
                };
            }
        },
    };
    let chars = text.chars().count();
    match open.set_text(text.as_str()) {
        Ok(()) => Copied::System { chars },
        Err(error) => {
            // A clipboard that failed once may have lost its connection.
            *clipboard = None;
            Copied::Unavailable {
                text,
                reason: error.to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_clipboard_without_a_thread_reports_each_copy() {
        let mut clipboard = Clipboard::default();
        assert!(!clipboard.is_copying());
        clipboard.copy("héllo".to_owned());
        assert!(clipboard.is_copying());
        assert_eq!(clipboard.next().await, Copied::System { chars: 5 });
        assert!(!clipboard.is_copying());
    }

    #[tokio::test]
    async fn a_remote_clipboard_hands_the_text_back_for_the_terminal() {
        let mut clipboard = Clipboard::start(true);
        clipboard.copy("over ssh".to_owned());
        assert!(matches!(
            clipboard.next().await,
            Copied::Unavailable { text, .. } if text == "over ssh"
        ));
        assert!(!clipboard.is_copying());
    }
}
