//! Bounded retries for setup files held by Windows scanners.
//! Called by `setup_files` for every checked operation on a file a scanner may hold a moment after it was written
//! (read, link, replace, delete). [`replace`] rechecks the destination before every attempt; [`busy`] retries one
//! operation that needs no such recheck. Both use the same schedule and the same busy test, and only on Windows.
//! The checks run inside [`replace`] are single attempts, so the waits of one operation never add up beyond one schedule.
use std::{io, time::Duration};

/// The waits between attempts: about 3.2 s in all, then the busy error is returned as it is.
const PAUSES_MS: [u64; 7] = [25, 50, 100, 200, 400, 800, 1600];

/// Windows may report either access denied or a sharing violation for a scanner's handle.
fn is_busy(windows: bool, error: &io::Error) -> bool {
    windows
        && (error.kind() == io::ErrorKind::PermissionDenied
            || matches!(error.raw_os_error(), Some(5 | 32)))
}

/// Runs `check` and then `act`, and starts over from `check` after a short wait while Windows reports the file busy.
/// `check` runs before EVERY attempt of `act`, so a file that changed during a wait is never acted on; a busy `check`
/// waits like a busy `act`, on the same schedule (about 3.2 s in all). A `check` or `act` error that is not busy is
/// returned at once.
pub(super) fn replace(
    windows: bool,
    mut check: impl FnMut() -> io::Result<()>,
    mut act: impl FnMut() -> io::Result<()>,
    mut sleep: impl FnMut(Duration),
) -> io::Result<()> {
    let mut pauses = PAUSES_MS.into_iter();
    loop {
        let error = match check().and_then(|()| act()) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if is_busy(windows, &error)
            && let Some(ms) = pauses.next()
        {
            sleep(Duration::from_millis(ms));
            continue;
        }
        return Err(error);
    }
}

/// Runs `op`, and runs it again after a short wait while Windows reports the file busy (access denied or a sharing
/// violation), at most seven more times. Any other error, and every error off Windows, is returned at once.
pub(super) fn busy<T>(
    windows: bool,
    mut op: impl FnMut() -> io::Result<T>,
    mut sleep: impl FnMut(Duration),
) -> io::Result<T> {
    let mut pauses = PAUSES_MS.into_iter();
    loop {
        let error = match op() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        if is_busy(windows, &error)
            && let Some(ms) = pauses.next()
        {
            sleep(Duration::from_millis(ms));
            continue;
        }
        return Err(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn retries_busy_replace_until_the_scanner_releases_it() {
        for code in [5, 32] {
            let mut attempts = 0;
            let mut checked = 0;
            let mut pauses = Vec::new();
            replace(
                true,
                || {
                    checked += 1;
                    Ok(())
                },
                || {
                    attempts += 1;
                    if attempts <= 7 {
                        Err(io::Error::from_raw_os_error(code))
                    } else {
                        Ok(())
                    }
                },
                |pause| pauses.push(pause.as_millis()),
            )
            .unwrap();
            assert_eq!(attempts, 8);
            assert_eq!(checked, attempts);
            assert_eq!(pauses, [25, 50, 100, 200, 400, 800, 1600]);
        }
    }

    #[test]
    fn busy_retry_is_bounded_and_other_errors_are_not_retried() {
        for (windows, kind, expected) in [
            (true, io::ErrorKind::PermissionDenied, 8),
            (false, io::ErrorKind::PermissionDenied, 1),
            (true, io::ErrorKind::InvalidInput, 1),
        ] {
            let mut attempts = 0;
            let error = replace(
                windows,
                || Ok(()),
                || {
                    attempts += 1;
                    Err(io::Error::from(kind))
                },
                |_| {},
            )
            .unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(attempts, expected);
        }
    }

    #[test]
    fn a_concurrent_edit_stops_the_retry_before_another_rename() {
        let attempts = Cell::new(0);
        let error = replace(
            true,
            || {
                if attempts.get() == 0 {
                    Ok(())
                } else {
                    Err(io::Error::from(io::ErrorKind::InvalidInput))
                }
            },
            || {
                attempts.set(attempts.get() + 1);
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn busy_operation_waits_with_the_same_schedule_until_released() {
        for code in [5, 32] {
            let mut attempts = 0;
            let mut pauses = Vec::new();
            let value = busy(
                true,
                || {
                    attempts += 1;
                    if attempts <= 7 {
                        Err(io::Error::from_raw_os_error(code))
                    } else {
                        Ok("opened")
                    }
                },
                |pause| pauses.push(pause.as_millis()),
            )
            .unwrap();
            assert_eq!(value, "opened");
            assert_eq!(attempts, 8);
            assert_eq!(pauses, [25, 50, 100, 200, 400, 800, 1600]);
        }
    }

    #[test]
    fn busy_operation_is_bounded_and_only_windows_busy_errors_wait() {
        for (windows, kind, raw, expected) in [
            (true, io::ErrorKind::PermissionDenied, None, 8),
            (true, io::ErrorKind::Other, Some(32), 8),
            (false, io::ErrorKind::PermissionDenied, Some(5), 1),
            (true, io::ErrorKind::NotFound, None, 1),
            (true, io::ErrorKind::InvalidInput, None, 1),
        ] {
            let mut attempts = 0;
            let error = busy::<()>(
                windows,
                || {
                    attempts += 1;
                    Err(raw.map_or_else(|| io::Error::from(kind), io::Error::from_raw_os_error))
                },
                |_| {},
            )
            .unwrap_err();
            assert_eq!(attempts, expected, "windows {windows} {kind:?} {raw:?}");
            assert_eq!(error.raw_os_error(), raw);
        }
    }
}
