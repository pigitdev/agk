use crate::app::App;
use crate::bindings::Action;

impl App<'_> {
    /// `n` or Enter on "+ New plan": start `/plan ` in the composer and move
    /// there. Words already typed become the plan's request; a command typed
    /// there is swapped out, and undo brings it back.
    pub(crate) fn start_new_plan(&mut self) {
        let draft = self.composer.text().trim().to_owned();
        let command = draft.starts_with('/');
        let text = if draft.is_empty() || command {
            "/plan ".to_owned()
        } else {
            format!("/plan {draft}")
        };
        self.composer.edit_draft(&text);
        self.slash_hidden = true;
        self.plans.focused = false;
        self.plans.zoomed = false;
        if command && draft != "/plan" {
            self.flash(Action::Undo.hint("brings back what you had typed"));
        }
    }
}
