//! PWR-003: bounded battery, thermal, and static-idle power policy.
//!
//! Fixtures are inline synthetic readings and monotonic timestamps; no host sensors are read.

use ascii_config::{SettingValue, policy_descriptors};
use ascii_runtime::{
    BatteryPolicyConfig, BatteryReading, BatterySignal, DecoderDirective, EffectiveMode,
    FrameRetention, LoopDirective, OnBattery, PauseArbiter, PauseReason, PlaybackPositionPolicy,
    PolicyResponse, PowerPolicy, PowerPolicyError, PowerResponses, ReasonCode, ReasonScope,
    RenderBudget, SampleOutcome, SignalOutcome, SourceMotion, ThermalLevel, ThermalPolicyConfig,
    ThermalReading, ThermalSignal, UnknownCause, WorkInput, WorkPlan, aggregate_decoder,
    effective_budget, work_plan,
};

const SECOND: u64 = 1_000_000_000;

fn policy() -> PowerPolicy {
    PowerPolicy::new(BatteryPolicyConfig::DEFAULT, ThermalPolicyConfig::DEFAULT)
        .expect("default policy is valid")
}

fn arbiter() -> PauseArbiter {
    let responses = PowerResponses::new(
        PolicyResponse::Throttle,
        PolicyResponse::Throttle,
        PolicyResponse::Throttle,
    );
    PauseArbiter::new(responses, 4)
}

fn discharging(percent: f32) -> BatteryReading {
    BatteryReading::Discharging { percent }
}

fn requested() -> RenderBudget {
    RenderBudget {
        fps: 60,
        columns: 240,
        rows: 80,
    }
}

mod hysteresis {
    use super::*;

    /// Noise around the threshold, then a climb inside the band, then noise around the recovery
    /// point: exactly one entry and one exit.
    #[test]
    fn threshold_noise_fixture_enters_and_exits_once() {
        let mut policy = policy();
        let fixture: &[f32] = &[
            // Above threshold, normal.
            40.0, 30.0, 22.0, 21.0, 20.4, // Oscillation around the 20% threshold.
            19.9, 20.1, 20.6, 19.8, 21.5, 20.0, 22.9, 19.5, 23.0, 21.0,
            // Inside the 20-25% hysteresis band.
            24.0, 24.9, 23.1, 24.99, 22.0, // Recovery point 25%.
            25.0, // Noise around the recovery point and down into the band again.
            24.9, 25.1, 24.0, 23.0, 21.0, 20.5,
        ];
        let mut lows = Vec::new();
        for (index, percent) in fixture.iter().enumerate() {
            let now = (index as u64 + 1) * SECOND;
            assert_eq!(
                policy.observe_battery(discharging(*percent), now),
                SampleOutcome::Accepted
            );
            let status = policy.evaluate(now);
            lows.push(status.battery_reason);
        }
        let entries = lows.windows(2).filter(|pair| !pair[0] && pair[1]).count();
        let exits = lows.windows(2).filter(|pair| pair[0] && !pair[1]).count();
        assert_eq!((entries, exits), (1, 1), "mode flapped: {lows:?}");
        let status = policy.evaluate(fixture.len() as u64 * SECOND);
        assert_eq!(status.battery_transitions, 2);
        assert_eq!(status.low_battery_percent, 20);
        assert_eq!(status.recovery_percent, 25);
        // Entry happened at the first value at or below 20%, exit at the first value >= 25%.
        assert_eq!(lows.iter().position(|low| *low), Some(5));
        assert_eq!(lows.iter().rposition(|low| *low), Some(19));
    }

    #[test]
    fn arbiter_sees_single_acquire_and_release_for_noise() {
        let mut policy = policy();
        let mut arbiter = arbiter();
        let mut applied = 0;
        for (index, percent) in [21.0, 19.0, 21.0, 19.0, 24.0, 19.0, 26.0, 24.0, 26.0]
            .iter()
            .enumerate()
        {
            let now = (index as u64 + 1) * SECOND;
            policy.observe_battery(discharging(*percent), now);
            let sync = policy
                .sync_arbiter(&mut arbiter, now)
                .expect("global scope");
            if matches!(sync.battery, SignalOutcome::Applied { .. }) {
                applied += 1;
            }
        }
        assert_eq!(applied, 2);
        assert!(arbiter.decision(None).is_playing());
    }

