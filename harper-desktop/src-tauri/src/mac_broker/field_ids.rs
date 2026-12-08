//! PROTOTYPE: stable ids for text fields, for the suggestion log.
//!
//! An `AXUIElement` can be compared (`CFEqual`), but it has no hash, so the ids are kept in a
//! short list. The oldest field is forgotten first; it gets a new id when it comes back.

use std::collections::VecDeque;

/// The number of fields that keep their id.
const MAX_FIELDS: usize = 64;

/// Gives each distinct value an id. The same value gets the same id while it is remembered.
pub struct FieldIds<T> {
    fields: VecDeque<(T, u64)>,
    next_id: u64,
}

impl<T> Default for FieldIds<T> {
    fn default() -> Self {
        Self {
            fields: VecDeque::new(),
            next_id: 1,
        }
    }
}

impl<T: PartialEq + Clone> FieldIds<T> {
    /// The id of `field`. A new field gets a new id.
    pub fn id_of(&mut self, field: &T) -> u64 {
        if let Some((_, id)) = self.fields.iter().find(|(known, _)| known == field) {
            return *id;
        }

        let id = self.next_id;
        self.next_id += 1;
        self.fields.push_back((field.clone(), id));
        if self.fields.len() > MAX_FIELDS {
            self.fields.pop_front();
        }
        id
    }

    /// Forgets all fields. A field that comes back gets a new id.
    pub fn forget_all(&mut self) {
        self.fields.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_field_keeps_its_id() {
        let mut ids = FieldIds::default();

        let first = ids.id_of(&10);
        let second = ids.id_of(&20);

        assert_ne!(first, second);
        assert_eq!(ids.id_of(&10), first);
        assert_eq!(ids.id_of(&20), second);
    }

    #[test]
    fn the_oldest_field_is_forgotten_first() {
        let mut ids = FieldIds::default();
        let first = ids.id_of(&0);
        for field in 1..MAX_FIELDS as i32 {
            ids.id_of(&field);
        }
        assert_eq!(ids.id_of(&0), first);

        ids.id_of(&-1);

        let again = ids.id_of(&0);
        assert_ne!(again, first);
        assert_eq!(ids.fields.len(), MAX_FIELDS);
    }

    #[test]
    fn a_forgotten_field_gets_a_new_id() {
        let mut ids = FieldIds::default();
        let first = ids.id_of(&10);

        ids.forget_all();

        assert!(ids.fields.is_empty());
        assert_ne!(ids.id_of(&10), first);
    }
}
