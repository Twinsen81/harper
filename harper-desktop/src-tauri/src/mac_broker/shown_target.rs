/// Remembers which target the drawn lints belong to, so a failed read cannot leave the lints of
/// one text field on top of another field or app.
///
/// The highlighter keeps the drawn lints when a read returns `None`. That is correct while the
/// same field is focused and its text cannot be read for a moment, for example while the overlay
/// has focus. Missing range bounds after a successful text read return an empty list. After a
/// switch to another app or field, the old
/// lints do not belong to the new target, so a failed read must clear them.
pub struct ShownTarget<T> {
    /// The target of the last returned lints. `None` when no target was known.
    target: Option<T>,
}

impl<T> Default for ShownTarget<T> {
    fn default() -> Self {
        Self { target: None }
    }
}

impl<T: PartialEq> ShownTarget<T> {
    /// Decides what to return for a read of `target`, and remembers the target of the result.
    ///
    /// - A successful read is returned as it is, and its target is remembered.
    /// - A failed read of the remembered target returns `None`: the drawn lints stay.
    /// - A failed read of another target returns an empty list: the drawn lints go away.
    /// - A failed read of an unknown target (`None`) returns `None` and remembers nothing. The
    ///   next read with a known target applies the rules above.
    pub fn decide<L>(&mut self, target: Option<T>, read: Option<Vec<L>>) -> Option<Vec<L>> {
        match (target, read) {
            (target, Some(lints)) => {
                self.target = target;
                Some(lints)
            }
            (None, None) => None,
            (Some(target), None) if self.target.as_ref() == Some(&target) => None,
            (Some(target), None) => {
                self.target = Some(target);
                Some(Vec::new())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLACK: u32 = 1;
    const FINDER: u32 = 2;

    fn shown(target: u32) -> ShownTarget<u32> {
        let mut shown = ShownTarget::default();
        shown.decide(Some(target), Some(vec!["old lint"]));
        shown
    }

    #[test]
    fn failed_read_of_same_target_keeps_lints() {
        let mut shown = shown(SLACK);

        assert_eq!(shown.decide::<&str>(Some(SLACK), None), None);
    }

    #[test]
    fn failed_read_of_other_target_clears_lints() {
        let mut shown = shown(SLACK);

        assert_eq!(shown.decide::<&str>(Some(FINDER), None), Some(Vec::new()));
    }

    #[test]
    fn failed_reads_of_other_target_stay_empty() {
        let mut shown = shown(SLACK);

        assert_eq!(shown.decide::<&str>(Some(FINDER), None), Some(Vec::new()));
        assert_eq!(shown.decide::<&str>(Some(FINDER), None), None);
    }

    #[test]
    fn successful_read_is_returned_and_remembered() {
        let mut shown = shown(SLACK);

        assert_eq!(
            shown.decide(Some(FINDER), Some(vec!["new lint"])),
            Some(vec!["new lint"])
        );
        assert_eq!(shown.decide::<&str>(Some(FINDER), None), None);
        assert_eq!(shown.decide::<&str>(Some(SLACK), None), Some(Vec::new()));
    }

    #[test]
    fn successful_empty_read_is_returned_and_remembered() {
        let mut shown = shown(SLACK);

        assert_eq!(
            shown.decide::<&str>(Some(FINDER), Some(Vec::new())),
            Some(Vec::new())
        );
        assert_eq!(shown.decide::<&str>(Some(FINDER), None), None);
    }

    #[test]
    fn switch_away_and_back_shows_lints_of_returned_target() {
        let mut shown = shown(SLACK);

        // Slack to Finder: Finder has no readable text field.
        assert_eq!(shown.decide::<&str>(Some(FINDER), None), Some(Vec::new()));
        // Back to Slack: the accessibility activation waits, so the read fails.
        assert_eq!(shown.decide::<&str>(Some(SLACK), None), Some(Vec::new()));
        assert_eq!(shown.decide::<&str>(Some(SLACK), None), None);
        // The activation is ready.
        assert_eq!(
            shown.decide(Some(SLACK), Some(vec!["slack lint"])),
            Some(vec!["slack lint"])
        );
    }

    #[test]
    fn failed_read_of_unknown_target_keeps_lints() {
        let mut shown = shown(SLACK);

        assert_eq!(shown.decide::<&str>(None, None), None);
        // The unknown target did not replace the remembered one.
        assert_eq!(shown.decide::<&str>(Some(SLACK), None), None);
        assert_eq!(shown.decide::<&str>(Some(FINDER), None), Some(Vec::new()));
    }

    #[test]
    fn successful_read_of_unknown_target_forgets_target() {
        let mut shown = shown(SLACK);

        assert_eq!(
            shown.decide::<&str>(None, Some(Vec::new())),
            Some(Vec::new())
        );
        assert_eq!(shown.decide::<&str>(Some(SLACK), None), Some(Vec::new()));
    }

    #[test]
    fn first_failed_read_returns_empty_list() {
        let mut shown = ShownTarget::default();

        assert_eq!(shown.decide::<&str>(Some(SLACK), None), Some(Vec::new()));
        assert_eq!(shown.decide::<&str>(Some(SLACK), None), None);
    }
}