    #[test]
    fn invalid_noise_while_low_keeps_the_latch() {
        let mut policy = policy();
        policy.observe_battery(discharging(10.0), SECOND);
        for (step, noise) in [f32::NAN, f32::INFINITY, -3.0, 140.0].iter().enumerate() {
            let now = (step as u64 + 2) * SECOND;
            assert_eq!(
                policy.observe_battery(discharging(*noise), now),
                SampleOutcome::Invalid
            );
            let status = policy.evaluate(now);
            assert!(status.battery_reason, "noise {noise} cleared low state");
            assert_eq!(status.battery, BatterySignal::Low { percent: 10.0 });
        }
        let status = policy.evaluate(6 * SECOND);
        assert_eq!(status.battery_transitions, 1);
        assert_eq!(status.invalid_samples, 4);
    }

    #[test]
    fn external_power_clears_and_battery_reenters_only_below_threshold() {
        let mut policy = policy();
        policy.observe_battery(discharging(15.0), SECOND);
        assert!(policy.evaluate(SECOND).battery_reason);
        policy.observe_battery(BatteryReading::ExternalPower, 2 * SECOND);
        let status = policy.evaluate(2 * SECOND);
        assert_eq!(status.battery, BatterySignal::ExternalPower);
        assert!(!status.battery_reason);
        // Unplugged inside the band: not low until the threshold is crossed again.
        policy.observe_battery(discharging(22.0), 3 * SECOND);
        assert!(!policy.evaluate(3 * SECOND).battery_reason);
        policy.observe_battery(discharging(20.0), 4 * SECOND);
        assert!(policy.evaluate(4 * SECOND).battery_reason);
    }

    #[test]
    fn out_of_order_samples_are_ignored() {
        let mut policy = policy();
        policy.observe_battery(discharging(50.0), 10 * SECOND);
        assert_eq!(
            policy.observe_battery(discharging(5.0), 9 * SECOND),
            SampleOutcome::OutOfOrder
        );
        assert_eq!(
            policy.observe_battery(discharging(5.0), 10 * SECOND),
            SampleOutcome::OutOfOrder
        );
        assert!(!policy.evaluate(10 * SECOND).battery_reason);
    }

    #[test]
    fn thermal_band_does_not_flap() {
        let mut policy = policy();
        let levels = [
            ThermalLevel::Nominal,
            ThermalLevel::Fair,
            ThermalLevel::Serious,
            ThermalLevel::Fair,
            ThermalLevel::Serious,
            ThermalLevel::Fair,
            ThermalLevel::Critical,
            ThermalLevel::Fair,
            ThermalLevel::Nominal,
            ThermalLevel::Fair,
        ];
        let mut elevated = Vec::new();
        for (index, level) in levels.iter().enumerate() {
            let now = (index as u64 + 1) * SECOND;
            policy.observe_thermal(ThermalReading::Level(*level), now);
            elevated.push(policy.evaluate(now).thermal_reason);
        }
        assert_eq!(
            elevated,
            [
                false, false, true, true, true, true, true, true, false, false
            ]
        );
        assert_eq!(policy.evaluate(10 * SECOND).thermal_transitions, 2);
    }
}

mod unknown_sensor {
    use super::*;

