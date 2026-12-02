use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

pub(super) struct Pointer<T> {
    pressed: Option<(T, Position)>,
    position: Option<Position>,
}

impl<T: Clone + Eq> Default for Pointer<T> {
    fn default() -> Self {
        Self {
            pressed: None,
            position: None,
        }
    }
}

impl<T: Clone + Eq> Pointer<T> {
    pub fn click(&mut self, event: MouseEvent, targets: &[(Rect, T)]) -> Option<T> {
        let position = Position::new(event.column, event.row);
        self.position = Some(position);
        let target = || {
            targets
                .iter()
                .find(|(area, _)| area.contains(position))
                .map(|(_, id)| id)
        };
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) if event.modifiers.is_empty() => {
                self.pressed = target().map(|target| (target.clone(), position));
                None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let (pressed, origin) = self.pressed.take()?;
                (position == origin && target() == Some(&pressed) && event.modifiers.is_empty())
                    .then_some(pressed)
            }
            MouseEventKind::Drag(_)
            | MouseEventKind::Down(_)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown => {
                self.pressed = None;
                None
            }
            _ => None,
        }
    }

    pub fn hovers(&self, area: Rect) -> bool {
        self.position
            .is_some_and(|position| area.contains(position))
    }

    pub fn reset(&mut self) {
        self.pressed = None;
        self.position = None;
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;

    use super::*;

    #[test]
    fn a_drag_or_moving_call_cannot_toggle_disclosure() {
        let mut pointer = Pointer::default();
        let event = |kind, row| MouseEvent {
            kind,
            column: 4,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let rows = [(Rect::new(0, 1, 12, 1), "call-1")];
        let left = MouseButton::Left;
        assert_eq!(
            pointer.click(event(MouseEventKind::Down(left), 1), &rows),
            None
        );
        assert_eq!(
            pointer.click(event(MouseEventKind::Drag(left), 1), &rows),
            None
        );
        assert_eq!(
            pointer.click(event(MouseEventKind::Up(left), 1), &rows),
            None
        );
        pointer.click(event(MouseEventKind::Down(left), 1), &rows);
        assert_eq!(
            pointer.click(event(MouseEventKind::Up(left), 1), &[(rows[0].0, "call-2")]),
            None
        );
        pointer.click(event(MouseEventKind::Down(left), 1), &rows);
        assert_eq!(
            pointer.click(event(MouseEventKind::Up(left), 1), &rows),
            Some("call-1")
        );
    }
}
