//! The request of another program of this user (`Handle::ask_to_end`), and Ctrl+C or the end of
//! the console that this program runs in.

use ottiri_platform::process::StopRequest;
use std::io;

/// What asks this process to end, taken over by [`catch_exit_signals`].
pub struct ExitSignals(StopRequest);

impl ExitSignals {
    /// Wait for the next one: what it was.
    pub(super) fn wait(&mut self) -> &'static str {
        self.0.wait();
        "stop request"
    }
}

/// Take them over, once in a process. One that comes before somebody watches is kept.
pub fn catch_exit_signals() -> io::Result<ExitSignals> {
    let request = StopRequest::listen()?;
    request.also_from_the_console()?;
    Ok(ExitSignals(request))
}