    #[test]
    fn missing_sensors_are_unknown_and_neutral() {
        let mut policy = policy();
        let mut arbiter = arbiter();
        let status = policy.evaluate(SECOND);
        assert_eq!(
            status.battery,
            BatterySignal::Unknown(UnknownCause::NotObserved)
        );
        assert_eq!(
            status.thermal,
            ThermalSignal::Unknown(UnknownCause::NotObserved)
        );
        assert!(!status.battery_reason && !status.thermal_reason);

        for (reading, cause) in [
            (BatteryReading::Absent, UnknownCause::Absent),
            (BatteryReading::Unavailable, UnknownCause::Unavailable),
        ] {
            let mut policy = self::policy();
            policy.observe_battery(reading, SECOND);
            policy.observe_thermal(ThermalReading::Unavailable, SECOND);
            let sync = policy.sync_arbiter(&mut arbiter, SECOND).expect("global");
            assert_eq!(sync.status.battery, BatterySignal::Unknown(cause));
            assert_eq!(
                sync.status.thermal,
                ThermalSignal::Unknown(UnknownCause::Unavailable)
            );
            assert!(!sync.status.battery_reason && !sync.status.thermal_reason);
            // Unavailable thermal support never stops basic playback.
            assert!(arbiter.decision(None).is_playing());
        }
    }

    #[test]
    fn nan_and_out_of_range_without_history_are_unknown_not_zero() {
        for noise in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -0.5, 100.5] {
            let mut policy = policy();
            assert_eq!(
                policy.observe_battery(discharging(noise), SECOND),
                SampleOutcome::Invalid
            );
            let status = policy.evaluate(SECOND);
            assert_eq!(
                status.battery,
                BatterySignal::Unknown(UnknownCause::Invalid)
            );
            assert!(!status.battery_reason, "{noise} was treated as low battery");
        }
    }

    #[test]
    fn stale_readings_become_unknown_and_release_the_reason() {
        let mut policy = policy();
        let mut arbiter = arbiter();
        policy.observe_battery(discharging(5.0), SECOND);
        policy.observe_thermal(ThermalReading::Level(ThermalLevel::Critical), SECOND);
        let sync = policy.sync_arbiter(&mut arbiter, SECOND).expect("global");
        assert!(sync.status.battery_reason && sync.status.thermal_reason);
        assert_eq!(arbiter.decision(None).mode, EffectiveMode::Throttled);

        let stale_at = SECOND + BatteryPolicyConfig::DEFAULT.stale_after_ns + 1;
        let sync = policy.sync_arbiter(&mut arbiter, stale_at).expect("global");
        assert_eq!(
            sync.status.battery,
            BatterySignal::Unknown(UnknownCause::Stale)
        );
        assert_eq!(
            sync.status.thermal,
            ThermalSignal::Unknown(UnknownCause::Stale)
        );
        assert!(!sync.status.battery_reason && !sync.status.thermal_reason);
        assert!(arbiter.decision(None).is_playing());
        // A stale reading followed by invalid noise stays unknown rather than critical.
        policy.observe_battery(discharging(f32::NAN), stale_at + 1);
        assert!(!policy.evaluate(stale_at + 1).battery_reason);
    }
}

mod composition {
    use super::*;

    #[test]
    fn power_policy_never_relaxes_user_or_safety_state() {
        let mut policy = policy();
        let mut arbiter = arbiter();
        arbiter
            .acquire(PauseReason::UserPause, ReasonScope::Global, 1)
            .expect("global user pause");
        policy.observe_battery(discharging(10.0), SECOND);
        policy.sync_arbiter(&mut arbiter, SECOND).expect("global");
        let decision = arbiter.decision(None);
        assert_eq!(decision.mode, EffectiveMode::Paused);
        assert_eq!(
            decision.reason.map(|detail| detail.reason),
            Some(PauseReason::UserPause)
        );
        assert_eq!(decision.requested_power, Some(PolicyResponse::Throttle));

        // Battery recovers: the user pause remains.
        policy.observe_battery(BatteryReading::ExternalPower, 2 * SECOND);
        policy
            .sync_arbiter(&mut arbiter, 2 * SECOND)
            .expect("global");
        assert_eq!(arbiter.decision(None).mode, EffectiveMode::Paused);

        arbiter
            .acquire(PauseReason::HostFault, ReasonScope::Global, 1)
            .expect("global fault");
        policy.observe_battery(discharging(10.0), 3 * SECOND);
        policy
            .sync_arbiter(&mut arbiter, 3 * SECOND)
            .expect("global");
        assert_eq!(arbiter.decision(None).mode, EffectiveMode::Suspended);
    }

