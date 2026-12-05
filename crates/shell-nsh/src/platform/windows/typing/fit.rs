//! The panel's placement for one opening: the newest the dock confirmed, the one whose region is
//! installed, and the one shaping step allowed out at a time.

/// Generic over the placement so its ordering rules are tested without the dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fit<P> {
    wanted: Option<P>,
    installed: Option<P>,
    out: bool,
}

impl<P> Default for Fit<P> {
    fn default() -> Self {
        Self {
            wanted: None,
            installed: None,
            out: false,
        }
    }
}

/// What a shaping step's answer means for the opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fitted<P> {
    /// The newest placement's region is installed.
    Current(P),
    /// The dock confirmed a newer placement meanwhile: shape again.
    Again,
    /// The placement is gone, or the deadline passed.
    Lost,
}

impl<P: Copy + PartialEq> Fit<P> {
    /// The dock confirmed `place`; false when it is the one already wanted.
    pub(super) fn want(&mut self, place: P) -> bool {
        self.wanted.replace(place) != Some(place)
    }

    /// Where the frame answer opens the panel: the placement the dock last confirmed for this
    /// opening, if any; a newer one is still on its way and moves the panel when it lands.
    pub(super) fn open(&mut self, frame: P) -> P {
        *self.wanted.get_or_insert(frame)
    }

    pub(super) fn wanted(&self) -> Option<P> {
        self.wanted
    }

    /// Whether a shaping step may go out now: one at a time, and it follows the newest placement.
    pub(super) fn start(&mut self) -> bool {
        !std::mem::replace(&mut self.out, true)
    }

    /// The step's answer: the placement it installed, stale or not, or none once it is gone.
    pub(super) fn answer(&mut self, installed: Option<P>) -> Fitted<P> {
        self.out = false;
        self.installed = installed;
        match installed {
            Some(place) if self.wanted == Some(place) => Fitted::Current(place),
            Some(_) => Fitted::Again,
            None => Fitted::Lost,
        }
    }

    /// Whether the newest placement's region is installed and no step may change it, so the panel
    /// may take the pointer.
    pub(super) fn current(&self) -> bool {
        !self.out && self.installed.is_some() && self.installed == self.wanted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placement_confirmed_before_the_frame_answer_opens_the_panel() {
        let mut fit = Fit::default();
        assert_eq!(fit.open('a'), 'a', "nothing newer");
        let mut fit = Fit::default();
        assert!(fit.want('b'));
        assert_eq!(fit.open('a'), 'b', "the older frame cannot move it back");
        assert_eq!(fit.wanted(), Some('b'));
    }

    #[test]
    fn one_step_follows_two_quick_moves_and_a_stale_answer_shapes_again() {
        let mut fit = Fit::default();
        fit.open('a');
        assert!(fit.start());
        assert!(fit.want('b') && fit.want('c'));
        assert!(
            !fit.start(),
            "the step already out follows the newest placement"
        );
        assert_eq!(fit.answer(Some('b')), Fitted::Again);
        assert!(!fit.current(), "a stale region never takes the pointer");
        assert!(fit.start());
        assert_eq!(fit.answer(Some('c')), Fitted::Current('c'));
        assert!(fit.current());
        assert!(!fit.want('c'), "the same placement asks for nothing");
    }

    #[test]
    fn a_move_after_shaping_withholds_the_pointer_until_its_region_is_installed() {
        let mut fit = Fit::default();
        fit.open('a');
        assert!(fit.start());
        assert_eq!(fit.answer(Some('a')), Fitted::Current('a'));
        assert!(fit.want('b'));
        assert!(!fit.current());
        assert!(
            fit.start(),
            "nothing is out, so the move starts its own step"
        );
        assert_eq!(fit.answer(None), Fitted::Lost);
        assert!(!fit.current());
        assert!(fit.start(), "the answer ended the step");
    }

    #[test]
    fn a_move_back_while_a_step_is_out_waits_for_the_region_it_installs() {
        let mut fit = Fit::default();
        fit.open('a');
        assert!(fit.start());
        assert_eq!(fit.answer(Some('a')), Fitted::Current('a'));
        assert!(fit.want('b') && fit.start());
        assert!(fit.want('a'));
        assert!(!fit.current(), "the step out may install another region");
        assert_eq!(fit.answer(Some('b')), Fitted::Again);
        assert!(!fit.current(), "b is installed and a is wanted");
        assert!(fit.start());
        assert_eq!(fit.answer(Some('a')), Fitted::Current('a'));
        assert!(fit.current());
    }

    #[test]
    fn a_move_while_the_foreground_is_taken_is_shaped_once_the_field_holds_it() {
        let mut fit = Fit::default();
        fit.open('a');
        assert!(fit.start());
        assert_eq!(fit.answer(Some('a')), Fitted::Current('a'));
        // The foreground step is out, not a shaping step: the move is only recorded.
        assert!(fit.want('b'));
        assert!(
            !fit.current(),
            "the field that takes the foreground keeps the pointer off"
        );
        assert!(fit.start(), "and shapes the newest placement");
        assert_eq!(fit.answer(Some('b')), Fitted::Current('b'));
        assert!(fit.current());
    }
}
