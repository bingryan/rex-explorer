use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginState {
    Discovered,
    Validated,
    Started,
    Initialized,
    Active,
    Stopped,
    Failed(String),
}

impl PluginState {
    pub fn label(&self) -> &'static str {
        match self {
            PluginState::Discovered => "discovered",
            PluginState::Validated => "validated",
            PluginState::Started => "started",
            PluginState::Initialized => "initialized",
            PluginState::Active => "active",
            PluginState::Stopped => "stopped",
            PluginState::Failed(_) => "failed",
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, PluginState::Active)
    }
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum LifecycleError {
    #[error("invalid transition from {from:?} to {to:?}")]
    InvalidTransition { from: PluginState, to: PluginState },
}

#[derive(Debug, Clone)]
pub struct Lifecycle {
    state: PluginState,
}

impl Lifecycle {
    pub fn new() -> Self {
        Self {
            state: PluginState::Discovered,
        }
    }

    pub fn state(&self) -> &PluginState {
        &self.state
    }

    pub fn validated(&mut self) -> Result<(), LifecycleError> {
        self.transition(
            PluginState::Validated,
            matches!(self.state, PluginState::Discovered),
        )
    }

    pub fn started(&mut self) -> Result<(), LifecycleError> {
        self.transition(
            PluginState::Started,
            matches!(self.state, PluginState::Validated),
        )
    }

    pub fn initialized(&mut self) -> Result<(), LifecycleError> {
        self.transition(
            PluginState::Initialized,
            matches!(self.state, PluginState::Started),
        )
    }

    pub fn activated(&mut self) -> Result<(), LifecycleError> {
        self.transition(
            PluginState::Active,
            matches!(self.state, PluginState::Initialized),
        )
    }

    /// Any non-terminal state -> Stopped. Failed and Stopped are terminal for this transition.
    pub fn stopped(&mut self) -> Result<(), LifecycleError> {
        let allowed = !matches!(self.state, PluginState::Stopped | PluginState::Failed(_));
        self.transition(PluginState::Stopped, allowed)
    }

    /// Any state -> Failed(reason).
    pub fn fail(&mut self, reason: impl Into<String>) {
        self.state = PluginState::Failed(reason.into());
    }

    /// Failed -> Validated so a host may retry a crashed or timed-out plugin.
    pub fn reset_to_validated(&mut self) -> Result<(), LifecycleError> {
        self.transition(
            PluginState::Validated,
            matches!(self.state, PluginState::Failed(_)),
        )
    }

    fn transition(&mut self, to: PluginState, allowed: bool) -> Result<(), LifecycleError> {
        if allowed {
            self.state = to;
            Ok(())
        } else {
            Err(LifecycleError::InvalidTransition {
                from: self.state.clone(),
                to,
            })
        }
    }
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(from: PluginState, to: PluginState) -> LifecycleError {
        LifecycleError::InvalidTransition { from, to }
    }

    #[test]
    fn starts_discovered() {
        let lc = Lifecycle::new();
        assert_eq!(*lc.state(), PluginState::Discovered);
        assert!(!lc.state().is_active());
    }

    #[test]
    fn happy_path_transitions() {
        let mut lc = Lifecycle::new();
        lc.validated().unwrap();
        assert_eq!(*lc.state(), PluginState::Validated);
        lc.started().unwrap();
        assert_eq!(*lc.state(), PluginState::Started);
        lc.initialized().unwrap();
        assert_eq!(*lc.state(), PluginState::Initialized);
        lc.activated().unwrap();
        assert_eq!(*lc.state(), PluginState::Active);
        assert!(lc.state().is_active());
        lc.stopped().unwrap();
        assert_eq!(*lc.state(), PluginState::Stopped);
    }