    #[test]
    fn on_battery_choice_selects_the_arbiter_response() {
        for (choice, mode) in [
            (OnBattery::Continue, EffectiveMode::Playing),
            (OnBattery::Reduce, EffectiveMode::Throttled),
            (OnBattery::Static, EffectiveMode::Static),
            (OnBattery::Pause, EffectiveMode::Paused),
        ] {
            let config = BatteryPolicyConfig {
                on_battery: choice,
                ..BatteryPolicyConfig::DEFAULT
            };
            let mut policy = PowerPolicy::new(config, ThermalPolicyConfig::DEFAULT).expect("valid");
            let mut arbiter = arbiter();
            policy.observe_battery(discharging(1.0), SECOND);
            policy.sync_arbiter(&mut arbiter, SECOND).expect("global");
            assert_eq!(arbiter.decision(None).mode, mode, "{choice:?}");
            // The caller's power-saver response is preserved.
            assert_eq!(arbiter.responses().power_saver, PolicyResponse::Throttle);
        }
    }

    #[test]
    fn effective_budget_is_an_override_not_a_mutation() {
        let mut policy = policy();
        let mut arbiter = arbiter();
        let config = policy.battery_config();
        let playing = effective_budget(&config, requested(), &arbiter.decision(None));
        assert_eq!(playing.effective, requested());
        assert_eq!(playing.limited_by, None);

        policy.observe_battery(discharging(10.0), SECOND);
        policy.sync_arbiter(&mut arbiter, SECOND).expect("global");
        let reduced = effective_budget(&config, requested(), &arbiter.decision(None));
        assert_eq!(reduced.requested, requested());
        assert_eq!(
            reduced.effective,
            RenderBudget {
                fps: 10,
                columns: 180,
                rows: 60,
            }
        );
        assert_eq!(reduced.limited_by, Some(ReasonCode::LowBattery));

        // A request already below the caps is not raised.
        let small = RenderBudget {
            fps: 5,
            columns: 40,
            rows: 0,
        };
        let budget = effective_budget(&config, small, &arbiter.decision(None));
        assert_eq!(
            budget.effective,
            RenderBudget {
                fps: 5,
                columns: 30,
                rows: 0,
            }
        );

        // Static response schedules no frames.
        let static_config = BatteryPolicyConfig {
            on_battery: OnBattery::Static,
            ..config
        };
        let mut static_policy =
            PowerPolicy::new(static_config, ThermalPolicyConfig::DEFAULT).expect("valid");
        let mut arbiter = self::arbiter();
        static_policy.observe_battery(discharging(10.0), SECOND);
        static_policy
            .sync_arbiter(&mut arbiter, SECOND)
            .expect("global");
        let budget = effective_budget(&static_config, requested(), &arbiter.decision(None));
        assert_eq!(budget.effective.fps, 0);
        assert_eq!(budget.limited_by, Some(ReasonCode::PowerPolicyPause));
    }

    #[test]
    fn aggregate_caps_take_the_minimum() {
        let cap = RenderBudget {
            fps: 30,
            columns: 300,
            rows: 0,
        };
        assert_eq!(
            requested().min(cap),
            RenderBudget {
                fps: 30,
                columns: 240,
                rows: 80,
            }
        );
    }
}

mod static_idle {
    use super::*;

    fn input(motion: SourceMotion, mode: EffectiveMode) -> WorkInput {
        WorkInput {
            motion,
            mode,
            fps: if matches!(mode, EffectiveMode::Playing | EffectiveMode::Throttled) {
                30
            } else {
                0
            },
            position: PlaybackPositionPolicy::RestoreSavedPosition,
            has_frame: true,
            idle_for_ns: 0,
            release_decoder_after_ns: 30 * SECOND,
        }
    }

