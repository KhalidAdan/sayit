//! Stage 4: the paste — the contract half. The actual injection lives in
//! each platform backend (`platform::Platform::inject`); what stays here is
//! the timing every backend must account for (each logs its own phases). This works because
//! sayit never has focus — the window is never shown, so the app the user
//! was dictating into still owns the cursor, and the paste lands there.

/// Where the paste's milliseconds went. The key split is visible_ms vs
/// total_ms: the text is ON SCREEN at visible_ms — everything after is
/// clipboard-restore politeness the user never feels, but which the old
/// gap log silently counted as latency.
#[derive(Debug, Clone, Copy, Default)]
pub struct InjectTiming {
    /// Start of inject → text visible: clipboard saved and set, the wait
    /// for the OS to commit it, and the paste chord.
    pub visible_ms: u64,
    /// All of it, including the polite wait before restoring the old
    /// clipboard — the user's text is already on screen for that part.
    pub total_ms: u64,
}
