//! `/machines` checks run beside the event loop. A host that answers slowly,
//! or never, leaves the terminal free; Esc, a new check, or removing the
//! machine drops the old check, and its `ssh` with it.

use std::future::Future;
use std::pin::Pin;

use futures::future::{AbortHandle, Abortable};
use futures::stream::{FuturesUnordered, StreamExt};

use crate::machines::{MachineCheckResult, MachineChecker};

/// Who a running check reports to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CheckFor {
    /// A saved machine, by name, since its place in the list can move while
    /// the check runs. `announce` flashes the outcome, for a check asked for
    /// with `t`.
    Saved { name: String, announce: bool },
    /// The add or edit form, by the number its check was started with. A
    /// result for an older number is for a host or folder no longer typed.
    Form(u64),
}

/// A check in flight. It ends as `None` when it was stopped.
type Running = Pin<Box<dyn Future<Output = Option<(CheckFor, MachineCheckResult)>>>>;

#[derive(Default)]
pub(super) struct MachineChecks {
    running: FuturesUnordered<Running>,
    saved: Vec<(String, AbortHandle)>,
    form: Option<(u64, AbortHandle)>,
    next_form: u64,
}

impl MachineChecks {
    /// Whether any check is in flight, so the event loop knows to wait on one.
    pub fn is_idle(&self) -> bool {
        self.running.is_empty()
    }

    /// Whether the form's check is running.
    #[cfg(test)]
    pub fn form_running(&self) -> bool {
        self.form.is_some()
    }

    /// Whether the saved machine called `name` is being checked.
    pub fn checking(&self, name: &str) -> bool {
        self.saved
            .iter()
            .any(|(saved, _)| saved.eq_ignore_ascii_case(name))
    }

    /// Start checking a saved machine, unless it is already being checked.
    pub fn start_saved(
        &mut self,
        checker: &MachineChecker,
        name: &str,
        host: String,
        folder: String,
        announce: bool,
    ) -> bool {
        if self.checking(name) {
            return false;
        }
        let target = CheckFor::Saved {
            name: name.to_owned(),
            announce,
        };
        let handle = self.push(target, checker(host, folder));
        self.saved.push((name.to_owned(), handle));
        true
    }

    /// Stop the check for a saved machine, such as one just removed.
    pub fn stop_saved(&mut self, name: &str) {
        self.saved.retain(|(saved, handle)| {
            let matches = saved.eq_ignore_ascii_case(name);
            if matches {
                handle.abort();
            }
            !matches
        });
    }

    /// Start checking what the form holds, stopping any earlier form check.
    /// Returns the number the result will carry.
    pub fn start_form(&mut self, checker: &MachineChecker, host: String, folder: String) -> u64 {
        self.stop_form();
        self.next_form = self.next_form.wrapping_add(1);
        let id = self.next_form;
        let handle = self.push(CheckFor::Form(id), checker(host, folder));
        self.form = Some((id, handle));
        id
    }

    /// Stop the form's check, if one runs.
    pub fn stop_form(&mut self) {
        if let Some((_, handle)) = self.form.take() {
            handle.abort();
        }
    }

    /// The next check to finish. Stopped checks are passed over, so this ends
    /// `None` only when nothing is left.
    pub async fn next(&mut self) -> Option<(CheckFor, MachineCheckResult)> {
        while let Some(finished) = self.running.next().await {
            if let Some((target, result)) = finished {
                self.forget(&target);
                return Some((target, result));
            }
        }
        None
    }

    fn push(
        &mut self,
        target: CheckFor,
        check: Pin<Box<dyn Future<Output = MachineCheckResult>>>,
    ) -> AbortHandle {
        let (handle, registration) = AbortHandle::new_pair();
        let check = Abortable::new(check, registration);
        self.running.push(Box::pin(async move {
            check.await.ok().map(|result| (target, result))
        }));
        handle
    }

    fn forget(&mut self, target: &CheckFor) {
        match target {
            CheckFor::Saved { name, .. } => self
                .saved
                .retain(|(saved, _)| !saved.eq_ignore_ascii_case(name)),
            CheckFor::Form(id) => {
                if self.form.as_ref().is_some_and(|(form, _)| form == id) {
                    self.form = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    /// A check that never answers, and notes when it is dropped.
    struct Silent(Rc<Cell<bool>>);

    impl Future for Silent {
        type Output = MachineCheckResult;

        fn poll(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            std::task::Poll::Pending
        }
    }

    impl Drop for Silent {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    fn offline(detail: &str) -> MachineCheckResult {
        MachineCheckResult::Offline {
            detail: detail.to_owned(),
        }
    }

    #[tokio::test]
    async fn a_stopped_check_is_dropped_and_never_reported() {
        let dropped = Rc::new(Cell::new(false));
        let flag = Rc::clone(&dropped);
        let silent = move |_: String, _: String| {
            Box::pin(Silent(Rc::clone(&flag))) as Pin<Box<dyn Future<Output = _>>>
        };
        let answers = |host: String, _: String| {
            Box::pin(async move { offline(&host) }) as Pin<Box<dyn Future<Output = _>>>
        };

        let mut checks = MachineChecks::default();
        let first = checks.start_form(&silent, "slow-box".to_owned(), "~/w".to_owned());
        let second = checks.start_form(&answers, "fast-box".to_owned(), "~/w".to_owned());
        assert_ne!(first, second);

        let (target, result) = checks.next().await.expect("the second check answers");
        assert_eq!(target, CheckFor::Form(second));
        assert_eq!(result, offline("fast-box"));
        assert!(dropped.get(), "the first check was dropped");
        assert!(checks.is_idle());
        assert_eq!(checks.next().await, None);
    }

    #[tokio::test]
    async fn a_saved_machine_is_checked_once_at_a_time_and_can_be_stopped() {
        let answers = |host: String, _: String| {
            Box::pin(async move { offline(&host) }) as Pin<Box<dyn Future<Output = _>>>
        };
        let mut checks = MachineChecks::default();
        assert!(checks.start_saved(&answers, "Build-Box", "b".to_owned(), "~".to_owned(), true));
        assert!(!checks.start_saved(&answers, "build-box", "b".to_owned(), "~".to_owned(), false));
        assert!(checks.checking("BUILD-BOX"));
        assert!(checks.start_saved(&answers, "gpu-1", "g".to_owned(), "~".to_owned(), false));
        checks.stop_saved("build-box");
        assert!(!checks.checking("build-box"));

        let (target, _) = checks.next().await.expect("gpu-1 answers");
        assert_eq!(
            target,
            CheckFor::Saved {
                name: "gpu-1".to_owned(),
                announce: false
            }
        );
        assert_eq!(checks.next().await, None);
    }
}
