// src/tui/search.rs
// `/` search box shared by the list views: type to filter, Enter keeps the filter,
// Esc clears it.

use crossterm::event::KeyCode;
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};

#[derive(Default, Clone)]
pub struct Search {
    pub query: String,
    /// Keys go to the search box.
    pub editing: bool,
}

impl Search {
    pub fn start(&mut self) {
        self.editing = true;
    }

    pub fn clear(&mut self) {
        self.query.clear();
        self.editing = false;
    }

    /// A filter is applied.
    pub fn active(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// Handle a key while editing. Returns true if the query changed.
    pub fn edit(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Char(c) => {
                self.query.push(c);
                true
            }
            KeyCode::Backspace => self.query.pop().is_some(),
            KeyCode::Enter => {
                self.editing = false;
                false
            }
            KeyCode::Esc => {
                let changed = self.active();
                self.clear();
                changed
            }
            _ => false,
        }
    }

    /// Every word of the query appears in at least one field, ignoring case.
    pub fn matches<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> bool {
        if !self.active() {
            return true;
        }
        let text = fields
            .into_iter()
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
            .join("\u{1f}");
        self.query
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }

    /// Footer line while editing or filtering; `None` when there is no search.
    pub fn line(&self, shown: usize, total: usize) -> Option<Line<'static>> {
        if !self.editing && !self.active() {
            return None;
        }
        let dim = Style::default().fg(Color::DarkGray);
        let mut spans = vec![
            Span::styled("/", Style::default().fg(Color::Yellow)),
            Span::raw(self.query.clone()),
        ];
        if self.editing {
            spans.push(Span::styled("▏", Style::default().fg(Color::Yellow)));
        }
        spans.push(Span::styled(format!("  {shown} of {total}"), dim));
        spans.push(Span::styled(
            if self.editing {
                "  Enter: done | Esc: clear"
            } else {
                "  /: edit | Esc: clear"
            },
            dim,
        ));
        Some(Line::from(spans))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_every_word_in_any_field_ignoring_case() {
        let mut search = Search::default();
        assert!(search.matches(["anything"]));
        for c in "ap down  W01".chars() {
            search.edit(KeyCode::Char(c));
        }
        assert!(search.matches(["AP Down", "Global/W01/Floor 1"]));
        assert!(!search.matches(["AP Down", "Global/W02"]));
        search.edit(KeyCode::Enter);
        assert!(!search.editing && search.active());
        assert!(search.edit(KeyCode::Esc) && !search.active());
    }
}
