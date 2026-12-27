//! A row of answers: a centred row of buttons, each of which gives one answer.

use std::time::{Duration, Instant};

use canopy::{
    Context, NodeId, Register, Setup, ViewContext, Widget,
    commands::{CommandCall, CommandStatus, CommandTarget},
    derive_commands,
    error::{Error, Result},
    geom::Size,
    input::{
        FrameworkBindingGroup,
        key::{Empty, Key, KeyCode},
    },
    layout::{Align, Direction, FrameMode, Layout, MeasureConstraints, Measurement, Sizing},
    tree::{FocusDirection, FocusScope},
};

use crate::{Button, ButtonLook};

/// Columns between two answers.
const GAP: u32 = 2;

/// One answer of a row: a label, the key that gives it, and the call it posts.
#[derive(Clone, Debug)]
pub struct Answer {
    /// Label of the button.
    label: String,
    /// Key that gives the answer, in ASCII lower case.
    key: Option<char>,
    /// Call that the answer posts.
    call: CommandCall,
}

impl Answer {
    /// An answer whose key is the first character of `label`, in ASCII lower
    /// case. A label that is empty, or that starts with a character that is
    /// not ASCII alphanumeric, gives no key.
    pub fn new(label: impl Into<String>, call: CommandCall) -> Self {
        let label = label.into();
        let key = label
            .chars()
            .next()
            .filter(char::is_ascii_alphanumeric)
            .map(|key| key.to_ascii_lowercase());
        Self { label, key, call }
    }

    /// Replace the key, or remove it with `None`. The key is stored in ASCII
    /// lower case.
    #[must_use]
    pub fn with_key(mut self, key: Option<char>) -> Self {
        self.key = key.map(|key| key.to_ascii_lowercase());
        self
    }

    /// Return the label of the button.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Return the key that gives the answer, in ASCII lower case.
    pub fn key(&self) -> Option<char> {
        self.key
    }

    /// Return the call that the answer posts.
    pub fn call(&self) -> &CommandCall {
        &self.call
    }

    /// Return whether a typed `character` names this answer. Case does not
    /// count for an ASCII letter.
    fn named_by(&self, character: char) -> bool {
        self.key
            .is_some_and(|key| key.eq_ignore_ascii_case(&character))
    }
}

/// Whether a row of answers acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arming {
    /// The answers act.
    Armed,
    /// The answers act from this time.
    Until(Instant),
}

impl Arming {
    /// Return whether the answers act at `now`.
    fn armed(self, now: Instant) -> bool {
        match self {
            Self::Armed => true,
            Self::Until(at) => now >= at,
        }
    }

    /// Return the wait left at `now`, or arm once the wait is over.
    fn wait(&mut self, now: Instant) -> Option<Duration> {
        let Self::Until(at) = *self else {
            return None;
        };
        let wait = at.saturating_duration_since(now);
        if wait.is_zero() {
            *self = Self::Armed;
            return None;
        }
        Some(wait)
    }
}

/// A centred row of buttons, one for each answer.
///
/// Each button posts [`Answers::give`] with its index, aimed at the row, and
/// the row posts the call of the answer. The key of each answer gives it too:
/// the row takes a plain character that names an answer. These keys depend on
/// the labels, so they are not bindings, and help does not list them. Each
/// button marks its key in its label.
///
/// [`Answers::arm_after`] makes the row ignore every answer for a while, so a
/// key pressed for the view below does not answer a question that has just
/// opened. Until then the buttons show as disabled, and the row takes a key
/// that names an answer and does nothing with it.
///
/// The row measures to the width of its buttons and the height of one button,
/// and fills the width it is given, with the buttons centred as a group.
pub struct Answers {
    /// How each button draws.
    look: ButtonLook,
    /// The answers, left to right.
    answers: Vec<Answer>,
    /// The button of each answer, left to right.
    buttons: Vec<NodeId>,
    /// Whether the answers act, or the time from which they do.
    arming: Arming,
}

/// What a row of answers shows: its answers, their buttons, and its arming.
pub struct Shown {
    /// The answers, left to right.
    answers: Vec<Answer>,
    /// The button of each answer, left to right.
    buttons: Vec<NodeId>,
    /// Whether the answers act, or the time from which they do.
    arming: Arming,
}

impl Default for Answers {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl Answers {
    /// The framework group of a row of answers: Enter, Space, and a click give
    /// the focused answer, and the arrows move between answers. A dialog
    /// admits it beside its own group.
    pub const BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("answers");

    /// Build an empty row of solid buttons.
    pub fn new() -> Self {
        Self {
            look: ButtonLook::Solid,
            answers: Vec::new(),
            buttons: Vec::new(),
            arming: Arming::Armed,
        }
    }

    /// Draw each button in `look`.
    #[must_use]
    pub fn with_look(mut self, look: ButtonLook) -> Self {
        self.look = look;
        self
    }

