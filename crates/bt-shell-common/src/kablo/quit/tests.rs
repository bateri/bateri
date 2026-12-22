use super::Event::{ConnectionLost, Crash, Quit, QuitAndEnd, Update};
use super::Fate::{Ends, Keeps};
use super::*;

/// Every cell of the table, as it is written in the module's doc and in the settings'
/// documentation: only Quit and End Programs ends a terminal.
#[test]
fn every_cell_of_the_table_is_what_the_user_was_told() {
    for (event, expected) in [
        (ConnectionLost, Keeps),
        (Update, Keeps),
        (Crash, Keeps),
        (Quit, Keeps),
        (QuitAndEnd, Ends),
    ] {
        assert_eq!(fate(event), expected, "{event:?}");
    }
}
