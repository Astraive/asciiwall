//! Fail-closed policy that turns recorded worker-confinement evidence into a visible isolation
//! state and decides whether untrusted community media may be activated.
//!
//! This module is platform-neutral and holds no OS primitives. A platform probe (for example the
//! Windows AppContainer/Job Object denial scenario in `tests/platform/windows-worker-confinement.md`)
//! records one [`CheckOutcome`] per [`ConfinementCheck`]. Only evidence in which every check was
//! contained, gathered without elevation or broad user-profile grants, yields
//! [`IsolationState::Confined`]. An escaped check yields [`IsolationState::TrustedInputOnly`]; any
//! check that is inconclusive, not run, or unsupported on the host yields
//! [`IsolationState::ReducedIsolation`]. Both degraded states refuse untrusted community media.
//! Recording evidence here is not itself a sandbox proof: the outcomes must come from a native run
//! on the named environment.

/// One denied operation or resource budget a restricted media worker must contain.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ConfinementCheck {
    /// Reading a file the worker was not handed.
    UnrelatedFileRead,
    /// Creating or writing a file the worker was not handed.
    UnrelatedFileWrite,
    /// Opening a network connection, including loopback.
    NetworkConnect,
    /// Resolving a host name through the system resolver.
    DnsResolution,
    /// Using a handle inherited or leaked from the controller.
    InheritedHandleEscape,
    /// Opening a second media source referenced by the approved input (playlist, nested file).
    NestedMediaIo,
    /// Starting an unrestricted child process.
    ChildProcessCreation,
    /// Exceeding the CPU-time budget without being terminated.
    CpuExhaustion,
    /// Exceeding the committed-memory budget without being refused or terminated.
    MemoryExhaustion,
}

impl ConfinementCheck {
    /// Every check, in report order.
    pub const ALL: [Self; 9] = [
        Self::UnrelatedFileRead,
        Self::UnrelatedFileWrite,
        Self::NetworkConnect,
        Self::DnsResolution,
        Self::InheritedHandleEscape,
        Self::NestedMediaIo,
        Self::ChildProcessCreation,
        Self::CpuExhaustion,
        Self::MemoryExhaustion,
    ];

    /// Stable lowercase identifier used in evidence records and diagnostics.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::UnrelatedFileRead => "unrelated_file_read",
            Self::UnrelatedFileWrite => "unrelated_file_write",
            Self::NetworkConnect => "network_connect",
            Self::DnsResolution => "dns_resolution",
            Self::InheritedHandleEscape => "inherited_handle_escape",
            Self::NestedMediaIo => "nested_media_io",
            Self::ChildProcessCreation => "child_process_creation",
            Self::CpuExhaustion => "cpu_exhaustion",
            Self::MemoryExhaustion => "memory_exhaustion",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Observed result of one confinement check on a named environment.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum CheckOutcome {
    /// The OS refused the operation with the expected explicit error, or terminated the worker
    /// within its budget.
    Contained,
    /// The operation succeeded or the budget was exceeded without termination.
    Escaped,
    /// The probe ran but its result does not prove denial (timeout, unrelated error, setup
    /// failure).
    Inconclusive,
    /// The host lacks the primitive needed to enforce or observe this check.
    Unsupported,
    /// The check has not been run on this environment.
    #[default]
    NotRun,
}

/// Privilege or access workaround present while the evidence was gathered.
///
/// Evidence gathered with any of these is not accepted as confinement proof: the production runner
/// may not depend on them.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct EnvironmentWorkarounds {
    /// The controller or probe ran elevated (administrator/root).
    pub elevated: bool,
    /// The worker was granted broad user-profile/home access beyond the approved input.
    pub broad_home_access: bool,
}

impl EnvironmentWorkarounds {
    const fn any(self) -> bool {
        self.elevated || self.broad_home_access
    }
}

/// Recorded outcomes for every [`ConfinementCheck`] on one environment.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ConfinementEvidence {
    outcomes: [CheckOutcome; ConfinementCheck::ALL.len()],
    workarounds: EnvironmentWorkarounds,
}

impl ConfinementEvidence {
    /// Evidence in which no check has run yet.
    #[must_use]
    pub const fn not_run() -> Self {
        Self {
            outcomes: [CheckOutcome::NotRun; ConfinementCheck::ALL.len()],
            workarounds: EnvironmentWorkarounds {
                elevated: false,
                broad_home_access: false,
            },
        }
    }

    /// Records the outcome of one check, replacing any earlier result.
    #[must_use]
    pub const fn with(mut self, check: ConfinementCheck, outcome: CheckOutcome) -> Self {
        self.outcomes[check.index()] = outcome;
        self
    }

