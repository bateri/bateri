//! What becomes of the terminals bateri keeps — the ones on servers and the ones of this
//! Mac, where every pane's program runs — when something happens to bateri: the one table, so
//! that the quit and the update read the same cell.
//!
//! **One rule for the user: a terminal on a server is a local terminal that does
//! not die with the connection, and a local terminal is one that does not die with
//! the application.** Only the person ends a terminal: quitting leaves every one
//! running, and Quit and End Programs is the quit that ends them.
//!
//! | connection lost | update | crash | ⌘Q | ⌥⌘Q (Quit and End Programs) |
//! |---|---|---|---|---|
//! | keeps | keeps | keeps | keeps | ends |
//!
//! "Ends" is always asked first: the history of the terminals goes with them and cannot be
//! brought back.

/// What happens to bateri.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The connection to the server went, the lid closed, the network changed.
    ConnectionLost,
    /// bateri quit to come back newer.
    Update,
    /// bateri died.
    Crash,
    /// ⌘Q.
    Quit,
    /// ⌥⌘Q, Quit and End Programs.
    QuitAndEnd,
}

/// What happens to a terminal kablo keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// It runs on; the panes show it again when bateri is back.
    Keeps,
    /// It is ended, before bateri is gone.
    Ends,
}

/// The table's cell.
pub fn fate(event: Event) -> Fate {
    match event {
        Event::ConnectionLost | Event::Update | Event::Crash | Event::Quit => Fate::Keeps,
        Event::QuitAndEnd => Fate::Ends,
    }
}

#[cfg(test)]
mod tests;