    #[test]
    fn invalid_transitions_rejected() {
        let mut lc = Lifecycle::new();
        assert_eq!(
            lc.started(),
            Err(err(PluginState::Discovered, PluginState::Started))
        );
        assert_eq!(
            lc.initialized(),
            Err(err(PluginState::Discovered, PluginState::Initialized))
        );
        assert_eq!(
            lc.activated(),
            Err(err(PluginState::Discovered, PluginState::Active))
        );

        let mut lc = Lifecycle::new();
        lc.validated().unwrap();
        assert_eq!(
            lc.validated(),
            Err(err(PluginState::Validated, PluginState::Validated))
        );
        assert_eq!(
            lc.initialized(),
            Err(err(PluginState::Validated, PluginState::Initialized))
        );

        let mut lc = Lifecycle::new();
        lc.validated().unwrap();
        lc.started().unwrap();
        assert_eq!(
            lc.started(),
            Err(err(PluginState::Started, PluginState::Started))
        );
        assert_eq!(
            lc.activated(),
            Err(err(PluginState::Started, PluginState::Active))
        );

        let mut lc = Lifecycle::new();
        lc.validated().unwrap();
        lc.started().unwrap();
        lc.initialized().unwrap();
        assert_eq!(
            lc.initialized(),
            Err(err(PluginState::Initialized, PluginState::Initialized))
        );
    }

    #[test]
    fn stopped_allowed_from_any_non_terminal_state() {
        for setup in [
            (|_: &mut Lifecycle| {}),
            |lc: &mut Lifecycle| lc.validated().unwrap(),
            |lc: &mut Lifecycle| {
                lc.validated().unwrap();
                lc.started().unwrap();
            },
            |lc: &mut Lifecycle| {
                lc.validated().unwrap();
                lc.started().unwrap();
                lc.initialized().unwrap();
            },
            |lc: &mut Lifecycle| {
                lc.validated().unwrap();
                lc.started().unwrap();
                lc.initialized().unwrap();
                lc.activated().unwrap();
            },
        ] {
            let mut lc = Lifecycle::new();
            setup(&mut lc);
            let from = lc.state().clone();
            lc.stopped().unwrap();
            assert_eq!(*lc.state(), PluginState::Stopped, "stopped from {from:?}");
        }

        // Stopped and Failed are terminal for stopped()
        let mut lc = Lifecycle::new();
        lc.stopped().unwrap();
        assert_eq!(
            lc.stopped(),
            Err(err(PluginState::Stopped, PluginState::Stopped))
        );
        lc.fail("boom");
        assert_eq!(
            lc.stopped(),
            Err(err(
                PluginState::Failed("boom".to_string()),
                PluginState::Stopped
            ))
        );
    }

    #[test]
    fn fail_from_any_state() {
        type Setup = Box<dyn Fn(&mut Lifecycle)>;
        let states: Vec<Setup> = vec![
            Box::new(|_| {}),
            Box::new(|lc| lc.validated().unwrap()),
            Box::new(|lc| {
                lc.validated().unwrap();
                lc.started().unwrap();
            }),
            Box::new(|lc| {
                lc.validated().unwrap();
                lc.started().unwrap();
                lc.initialized().unwrap();
            }),
            Box::new(|lc| {
                lc.validated().unwrap();
                lc.started().unwrap();
                lc.initialized().unwrap();
                lc.activated().unwrap();
            }),
            Box::new(|lc| lc.stopped().unwrap()),
            Box::new(|lc| lc.fail("first")),
        ];
        for setup in states {
            let mut lc = Lifecycle::new();
            setup(&mut lc);
            lc.fail("reason");
            assert_eq!(*lc.state(), PluginState::Failed("reason".to_string()));
        }
    }

    #[test]
    fn labels() {
        assert_eq!(PluginState::Discovered.label(), "discovered");
        assert_eq!(PluginState::Validated.label(), "validated");
        assert_eq!(PluginState::Started.label(), "started");
        assert_eq!(PluginState::Initialized.label(), "initialized");
        assert_eq!(PluginState::Active.label(), "active");
        assert_eq!(PluginState::Stopped.label(), "stopped");
        assert_eq!(PluginState::Failed("x".into()).label(), "failed");
    }
}