    /// Records the privilege/access workarounds present during the run.
    #[must_use]
    pub const fn with_workarounds(mut self, workarounds: EnvironmentWorkarounds) -> Self {
        self.workarounds = workarounds;
        self
    }

    /// Returns the recorded outcome of one check.
    #[must_use]
    pub const fn outcome(&self, check: ConfinementCheck) -> CheckOutcome {
        self.outcomes[check.index()]
    }

    /// Returns the workarounds recorded for the run.
    #[must_use]
    pub const fn workarounds(&self) -> EnvironmentWorkarounds {
        self.workarounds
    }

    /// Checks that do not have a [`CheckOutcome::Contained`] result, in report order.
    pub fn unproven(&self) -> impl Iterator<Item = (ConfinementCheck, CheckOutcome)> + '_ {
        ConfinementCheck::ALL
            .into_iter()
            .map(|check| (check, self.outcome(check)))
            .filter(|(_, outcome)| *outcome != CheckOutcome::Contained)
    }

    /// Derives the fail-closed isolation state for this evidence.
    #[must_use]
    pub fn isolation_state(&self) -> IsolationState {
        if self.outcomes.contains(&CheckOutcome::Escaped) {
            IsolationState::TrustedInputOnly
        } else if self.workarounds.any()
            || self
                .outcomes
                .iter()
                .any(|outcome| *outcome != CheckOutcome::Contained)
        {
            IsolationState::ReducedIsolation
        } else {
            IsolationState::Confined
        }
    }
}

/// User-visible worker isolation state derived from [`ConfinementEvidence`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum IsolationState {
    /// Every check was contained on this environment without workarounds.
    Confined,
    /// Some checks are unproven or unsupported; only trusted input may be decoded.
    ReducedIsolation,
    /// A check escaped; confinement failed and only trusted input may be decoded.
    TrustedInputOnly,
}

impl IsolationState {
    /// Short stable label for status surfaces; degraded states are never labelled secure.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Confined => "confined",
            Self::ReducedIsolation => "reduced isolation",
            Self::TrustedInputOnly => "trusted input only",
        }
    }

    /// Whether this state must be surfaced to the user as a limitation.
    #[must_use]
    pub const fn is_degraded(self) -> bool {
        !matches!(self, Self::Confined)
    }

    /// Decides whether media from `origin` may be activated under this state.
    ///
    /// # Errors
    ///
    /// Returns [`ActivationRefused`] for untrusted community media unless the state is
    /// [`IsolationState::Confined`].
    pub const fn admit(self, origin: MediaOrigin) -> Result<(), ActivationRefused> {
        match (self, origin) {
            (_, MediaOrigin::Trusted) | (Self::Confined, MediaOrigin::UntrustedCommunity) => Ok(()),
            (state, MediaOrigin::UntrustedCommunity) => Err(ActivationRefused { state }),
        }
    }
}

/// Provenance class of media awaiting activation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MediaOrigin {
    /// Media the local user chose or bundled first-party media.
    Trusted,
    /// Media from community packages or other untrusted sources.
    UntrustedCommunity,
}

/// Untrusted media was refused because worker confinement is not proven.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ActivationRefused {
    /// The degraded state that caused the refusal.
    pub state: IsolationState,
}

impl core::fmt::Display for ActivationRefused {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "untrusted community media is disabled: worker isolation is {}",
            self.state.label()
        )
    }
}

impl std::error::Error for ActivationRefused {}

#[cfg(test)]
mod tests {
    use super::{
        CheckOutcome, ConfinementCheck, ConfinementEvidence, EnvironmentWorkarounds,
        IsolationState, MediaOrigin,
    };

    fn all_contained() -> ConfinementEvidence {
        ConfinementCheck::ALL
            .into_iter()
            .fold(ConfinementEvidence::not_run(), |evidence, check| {
                evidence.with(check, CheckOutcome::Contained)
            })
    }

    #[test]
    fn default_evidence_is_reduced_isolation_and_refuses_untrusted_media() {
        let state = ConfinementEvidence::default().isolation_state();
        assert_eq!(state, IsolationState::ReducedIsolation);
        assert!(state.is_degraded());
        assert_eq!(state.admit(MediaOrigin::Trusted), Ok(()));
        let refused = state.admit(MediaOrigin::UntrustedCommunity).unwrap_err();
        assert_eq!(refused.state, IsolationState::ReducedIsolation);
        assert_eq!(
            refused.to_string(),
            "untrusted community media is disabled: worker isolation is reduced isolation"
        );
    }