    /// Minimal idle trace: counts the decode requests, conversions, and timer wakeups a host
    /// loop would perform when it follows a plan for `seconds` seconds.
    #[derive(Default, Debug, PartialEq)]
    struct IdleTrace {
        decode_requests: u64,
        conversions: u64,
        timer_wakeups: u64,
    }

    fn trace(plan: &WorkPlan, seconds: u64) -> IdleTrace {
        let mut trace = IdleTrace::default();
        let rate = |directive: LoopDirective| match directive {
            LoopDirective::Continuous { fps } => u64::from(fps),
            _ => 0,
        };
        if let DecoderDirective::Run { fps } = plan.decoder {
            trace.decode_requests += u64::from(fps) * seconds;
        }
        trace.conversions += rate(plan.conversion) * seconds;
        trace.timer_wakeups += rate(plan.conversion).max(rate(plan.render)) * seconds;
        trace
    }

    #[test]
    fn static_images_never_schedule_recurring_work() {
        for mode in [
            EffectiveMode::Playing,
            EffectiveMode::Throttled,
            EffectiveMode::Static,
            EffectiveMode::Paused,
            EffectiveMode::Suspended,
        ] {
            let plan = work_plan(input(SourceMotion::StaticImage, mode));
            assert!(!plan.has_recurring_work(), "{mode:?}: {plan:?}");
            assert_eq!(trace(&plan, 600), IdleTrace::default());
        }
        let first = work_plan(WorkInput {
            has_frame: false,
            ..input(SourceMotion::StaticImage, EffectiveMode::Playing)
        });
        assert_eq!(first.decoder, DecoderDirective::DecodeOnce);
    }

    #[test]
    fn policy_paused_animation_idles_then_releases_the_decoder() {
        for mode in [EffectiveMode::Static, EffectiveMode::Paused] {
            let plan = work_plan(input(SourceMotion::Animated, mode));
            assert_eq!(plan.decoder, DecoderDirective::Idle);
            assert_eq!(plan.conversion, LoopDirective::Stopped);
            assert_eq!(plan.retention, FrameRetention::LastFrame);
            assert_eq!(trace(&plan, 600), IdleTrace::default());

            let later = work_plan(WorkInput {
                idle_for_ns: 30 * SECOND,
                ..input(SourceMotion::Animated, mode)
            });
            assert_eq!(later.decoder, DecoderDirective::Release);
            assert!(!later.has_recurring_work());
        }
        let playing = work_plan(input(SourceMotion::Animated, EffectiveMode::Playing));
        assert_eq!(
            trace(&playing, 1),
            IdleTrace {
                decode_requests: 30,
                conversions: 30,
                timer_wakeups: 30,
            }
        );
    }

    #[test]
    fn suspended_retention_follows_resume_mode() {
        let restore = work_plan(input(SourceMotion::Animated, EffectiveMode::Suspended));
        assert_eq!(restore.decoder, DecoderDirective::Release);
        assert_eq!(restore.retention, FrameRetention::LastFrame);
        let realign = work_plan(WorkInput {
            position: PlaybackPositionPolicy::RealignToClock,
            ..input(SourceMotion::Animated, EffectiveMode::Suspended)
        });
        assert_eq!(realign.retention, FrameRetention::None);
        assert!(!realign.has_recurring_work());
    }

    #[test]
    fn shared_source_decodes_once_at_the_highest_demand() {
        let fast = work_plan(input(SourceMotion::Animated, EffectiveMode::Playing));
        let slow = work_plan(WorkInput {
            fps: 10,
            ..input(SourceMotion::Animated, EffectiveMode::Throttled)
        });
        let paused = work_plan(input(SourceMotion::Animated, EffectiveMode::Paused));
        assert_eq!(
            aggregate_decoder([&slow, &fast, &paused]),
            DecoderDirective::Run { fps: 30 }
        );
        assert_eq!(
            aggregate_decoder([&paused, &paused]),
            DecoderDirective::Idle
        );
        assert_eq!(aggregate_decoder([]), DecoderDirective::Release);
    }

