//! The touches GPUI was told about and that have not ended.

/// UIKit does not end every touch. One that is down when a navigation controller starts to push
/// or pop gets neither `touchesEnded` nor `touchesCancelled`. GPUI follows one touch at a time, so
/// without an end it would wait for that one and ignore all others.
pub(crate) struct ActiveTouches<Id, Position>(Vec<(Id, Position)>);

impl<Id, Position> Default for ActiveTouches<Id, Position> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<Id: Copy + PartialEq, Position> ActiveTouches<Id, Position> {
    /// Removes the touches to cancel before `new` starts, which are those that `is_live` does not
    /// know any more. UIKit reuses its touch objects, so `new` can have the id of a lost one.
    pub(crate) fn take_lost(
        &mut self,
        new: Id,
        is_live: impl Fn(Id) -> bool,
    ) -> Vec<(Id, Position)> {
        let (live, lost) = std::mem::take(&mut self.0)
            .into_iter()
            .partition(|(id, _)| *id != new && is_live(*id));
        self.0 = live;
        lost
    }

    pub(crate) fn take_all(&mut self) -> Vec<(Id, Position)> {
        std::mem::take(&mut self.0)
    }

    pub(crate) fn insert(&mut self, id: Id, position: Position) {
        self.remove(id);
        self.0.push((id, position));
    }

    pub(crate) fn remove(&mut self, id: Id) {
        self.0.retain(|(active, _)| *active != id);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_touch_cancels_the_ones_uikit_lost() {
        let mut touches = ActiveTouches::default();
        touches.insert(1, "first");
        touches.insert(1, "moved");
        assert_eq!(touches.take_lost(2, |id| id == 2), [(1, "moved")]);
        // The same object again, with no end in between.
        touches.insert(2, "second");
        assert_eq!(touches.take_lost(2, |id| id == 2), [(2, "second")]);
        touches.insert(2, "third");
        touches.remove(2);
        assert_eq!(touches.take_lost(2, |id| id == 2), []);
        assert!(touches.is_empty());
    }

    #[test]
    fn a_second_finger_cancels_nothing() {
        let mut touches = ActiveTouches::default();
        touches.insert(1, ());
        assert_eq!(touches.take_lost(2, |_| true), []);
        touches.insert(2, ());
        touches.remove(1);
        assert_eq!(touches.take_lost(3, |id| id != 1), []);
        touches.insert(3, ());
        assert_eq!(touches.take_all(), [(2, ()), (3, ())]);
        assert!(touches.is_empty());
    }
}
