//! When a WiFi join counts as failed, and why. Taken over from the r2cd display
//! firmware, where the values were found on this radio.

/// Failed attempts in a row before the user hears about it. The first ones after
/// a start often fail although the password is right.
pub const FAILED_AFTER: u32 = 3;

/// Our own code for an attempt that never reported back
/// (`WIFI_REASON_TIMEOUT`).
pub const REASON_TIMEOUT: u16 = 39;

/// One that a search has found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    pub rssi: i32,
    pub secure: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailReason {
    /// The access point rejected the password.
    Password,
    NotFound,
    /// The access point is there but does not take part in joining. That comes
    /// before the password.
    NoAnswer,
    Other,
}

impl FailReason {
    /// From an ESP-IDF `wifi_err_reason_t`. A wrong password mostly shows up as
    /// a handshake timeout, but so does a busy network, so only the clear
    /// rejections count as `Password`.
    pub fn from_code(code: u16) -> Self {
        match code {
            // MIC failure, 802.1X rejection, authentication failed
            14 | 23 | 202 => Self::Password,
            // no access point found, connection failed, no compatible one
            201 | 205 | 210..=212 => Self::NotFound,
            // authentication expired, association expired
            2 | 4 => Self::NoAnswer,
            _ => Self::Other,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Password => "Zugriff abgelehnt, bitte das Passwort prüfen",
            Self::NotFound => "Netzwerk nicht gefunden",
            Self::NoAnswer => "Der Router antwortet nicht. Hilft es, ihn neu zu starten?",
            Self::Other => "Keine Verbindung. Stimmt das Passwort?",
        }
    }
}

/// Counts the failed attempts of one join.
#[derive(Debug, Default)]
pub struct JoinGuard {
    failures: u32,
    rejected: bool,
}

impl JoinGuard {
    /// Record a failure. Returns the reason once it is worth reporting; a
    /// rejected password anywhere in the row outweighs the last, vaguer code.
    pub fn failed(&mut self, code: u16) -> Option<FailReason> {
        self.failures += 1;
        let reason = FailReason::from_code(code);
        self.rejected |= reason == FailReason::Password;
        (self.failures >= FAILED_AFTER).then_some(if self.rejected {
            FailReason::Password
        } else {
            reason
        })
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// After a success, or for other credentials.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Wait before the next attempt, in milliseconds.
pub fn backoff_ms(failures: u32) -> u64 {
    (1000 << failures.min(5)).min(30_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_third_failure_is_reported() {
        let mut guard = JoinGuard::default();
        assert_eq!(guard.failed(2), None);
        assert_eq!(guard.failed(15), None);
        assert_eq!(guard.failed(201), Some(FailReason::NotFound));
        assert_eq!(guard.failed(15), Some(FailReason::Other));
    }

    #[test]
    fn a_silent_router_is_not_blamed_on_the_password() {
        let mut guard = JoinGuard::default();
        guard.failed(2);
        guard.failed(2);
        let reason = guard.failed(2).unwrap();
        assert_eq!(reason, FailReason::NoAnswer);
        assert!(!reason.text().contains("Passwort"));
    }

    #[test]
    fn a_rejected_password_wins() {
        let mut guard = JoinGuard::default();
        guard.failed(202);
        guard.failed(15);
        assert_eq!(guard.failed(201), Some(FailReason::Password));
        guard.reset();
        guard.failed(15);
        guard.failed(15);
        assert_eq!(guard.failed(15), Some(FailReason::Other));
    }

    #[test]
    fn timeouts_do_not_blame_the_password() {
        for code in [15, 200, 203, 204, REASON_TIMEOUT] {
            assert_eq!(FailReason::from_code(code), FailReason::Other);
        }
        assert_eq!(FailReason::from_code(2), FailReason::NoAnswer);
    }

    #[test]
    fn backoff_grows_to_half_a_minute() {
        assert_eq!(
            [1, 2, 3, 4, 5, 99].map(backoff_ms),
            [2000, 4000, 8000, 16000, 30000, 30000]
        );
    }
}