    #[test]
    fn battery_static_profile_produces_an_idle_trace() {
        let config = BatteryPolicyConfig {
            on_battery: OnBattery::Static,
            ..BatteryPolicyConfig::DEFAULT
        };
        let mut policy = PowerPolicy::new(config, ThermalPolicyConfig::DEFAULT).expect("valid");
        let mut arbiter = arbiter();
        policy.observe_battery(discharging(8.0), SECOND);
        policy.sync_arbiter(&mut arbiter, SECOND).expect("global");
        let decision = arbiter.decision(None);
        let budget = effective_budget(&config, requested(), &decision);
        let plan = work_plan(WorkInput {
            motion: SourceMotion::Animated,
            mode: decision.mode,
            fps: budget.effective.fps,
            position: PlaybackPositionPolicy::RestoreSavedPosition,
            has_frame: true,
            idle_for_ns: 0,
            release_decoder_after_ns: 30 * SECOND,
        });
        assert_eq!(trace(&plan, 3_600), IdleTrace::default());
    }
}

mod config {
    use super::*;

    fn default_integer(key: &str) -> i64 {
        let descriptors = policy_descriptors().expect("policy descriptors");
        let descriptor = descriptors
            .iter()
            .find(|descriptor| descriptor.key().as_str() == key)
            .unwrap_or_else(|| panic!("{key} missing"));
        match descriptor.default() {
            SettingValue::Integer(value) => *value,
            other => panic!("{key} default {other:?}"),
        }
    }

    #[test]
    fn defaults_match_the_settings_registry() {
        let config = BatteryPolicyConfig::DEFAULT;
        assert_eq!(
            i64::from(config.battery_fps),
            default_integer("power.battery-fps")
        );
        assert_eq!(
            i64::from(config.low_battery_percent),
            default_integer("power.low-battery-percent")
        );
        assert_eq!(
            i64::from(config.low_battery_hysteresis),
            default_integer("power.low-battery-hysteresis")
        );
        assert_eq!(config.on_battery, OnBattery::Reduce);
        assert_eq!(OnBattery::from_setting("reduce"), Some(OnBattery::Reduce));
        assert_eq!(OnBattery::from_setting("static"), Some(OnBattery::Static));
        assert_eq!(OnBattery::from_setting("zero"), None);
    }

    #[test]
    fn out_of_range_settings_are_rejected() {
        let cases = [
            (
                BatteryPolicyConfig {
                    battery_fps: 0,
                    ..BatteryPolicyConfig::DEFAULT
                },
                "power.battery-fps",
            ),
            (
                BatteryPolicyConfig {
                    low_battery_percent: 51,
                    ..BatteryPolicyConfig::DEFAULT
                },
                "power.low-battery-percent",
            ),
            (
                BatteryPolicyConfig {
                    low_battery_hysteresis: 0,
                    ..BatteryPolicyConfig::DEFAULT
                },
                "power.low-battery-hysteresis",
            ),
        ];
        for (config, key) in cases {
            assert_eq!(
                PowerPolicy::new(config, ThermalPolicyConfig::DEFAULT).err(),
                Some(PowerPolicyError::OutOfRange { key })
            );
        }
        let thermal = ThermalPolicyConfig {
            clear_at: ThermalLevel::Serious,
            ..ThermalPolicyConfig::DEFAULT
        };
        assert!(PowerPolicy::new(BatteryPolicyConfig::DEFAULT, thermal).is_err());
    }

    #[test]
    fn disabled_thermal_policy_never_asserts() {
        let thermal = ThermalPolicyConfig {
            response: None,
            ..ThermalPolicyConfig::DEFAULT
        };
        let mut policy = PowerPolicy::new(BatteryPolicyConfig::DEFAULT, thermal).expect("valid");
        let mut arbiter = arbiter();
        policy.observe_thermal(ThermalReading::Level(ThermalLevel::Critical), SECOND);
        let sync = policy.sync_arbiter(&mut arbiter, SECOND).expect("global");
        assert!(!sync.status.thermal_reason);
        assert!(arbiter.decision(None).is_playing());
    }
}
