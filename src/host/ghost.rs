//! Inline ghost-text state: follows Winc's native prefix-eating when the user types
//! characters that match the beginning of the active suggestion.

use crate::autocomplete::postprocess::{advance_position, normalize_lf};
use crate::rpc::Position;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveGhost {
    pub document: u64,
    pub revision: u64,
    pub position: Position,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhostAdvance {
    MatchedRemaining(ActiveGhost),
    Completed,
    Mismatch,
}

impl ActiveGhost {
    /// Handles a single-character insertion at the ghost's position.
    pub fn follow_single_insert(
        &self,
        document: u64,
        new_revision: u64,
        insert_pos: Position,
        inserted_raw: &str,
    ) -> GhostAdvance {
        if self.document != document || insert_pos != self.position || inserted_raw.is_empty() {
            return GhostAdvance::Mismatch;
        }
        let inserted = normalize_lf(inserted_raw);
        let Some(rest) = self.text.strip_prefix(&inserted) else {
            return GhostAdvance::Mismatch;
        };
        if rest.is_empty() {
            return GhostAdvance::Completed;
        }
        let new_pos = advance_position(insert_pos, &inserted);
        GhostAdvance::MatchedRemaining(ActiveGhost {
            document,
            revision: new_revision,
            position: new_pos,
            text: rest.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ghost(text: &str) -> ActiveGhost {
        ActiveGhost {
            document: 1,
            revision: 2,
            position: Position { line: 3, column: 5 },
            text: text.into(),
        }
    }

    #[test]
    fn advances_when_typed_text_matches_prefix() {
        let g = ghost("return x\n");
        let GhostAdvance::MatchedRemaining(next) =
            g.follow_single_insert(1, 3, Position { line: 3, column: 5 }, "ret")
        else {
            panic!("expected match");
        };
        assert_eq!(next.position, Position { line: 3, column: 8 });
        assert_eq!(next.text, "urn x\n");
        assert_eq!(next.revision, 3);
    }

    #[test]
    fn completes_or_mismatches() {
        let g = ghost("x");
        assert_eq!(
            g.follow_single_insert(1, 3, Position { line: 3, column: 5 }, "x"),
            GhostAdvance::Completed
        );
        assert_eq!(
            g.follow_single_insert(1, 3, Position { line: 3, column: 5 }, "y"),
            GhostAdvance::Mismatch
        );
        assert_eq!(
            g.follow_single_insert(1, 3, Position { line: 3, column: 6 }, "x"),
            GhostAdvance::Mismatch
        );
    }
}
