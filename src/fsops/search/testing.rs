//! Helpers the tests of more than one module here use.

/// The process holds `MAX_ROOTS` indexes and drops the one used longest ago, so tests that build one
/// take turns: a neighbour's root would push out the one being checked.
pub(super) fn index_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}
