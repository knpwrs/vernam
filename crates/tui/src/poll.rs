//! Polls: the GUI's "New poll" form (`views::poll::PollForm`, after
//! Desktop's), and how a poll reads in the timeline.

use signal_store::{POLL_OPTION_MAX, POLL_OPTIONS_MAX, POLL_OPTIONS_MIN, POLL_QUESTION_MAX_SEND, Poll};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::input::Input;

/// A row of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Question,
    Option(usize),
    AllowMultiple,
    Send,
}

#[derive(Debug, Clone)]
pub struct PollForm {
    pub question: Input,
    pub options: Vec<Input>,
    /// Desktop starts with multiple votes allowed.
    pub allow_multiple: bool,
    pub row: Row,
    /// Why Send didn't, till the next change.
    pub error: Option<&'static str>,
}

impl Default for PollForm {
    fn default() -> Self {
        Self {
            question: Input::default(),
            // Desktop starts with two empty options.
            options: vec![Input::default(); POLL_OPTIONS_MIN],
            allow_multiple: true,
            row: Row::Question,
            error: None,
        }
    }
}

impl PollForm {
    /// The rows in order.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Question];
        rows.extend((0..self.options.len()).map(Row::Option));
        rows.extend([Row::AllowMultiple, Row::Send]);
        rows
    }

    pub fn step(&mut self, by: isize) {
        let rows = self.rows();
        let at = rows.iter().position(|r| *r == self.row).unwrap_or(0) as isize;
        self.row = rows[(at + by).rem_euclid(rows.len() as isize) as usize];
    }

    /// The field being typed in, if the row is one.
    pub fn field(&mut self) -> Option<&mut Input> {
        match self.row {
            Row::Question => Some(&mut self.question),
            Row::Option(ix) => self.options.get_mut(ix),
            _ => None,
        }
    }

    /// After an edit to the field on the row: held to its limit (Desktop's
    /// `maxLengthCount`), and the options grow and shrink.
    pub fn changed(&mut self) {
        self.error = None;
        let max = if self.row == Row::Question { POLL_QUESTION_MAX_SEND } else { POLL_OPTION_MAX };
        if let Some(field) = self.field()
            && field.text().graphemes(true).count() > max
        {
            let cut: String = field.text().graphemes(true).take(max).collect();
            field.set(&cut);
        }
        if let Row::Option(ix) = self.row {
            self.option_changed(ix);
        }
    }

    /// Desktop's `computeOptionsAfterChange`, as the GUI's
    /// `on_option_changed`: typing in the last option adds an empty one (up
    /// to 10); emptying one in the middle removes it, and emptying the one
    /// before an empty last removes the last (down to 2).
    fn option_changed(&mut self, ix: usize) {
        let filled = |o: &Input| !o.text().trim().is_empty();
        let has_text = filled(&self.options[ix]);
        let len = self.options.len();
        let last = ix + 1 == len;
        if last && has_text && len < POLL_OPTIONS_MAX {
            self.options.push(Input::default());
        }
        let len = self.options.len();
        let mut removed = None;
        if ix + 2 == len && !has_text && len > POLL_OPTIONS_MIN && !filled(&self.options[len - 1]) {
            self.options.pop();
            removed = Some(self.options.len());
        }
        if !last && !has_text && self.options.len() > POLL_OPTIONS_MIN && removed.is_none() {
            self.options.remove(ix);
            removed = Some(ix);
            if self.options.last().is_some_and(filled) && self.options.len() < POLL_OPTIONS_MAX {
                self.options.push(Input::default());
            }
        }
        if let Some(removed) = removed {
            self.row = Row::Option(removed.min(self.options.len() - 1));
        }
    }

    /// The question and options as typed.
    pub fn values(&self) -> (String, Vec<String>) {
        (self.question.text().to_owned(), self.options.iter().map(|o| o.text().to_owned()).collect())
    }
}

/// Desktop's status line under the question (the GUI's `status_text`).
pub fn status_text(poll: &Poll) -> &'static str {
    if poll.ended {
        "Poll · Final results"
    } else if poll.allow_multiple {
        "Poll · Select one or more"
    } else {
        "Poll · Select one"
    }
}

/// `/vote`'s numbers (from 1, as the timeline shows them) as the options
/// to send (from 0), or why they won't do. None takes our vote back.
pub fn parse_vote(args: &str, poll: &Poll) -> Result<Vec<u32>, String> {
    let mut chosen: Vec<u32> = Vec::new();
    for word in args.split([' ', ',']).filter(|w| !w.is_empty()) {
        let number: usize = word.parse().map_err(|_| format!("Not an option number: {word}"))?;
        if number == 0 || number > poll.options.len() {
            return Err(format!("The poll's options are 1 to {}", poll.options.len()));
        }
        let index = (number - 1) as u32;
        if !chosen.contains(&index) {
            chosen.push(index);
        }
    }
    if chosen.len() > 1 && !poll.allow_multiple {
        return Err("This poll takes one choice".into());
    }
    chosen.sort_unstable();
    Ok(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_in(form: &mut PollForm, row: Row, text: &str) {
        form.row = row;
        let field = form.field().unwrap();
        field.set(text);
        form.changed();
    }

    #[test]
    fn options_grow_and_shrink_as_desktops_do() {
        let mut form = PollForm::default();
        assert_eq!(form.options.len(), 2);
        type_in(&mut form, Row::Option(0), "Tea");
        assert_eq!(form.options.len(), 2, "not the last");
        type_in(&mut form, Row::Option(1), "Coffee");
        assert_eq!(form.options.len(), 3, "an empty one after the last");
        type_in(&mut form, Row::Option(2), "Water");
        assert_eq!(form.options.len(), 4);
        // Emptied in the middle: gone, and the row stays on the one after.
        type_in(&mut form, Row::Option(1), "");
        assert_eq!(form.values().1, ["Tea", "Water", ""]);
        assert_eq!(form.row, Row::Option(1));
        // Emptied before the empty last: the last goes.
        type_in(&mut form, Row::Option(1), "");
        assert_eq!(form.values().1, ["Tea", ""]);
    }

    #[test]
    fn fields_stop_at_desktops_limits() {
        let mut form = PollForm::default();
        type_in(&mut form, Row::Question, &"q".repeat(150));
        assert_eq!(form.question.text().len(), POLL_QUESTION_MAX_SEND);
    }

    #[test]
    fn votes_are_numbered_from_one() {
        let poll = |allow_multiple| Poll { question: "?".into(), options: vec!["a".into(), "b".into(), "c".into()], allow_multiple, votes: Vec::new(), ended: false, reached: None };
        assert_eq!(parse_vote("3 1", &poll(true)), Ok(vec![0, 2]));
        assert_eq!(parse_vote("2,2", &poll(false)), Ok(vec![1]));
        assert_eq!(parse_vote("", &poll(false)), Ok(vec![]), "takes the vote back");
        assert!(parse_vote("1 2", &poll(false)).is_err());
        assert!(parse_vote("4", &poll(true)).is_err());
        assert!(parse_vote("x", &poll(true)).is_err());
    }
}
