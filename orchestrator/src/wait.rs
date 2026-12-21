use std::time::{Duration, Instant};

use bwk_backoff::Backoff;

use crate::error::Error;

const BACKOFF_MAX_MS: u64 = 200;

/// Polls `probe` with an exponential backoff until it yields a value, or
/// errors once `timeout` has passed.
pub fn until<T>(
    what: &str,
    timeout: Duration,
    mut probe: impl FnMut() -> Result<Option<T>, Error>,
) -> Result<T, Error> {
    let start = Instant::now();
    let mut backoff = Backoff::new_ms(BACKOFF_MAX_MS);
    loop {
        if let Some(value) = probe()? {
            return Ok(value);
        }
        if start.elapsed() > timeout {
            return Err(Error::Timeout {
                what: what.to_string(),
                secs: timeout.as_secs(),
            });
        }
        backoff.snooze();
    }
}
