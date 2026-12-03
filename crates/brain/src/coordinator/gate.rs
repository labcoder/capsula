use std::fmt;

#[derive(Default)]
pub(super) struct ReplyGate {
    after_error: bool,
    response: Response,
}

#[derive(Default)]
pub(super) enum Response {
    #[default]
    Reply,
    Held(Held),
    Notes(super::Paragraph),
}

#[derive(Default)]
pub(super) struct Held {
    pub(super) text: String,
    closes: Vec<usize>,
}

impl Held {
    pub(super) fn close(&mut self) {
        let at = self.text.len();
        if self.closes.last() != Some(&at) {
            self.closes.push(at);
        }
    }

    pub(super) fn parts(&self) -> impl Iterator<Item = (&str, bool)> {
        let mut start = 0;
        self.closes
            .iter()
            .map(|&end| (end, true))
            .chain(std::iter::once((self.text.len(), false)))
            .filter_map(move |(end, closed)| {
                let text = &self.text[start..end];
                start = end;
                (closed || !text.is_empty()).then_some((text, closed))
            })
    }
}

impl ReplyGate {
    pub(super) fn holding(&self) -> bool {
        matches!(self.response, Response::Held(_))
    }

    pub(super) fn response(&mut self) -> &mut Response {
        &mut self.response
    }

    pub(super) fn after_error() -> Self {
        Self {
            after_error: true,
            response: Response::Held(Held::default()),
        }
    }

    pub(super) fn withdrawn(&mut self) {
        self.response = if self.after_error {
            Response::Held(Held::default())
        } else {
            Response::Reply
        };
    }

    pub(super) fn calls_tool(&mut self) -> Option<Held> {
        if self.holding() {
            let held = self.take_held();
            self.response = Response::Notes(super::Paragraph::default());
            held
        } else {
            None
        }
    }

    pub(super) fn take_held(&mut self) -> Option<Held> {
        if self.holding()
            && let Response::Held(held) = std::mem::take(&mut self.response)
        {
            return (!held.text.is_empty() || !held.closes.is_empty()).then_some(held);
        }
        None
    }
}

impl fmt::Debug for ReplyGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (state, bytes) = match &self.response {
            Response::Reply => ("reply", 0),
            Response::Held(held) => ("held", held.text.len()),
            Response::Notes(_) => ("notes", 0),
        };
        f.debug_struct("ReplyGate")
            .field("state", &state)
            .field("after_error", &self.after_error)
            .field("bytes", &bytes)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rebuilt_response_holds_only_the_new_attempt_and_retains_item_ends() {
        let mut gate = ReplyGate::after_error();
        let Response::Held(held) = gate.response() else {
            panic!("held after an error");
        };
        held.text.push_str("old attempt secret");
        crate::test_support::assert_no_preview(&format!("{gate:?}"), "old attempt secret");
        gate.withdrawn();
        let Response::Held(held) = gate.response() else {
            panic!("same round still follows an error");
        };
        held.close();
        held.text.push_str("café");
        held.close();
        held.close();
        held.text.push_str("fin");
        let retained = gate.take_held().expect("reply");
        assert_eq!(
            retained.parts().collect::<Vec<_>>(),
            [("", true), ("café", true), ("fin", false)]
        );
    }
}
