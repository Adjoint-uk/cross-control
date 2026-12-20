//! Session state machine.

/// State of a peer session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// TCP/QUIC connected but handshake not started.
    Connected,
    /// Hello sent, waiting for Welcome.
    HelloSent,
    /// Handshake complete, idle — no input being forwarded.
    Idle,
    /// We sent `Enter` and are waiting for `EnterAck` or `EnterReject`.
    PendingEnter,
    /// This machine is controlling the remote (sending input).
    Controlling,
    /// This machine is being controlled by the remote (receiving input).
    Controlled,
    /// Disconnecting gracefully.
    Disconnecting,
}

impl SessionState {
    /// Whether we can transition to the Controlling state.
    pub fn can_enter_controlling(self) -> bool {
        self == Self::Idle
    }

    /// Whether we can transition to the Controlled state.
    pub fn can_enter_controlled(self) -> bool {
        self == Self::Idle
    }

    /// Whether we are actively forwarding or receiving input.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Controlling | Self::Controlled)
    }
}

impl std::fmt::Display for SessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connected => write!(f, "Connected"),
            Self::HelloSent => write!(f, "HelloSent"),
            Self::Idle => write!(f, "Idle"),
            Self::PendingEnter => write!(f, "PendingEnter"),
            Self::Controlling => write!(f, "Controlling"),
            Self::Controlled => write!(f, "Controlled"),
            Self::Disconnecting => write!(f, "Disconnecting"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SessionState;

    const ALL_STATES: [SessionState; 7] = [
        SessionState::Connected,
        SessionState::HelloSent,
        SessionState::Idle,
        SessionState::PendingEnter,
        SessionState::Controlling,
        SessionState::Controlled,
        SessionState::Disconnecting,
    ];

    /// Variant name for each state. The match has no wildcard arm, so adding
    /// a variant to `SessionState` stops this test module compiling until the
    /// new state is listed here and in `ALL_STATES`.
    fn variant_name(state: SessionState) -> &'static str {
        match state {
            SessionState::Connected => "Connected",
            SessionState::HelloSent => "HelloSent",
            SessionState::Idle => "Idle",
            SessionState::PendingEnter => "PendingEnter",
            SessionState::Controlling => "Controlling",
            SessionState::Controlled => "Controlled",
            SessionState::Disconnecting => "Disconnecting",
        }
    }

    /// Expected values written out from the doc comments on `SessionState`
    /// and the predicates' rules: (state, `can_enter_controlling`,
    /// `can_enter_controlled`, `is_active`).
    #[test]
    fn predicates_match_the_hand_written_table() {
        let table = [
            (SessionState::Connected, false, false, false),
            (SessionState::HelloSent, false, false, false),
            (SessionState::Idle, true, true, false),
            (SessionState::PendingEnter, false, false, false),
            (SessionState::Controlling, false, false, true),
            (SessionState::Controlled, false, false, true),
            (SessionState::Disconnecting, false, false, false),
        ];
        for (state, controlling, controlled, active) in table {
            assert_eq!(
                state.can_enter_controlling(),
                controlling,
                "can_enter_controlling for {}",
                variant_name(state)
            );
            assert_eq!(
                state.can_enter_controlled(),
                controlled,
                "can_enter_controlled for {}",
                variant_name(state)
            );
            assert_eq!(
                state.is_active(),
                active,
                "is_active for {}",
                variant_name(state)
            );
        }
    }

    #[test]
    fn only_idle_accepts_a_hand_off() {
        for state in ALL_STATES {
            let expected = state == SessionState::Idle;
            assert_eq!(
                state.can_enter_controlling(),
                expected,
                "{}",
                variant_name(state)
            );
            assert_eq!(
                state.can_enter_controlled(),
                expected,
                "{}",
                variant_name(state)
            );
        }
    }

    #[test]
    fn only_controlling_and_controlled_are_active() {
        for state in ALL_STATES {
            let expected = matches!(state, SessionState::Controlling | SessionState::Controlled);
            assert_eq!(state.is_active(), expected, "{}", variant_name(state));
        }
    }

    #[test]
    fn display_equals_variant_name() {
        for state in ALL_STATES {
            assert_eq!(state.to_string(), variant_name(state));
        }
    }
}
