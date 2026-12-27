//! "Do not disturb": what may make a sound or take over the screen.

/// Why something wants the user's attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// Somebody calls, and nobody has answered yet.
    IncomingCall,
    /// A new message.
    Message,
    /// A call that the user has joined or started.
    JoinedCall,
    /// The user tries out the volume.
    VolumeTest,
}

/// What it may do. Everything else stays as it is: a call that does not take over
/// the screen is still in its conversation and can be joined there, and the caller
/// is not declined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowed {
    pub sound: bool,
    /// Show a page of its own, whatever the user is doing.
    pub screen: bool,
    /// Switch a sleeping display on (`sleep.rs`).
    pub wake: bool,
}

/// Ask again while something goes on, for example before each ring: the user can
/// switch it in between.
pub fn allowed(cause: Cause, do_not_disturb: bool) -> Allowed {
    match cause {
        Cause::IncomingCall => Allowed {
            sound: !do_not_disturb,
            screen: !do_not_disturb,
            wake: !do_not_disturb,
        },
        Cause::Message => Allowed {
            sound: !do_not_disturb,
            screen: false,
            wake: !do_not_disturb,
        },
        // The user's own doing.
        Cause::JoinedCall => Allowed {
            sound: true,
            screen: true,
            wake: true,
        },
        Cause::VolumeTest => Allowed {
            sound: true,
            screen: false,
            wake: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both(cause: Cause, do_not_disturb: bool) -> (bool, bool) {
        let allowed = allowed(cause, do_not_disturb);
        (allowed.sound, allowed.screen)
    }

    #[test]
    fn nothing_comes_by_itself_while_it_is_on() {
        assert_eq!(both(Cause::IncomingCall, true), (false, false));
        assert_eq!(both(Cause::Message, true), (false, false));
    }

    #[test]
    fn calls_ring_on_a_page_of_their_own_while_it_is_off() {
        assert_eq!(both(Cause::IncomingCall, false), (true, true));
        assert_eq!(both(Cause::Message, false), (true, false));
    }

    #[test]
    fn what_the_user_does_is_the_same_with_and_without() {
        for on in [false, true] {
            assert_eq!(both(Cause::JoinedCall, on), (true, true));
            assert_eq!(both(Cause::VolumeTest, on), (true, false));
        }
    }
}