    /// Show `answers`, left to right, in place of the current ones. `ctx` is
    /// the context of the row. The row is armed until
    /// [`Answers::arm_after`] says otherwise.
    ///
    /// Two answers with the same key are refused, and the row keeps its
    /// current answers. The old buttons go and the new ones come in one tree
    /// edit, so a failure keeps the current answers too.
    pub fn set(&mut self, ctx: &mut dyn Context, answers: Vec<Answer>) -> Result<()> {
        for (index, answer) in answers.iter().enumerate() {
            if let Some(key) = answer.key
                && answers[..index].iter().any(|other| other.key == Some(key))
            {
                return Err(Error::Invalid(format!("two answers take the key {key:?}")));
            }
        }
        let row = ctx.node_id();
        let look = self.look;
        let old = &self.buttons;
        self.buttons = ctx.edit_structure(|ctx| {
            for button in old {
                ctx.remove_subtree(*button)?;
            }
            let mut buttons = Vec::with_capacity(answers.len());
            for (index, answer) in answers.iter().enumerate() {
                let call = Self::call_give(index).with_target(CommandTarget::Exact(row));
                let mut button = Button::new(answer.label.as_str())
                    .with_look(look)
                    .with_command(call);
                if let Some(key) = answer.key {
                    button = button.with_accelerator(key);
                }
                buttons.push(ctx.add_child(row, button)?.into());
            }
            Ok(buttons)
        })?;
        self.answers = answers;
        self.arming = Arming::Armed;
        Ok(())
    }

    /// Return what the row shows, so a dialog can put it back with
    /// [`Answers::restore`].
    pub(crate) fn shown(&self) -> Shown {
        Shown {
            answers: self.answers.clone(),
            buttons: self.buttons.clone(),
            arming: self.arming,
        }
    }

    /// Show what [`Answers::shown`] returned, once the rollback of the tree
    /// edit that replaced it has put its buttons back.
    pub(crate) fn restore(&mut self, shown: Shown) {
        let Shown {
            answers,
            buttons,
            arming,
        } = shown;
        self.answers = answers;
        self.buttons = buttons;
        self.arming = arming;
    }

    /// Return the button of the answer at `index`.
    pub fn button(&self, index: usize) -> Option<NodeId> {
        self.buttons.get(index).copied()
    }

    /// Ignore every answer for `delay` from now. `ctx` is the context of the
    /// row. The buttons show as disabled until then.
    pub fn arm_after(&mut self, ctx: &mut dyn Context, delay: Duration) -> Result<()> {
        self.arming = Arming::Until(ctx.now() + delay);
        // The poll that ends the wait repaints the buttons as armed.
        ctx.request_poll()
    }

    /// Return the columns that the buttons and the gaps between them take.
    pub(crate) fn width(&self, mode: FrameMode) -> u32 {
        let gaps = GAP.saturating_mul(
            u32::try_from(self.answers.len().saturating_sub(1)).unwrap_or(u32::MAX),
        );
        self.answers
            .iter()
            .map(|answer| {
                Button::new(answer.label.as_str())
                    .with_look(self.look)
                    .size(mode)
                    .w
            })
            .fold(gaps, u32::saturating_add)
    }

    /// Give the answer at `index`: post its call, when the row is armed and
    /// the call is enabled.
    /// @param index Position of the answer, from the left.
    #[command(enabled = "give_status")]
    pub fn give(&mut self, ctx: &mut dyn Context, index: usize) -> Result<()> {
        if !matches!(self.give_status(ctx, index)?, CommandStatus::Enabled) {
            return Ok(());
        }
        let call = self.answers[index].call.clone();
        ctx.post(&call)
    }

    /// Give the focused answer, as [`Answers::give`] does.
    #[command(hidden, enabled = "give_focused_status")]
    fn give_focused(&mut self, ctx: &mut dyn Context) -> Result<()> {
        match self.focused(ctx) {
            Some(index) => self.give(ctx, index),
            None => Ok(()),
        }
    }

    /// Move focus among the answers.
    ///
    /// The scope is the row, so focus never leaves it.
    /// @param direction Which way to move.
    #[command]
    pub fn focus(&self, ctx: &mut dyn Context, direction: FocusDirection) -> Result<()> {
        ctx.focus_move(FocusScope::Node(ctx.node_id()), direction)?;
        Ok(())
    }

    /// Report whether the answer at `index` can be given: the row is armed,
    /// and the call of the answer is enabled.
    fn give_status(&self, ctx: &dyn ViewContext, index: usize) -> Result<CommandStatus> {
        if !self.armed(ctx.now()) {
            return Ok(CommandStatus::Disabled(
                "the answers are not armed yet".into(),
            ));
        }
        match self.answers.get(index) {
            Some(answer) => ctx.command_status(&answer.call),
            None => Ok(CommandStatus::Disabled(format!("no answer {index}"))),
        }
    }

    /// Report whether the focused answer can be given.
    fn give_focused_status(&self, ctx: &dyn ViewContext) -> Result<CommandStatus> {
        match self.focused(ctx) {
            Some(index) => self.give_status(ctx, index),
            None => Ok(CommandStatus::Disabled("no answer has the focus".into())),
        }
    }