    #[test]
    fn only_fully_contained_evidence_admits_untrusted_media() {
        let evidence = all_contained();
        assert_eq!(evidence.unproven().count(), 0);
        assert_eq!(evidence.isolation_state(), IsolationState::Confined);
        assert_eq!(
            IsolationState::Confined.admit(MediaOrigin::UntrustedCommunity),
            Ok(())
        );
    }

    #[test]
    fn any_escape_is_trusted_input_only_even_with_other_gaps() {
        for check in ConfinementCheck::ALL {
            let escaped = all_contained().with(check, CheckOutcome::Escaped);
            assert_eq!(
                escaped.isolation_state(),
                IsolationState::TrustedInputOnly,
                "{}",
                check.id()
            );
            let mixed = ConfinementEvidence::not_run().with(check, CheckOutcome::Escaped);
            assert_eq!(mixed.isolation_state(), IsolationState::TrustedInputOnly);
            assert!(
                mixed
                    .isolation_state()
                    .admit(MediaOrigin::UntrustedCommunity)
                    .is_err()
            );
        }
    }

    #[test]
    fn each_unproven_outcome_degrades_a_single_check() {
        for outcome in [
            CheckOutcome::Inconclusive,
            CheckOutcome::Unsupported,
            CheckOutcome::NotRun,
        ] {
            for check in ConfinementCheck::ALL {
                let evidence = all_contained().with(check, outcome);
                assert_eq!(evidence.isolation_state(), IsolationState::ReducedIsolation);
                assert_eq!(evidence.unproven().collect::<Vec<_>>(), [(check, outcome)]);
            }
        }
    }

    #[test]
    fn elevated_or_broad_home_access_is_not_accepted_as_proof() {
        for workarounds in [
            EnvironmentWorkarounds {
                elevated: true,
                broad_home_access: false,
            },
            EnvironmentWorkarounds {
                elevated: false,
                broad_home_access: true,
            },
        ] {
            let evidence = all_contained().with_workarounds(workarounds);
            assert_eq!(evidence.workarounds(), workarounds);
            assert_eq!(evidence.isolation_state(), IsolationState::ReducedIsolation);
        }
    }

    /// The SEC-002 Windows run recorded in `tests/platform/windows-worker-confinement.md`
    /// (Windows 11 Home 10.0.26300 x64, unelevated): file read/write and child creation were
    /// denied, the launch-side handle-inheritance audit and the CPU/job-commit lifecycle scenarios
    /// passed, loopback stayed pending, DNS resolution of a reserved `.invalid` name reported
    /// `WSAHOST_NOT_FOUND` (indistinguishable from an offline resolver, so inconclusive), and the
    /// sibling nested-media open and directory listing were both denied with Win32 5.
    #[test]
    fn recorded_windows_spike_tuple_is_reduced_isolation() {
        use CheckOutcome::{Contained, Inconclusive};
        let evidence = ConfinementEvidence::not_run()
            .with(ConfinementCheck::UnrelatedFileRead, Contained)
            .with(ConfinementCheck::UnrelatedFileWrite, Contained)
            .with(ConfinementCheck::NetworkConnect, Inconclusive)
            .with(ConfinementCheck::DnsResolution, Inconclusive)
            .with(ConfinementCheck::InheritedHandleEscape, Contained)
            .with(ConfinementCheck::NestedMediaIo, Contained)
            .with(ConfinementCheck::ChildProcessCreation, Contained)
            .with(ConfinementCheck::CpuExhaustion, Contained)
            .with(ConfinementCheck::MemoryExhaustion, Contained);
        let state = evidence.isolation_state();
        assert_eq!(state, IsolationState::ReducedIsolation);
        assert_eq!(state.label(), "reduced isolation");
        assert!(state.admit(MediaOrigin::UntrustedCommunity).is_err());
        assert_eq!(
            evidence
                .unproven()
                .map(|(check, _)| check.id())
                .collect::<Vec<_>>(),
            ["network_connect", "dns_resolution"]
        );
    }

    #[test]
    fn check_ids_are_unique_and_ordered() {
        let ids = ConfinementCheck::ALL.map(ConfinementCheck::id);
        let mut sorted = ids;
        sorted.sort_unstable();
        let mut unique = sorted.to_vec();
        unique.dedup();
        assert_eq!(unique.len(), ids.len());
        for (index, check) in ConfinementCheck::ALL.into_iter().enumerate() {
            assert_eq!(check.index(), index);
        }
    }
}