    /// Return the index of the answer that has the focus.
    fn focused(&self, ctx: &dyn ViewContext) -> Option<usize> {
        self.buttons
            .iter()
            .position(|button| ctx.is_on_focus_path(*button))
    }

    /// Return whether the answers act at `now`.
    pub(crate) fn armed(&self, now: Instant) -> bool {
        self.arming.armed(now)
    }

    /// Return the answer that `key` names, when it is a plain character.
    fn keyed(&self, key: Key) -> Option<usize> {
        let KeyCode::Char(character) = key.key else {
            return None;
        };
        if key.mods != Empty {
            return None;
        }
        self.answers
            .iter()
            .position(|answer| answer.named_by(character))
    }
}

impl Widget for Answers {
    fn layout(&self) -> Layout {
        // The row fills the width it is given, so the buttons centre in it,
        // and a measurement of its parent takes the width of the buttons.
        Layout::fill()
            .direction(Direction::Row)
            .align_horizontal(Align::Center)
            .gap(GAP)
            .height(Sizing::Measure)
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(Size::new(
            self.width(c.frame_mode),
            self.look.rows(c.frame_mode),
        ))
    }

    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        Ok(self.arming.wait(ctx.now()))
    }

    /// A key that names an answer is the row's even before the row arms, so it
    /// never reaches the view below.
    fn accepts_key(&self, key: Key, _ctx: &dyn ViewContext) -> bool {
        self.keyed(key).is_some()
    }

    fn on_key(&mut self, key: Key, ctx: &mut dyn Context) -> Result<()> {
        match self.keyed(key) {
            Some(index) => self.give(ctx, index),
            None => Ok(()),
        }
    }
}

impl Register for Answers {
    fn register(setup: &mut Setup) -> Result<()> {
        Button::register(setup)?;
        setup.add_commands::<Self>()?;
        // A click binds on the buttons alone, so one beside them gives nothing.
        setup
            .keys(Self::BINDINGS, "**/answers/**/button/**/")
            .mouse(
                "LeftDown",
                "Give the answer clicked",
                Button::call_activate(),
            )
            .bind()?;
        // The keys bind on the row and not on its buttons. A button is first on
        // the route, so a key moved onto the key of an answer would run there,
        // before the row could give that answer.
        setup
            .keys(Self::BINDINGS, "**/answers/")
            .key(
                "Enter",
                "Give the focused answer",
                Self::call_give_focused(),
            )
            .key(
                "Space",
                "Give the focused answer",
                Self::call_give_focused(),
            )
            .key(
                "Left",
                "Previous answer",
                Self::call_focus(FocusDirection::Left),
            )
            .key(
                "Right",
                "Next answer",
                Self::call_focus(FocusDirection::Right),
            )
            .key(
                "Up",
                "Previous answer",
                Self::call_focus(FocusDirection::Prev),
            )
            .key(
                "Down",
                "Next answer",
                Self::call_focus(FocusDirection::Next),
            )
            .bind()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Return the key of an answer labelled `label`.
    fn key_of(label: &str) -> Option<char> {
        Answer::new(label, Answers::call_focus(FocusDirection::Next)).key()
    }

    #[test]
    fn arming_transitions() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        assert!(Arming::Armed.armed(now));
        assert!(!Arming::Until(later).armed(now));
        assert!(Arming::Until(later).armed(later));
        for (arming, at, wait, next) in [
            (Arming::Armed, now, None, Arming::Armed),
            (
                Arming::Until(later),
                now,
                Some(Duration::from_secs(1)),
                Arming::Until(later),
            ),
            (Arming::Until(later), later, None, Arming::Armed),
        ] {
            let mut moved = arming;
            assert_eq!(moved.wait(at), wait, "{arming:?} at {at:?}");
            assert_eq!(moved, next, "{arming:?} at {at:?}");
        }
    }

    #[test]
    fn a_label_gives_its_first_character_as_the_key() {
        assert_eq!(key_of("remove"), Some('r'));
        assert_eq!(key_of("Retry"), Some('r'), "the key is in lower case");
        assert_eq!(key_of("2 more"), Some('2'), "a digit is a key");
        assert_eq!(key_of(""), None, "an empty label gives no key");
        assert_eq!(
            key_of("über"),
            None,
            "a label that starts past ASCII gives no key"
        );
        assert_eq!(key_of("(skip)"), None, "punctuation gives no key");
    }

    #[test]
    fn a_host_replaces_or_removes_the_key() {
        let answer = Answer::new(
            "delete the secret too",
            Answers::call_focus(FocusDirection::Next),
        );
        assert_eq!(answer.clone().with_key(Some('S')).key(), Some('s'));
        assert_eq!(answer.clone().with_key(None).key(), None);
        assert_eq!(answer.label(), "delete the secret too");
        assert!(
            answer.with_key(Some('S')).named_by('S'),
            "case does not count"
        );
    }
}
