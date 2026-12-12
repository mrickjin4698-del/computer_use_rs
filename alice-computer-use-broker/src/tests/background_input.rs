//! Deterministic tests use no event taps, desktop windows or global input.
//! The ignored tests require the explicit platform fixture runners.
use super::*;
use crate::{interaction_action_class, ComputerInteractionLease, ObservationBaseline};

const USER: u32 = 20;
const TARGET: u32 = 42;

fn surfaces() -> Vec<Window> {
    let mut user = window("editor", true);
    user.process_id = Some(USER);
    let mut target = window("browser", false);
    target.process_id = Some(TARGET);
    vec![user, target]
}

fn pointer() -> ComputerExecutionRequest {
    let target = window("browser", false);
    ComputerExecutionRequest::pixel(
        ComputerAction::MovePointer { to: target.bounds },
        Some(target.id),
    )
    .background_only()
}

fn application() -> ComputerExecutionRequest {
    ComputerExecutionRequest::application(
        ComputerAction::KeyPress {
            key: "a".into(),
            target: None,
        },
        browser_application(),
    )
    .background_only()
}

fn invoke() -> ComputerExecutionRequest {
    ComputerExecutionRequest::semantic(SemanticAction::Invoke {
        element_id: ElementId::new("bound-control"),
    })
    .background_only()
}

fn guard() -> ComputerInteractionGuard {
    ComputerInteractionGuard::new(Arc::new(InputActivityMonitor::for_test(true)))
}

fn bind(
    guard: &ComputerInteractionGuard,
    request: &ComputerExecutionRequest,
    windows: &[Window],
) -> ComputerInteractionLease {
    let session = session();
    let mut lease = guard
        .begin_lease(
            &desktop_lease(&session),
            &session,
            interaction_action_class(request),
            Some(windows[1].id.clone()),
        )
        .unwrap();
    lease.target_application = request.target_application().cloned();
    guard.bind_background_input(&mut lease, request, windows, Some(&windows[1]));
    lease
}

#[test]
fn foreground_typing_and_pointer_activity_can_span_capture_and_dispatch() {
    let windows = surfaces();
    for request in [
        pointer(),
        #[cfg(target_os = "macos")]
        application(),
        invoke(),
    ] {
        let guard = guard();
        let observation = ObservationBaseline(guard.monitor.snapshot());
        guard
            .monitor
            .hardware_for_test(InputEventKind::Keyboard, USER);
        let mut lease = bind(&guard, &request, &windows);
        lease.include_observation(observation).unwrap();
        for kind in [
            InputEventKind::MouseMove,
            InputEventKind::MouseButton,
            InputEventKind::MouseWheel,
        ] {
            guard.monitor.hardware_for_test(kind, USER);
        }
        guard
            .preflight(&lease, &windows, None, false, true)
            .unwrap();
        guard
            .monitor
            .record_for_test(InputSource::AliceInjected, InputEventKind::Keyboard);
        guard
            .monitor
            .hardware_for_test(InputEventKind::Keyboard, USER);
        guard
            .postflight(&mut lease, || Some(windows.clone()))
            .unwrap();
        assert_eq!(guard.state(), InteractionState::NoConflict);
        assert_eq!(lease.last_hardware_input_sequence, 5);
        assert_eq!(lease.last_alice_input_sequence, 1);
    }
}

#[test]
fn returning_to_foreground_cannot_hide_a_click_or_scroll_over_the_target() {
    let windows = surfaces();
    for pid in [0, TARGET, 77] {
        for kind in [InputEventKind::MouseButton, InputEventKind::MouseWheel] {
            let guard = guard();
            let observation = ObservationBaseline(guard.monitor.snapshot());
            guard.monitor.hardware_for_test(kind, pid);
            guard
                .monitor
                .hardware_for_test(InputEventKind::Keyboard, USER);
            let mut lease = bind(&guard, &pointer(), &windows);
            lease.include_observation(observation).unwrap();
            assert!(matches!(
                guard.preflight(&lease, &windows, None, false, true),
                Err(BrokerError::UserTakeover)
            ));
        }
    }
}

#[test]
fn an_event_to_the_target_during_dispatch_makes_the_outcome_unknown() {
    let windows = surfaces();
    let guard = guard();
    let mut lease = bind(&guard, &pointer(), &windows);
    guard
        .monitor
        .hardware_for_test(InputEventKind::Keyboard, USER);
    guard
        .preflight(&lease, &windows, None, false, true)
        .unwrap();
    guard
        .monitor
        .hardware_for_test(InputEventKind::MouseWheel, TARGET);
    assert!(matches!(
        guard.postflight(&mut lease, || Some(windows)),
        Err(BrokerError::OutcomeUnknown { code, .. }) if code == "USER_TAKEOVER"
    ));
}

#[test]
fn hook_thread_can_revoke_admission_at_every_dispatch_boundary() {
    use std::sync::mpsc::sync_channel;
    let guard = guard();
    let windows = surfaces();
    std::thread::scope(|scope| {
        let (emit, commands) = sync_channel(0);
        let (done, acknowledged) = sync_channel(0);
        let hook = Arc::clone(&guard.monitor);
        scope.spawn(move || {
            while let Ok(pid) = commands.recv() {
                // An unrelated final keystroke must never hide a takeover.
                hook.hardware_for_test(InputEventKind::MouseButton, pid);
                hook.hardware_for_test(InputEventKind::Keyboard, USER);
                done.send(()).unwrap();
            }
        });
        let input = |pid| {
            emit.send(pid).unwrap();
            acknowledged.recv().unwrap();
        };
        let preflight =
            |lease: &ComputerInteractionLease| guard.preflight(lease, &windows, None, false, true);
        for pass in 0..32 {
            let request = match pass % 3 {
                0 => invoke(),
                #[cfg(target_os = "macos")]
                1 => application(),
                _ => pointer(),
            };
            for pid in [USER, 0, TARGET, 77] {
                for stage in 0..4 {
                    let observation = ObservationBaseline(guard.monitor.snapshot());
                    input(if stage == 0 { pid } else { USER });
                    let mut lease = bind(&guard, &request, &windows);
                    lease.include_observation(observation).unwrap();
                    if stage == 0 && pid != USER {
                        assert!(matches!(preflight(&lease), Err(BrokerError::UserTakeover)));
                        continue;
                    }
                    preflight(&lease).unwrap();
                    if stage == 1 {
                        input(pid);
                        if pid != USER {
                            assert!(matches!(preflight(&lease), Err(BrokerError::UserTakeover)));
                            continue;
                        }
                    }
                    preflight(&lease).unwrap();
                    if stage == 2 {
                        input(pid);
                    }
                    let outcome = guard.postflight(&mut lease, || {
                        if stage == 3 {
                            input(pid);
                        }
                        Some(windows.clone())
                    });
                    if pid == USER {
                        outcome.unwrap();
                        assert_eq!(
                            lease.last_hardware_input_sequence,
                            guard.monitor.snapshot().hardware_sequence
                        );
                    } else {
                        assert!(
                            matches!(outcome, Err(BrokerError::OutcomeUnknown { code, .. })
                            if code == "USER_TAKEOVER")
                        );
                    }
                }
            }
            let mut lease = bind(&guard, &request, &windows);
            preflight(&lease).unwrap();
            input(USER);
            let outcome = guard.postflight(&mut lease, || {
                let mut changed = windows.clone();
                changed[0].active = false;
                changed[1].active = true;
                input(USER);
                Some(changed)
            });
            assert!(
                matches!(outcome, Err(BrokerError::OutcomeUnknown { code, .. })
                if code == "USER_TAKEOVER")
            );
        }
    });
}

#[test]
fn same_application_and_held_gestures_cannot_share_input() {
    let guard = guard();
    let mut windows = surfaces();
    windows[0].process_id = Some(TARGET);
    let lease = bind(&guard, &pointer(), &windows);
    guard
        .monitor
        .hardware_for_test(InputEventKind::Keyboard, TARGET);
    assert!(matches!(
        guard.preflight(&lease, &windows, None, false, true),
        Err(BrokerError::UserTakeover)
    ));
    let windows = surfaces();
    let down = ComputerExecutionRequest::pixel(
        ComputerAction::KeyDown {
            key: "shift".into(),
            target: None,
        },
        Some(windows[1].id.clone()),
    )
    .background_only();
    let held = bind(&guard, &down, &windows);
    assert!(held.background_input.is_none());
    guard.commit_gesture(&held.session_id, &held);
    guard
        .monitor
        .hardware_for_test(InputEventKind::Keyboard, USER);
    let next = bind(&guard, &pointer(), &windows);
    assert!(matches!(
        guard.preflight(&next, &windows, None, false, true),
        Err(BrokerError::UserTakeover)
    ));
}

#[test]
fn only_registered_view_drops_may_overlap_hardware_input() {
    use alice_computer_use_core::{FileDestination, Point};

    let windows = surfaces();
    let delivery = |destination| {
        ComputerExecutionRequest::pixel(
            ComputerAction::DeliverFiles {
                files: vec!["/approved/file.txt".into()],
                destination,
            },
            Some(windows[1].id.clone()),
        )
        .background_only()
    };
    let guard = guard();
    let open = bind(&guard, &delivery(FileDestination::OpenDocuments), &windows);
    let drop = bind(
        &guard,
        &delivery(FileDestination::DropAt(Point { x: 5.0, y: 8.0 })),
        &windows,
    );
    guard
        .monitor
        .hardware_for_test(InputEventKind::Keyboard, USER);
    assert!(guard.preflight(&drop, &windows, None, false, true).is_ok());
    assert!(matches!(
        guard.preflight(&open, &windows, None, false, true),
        Err(BrokerError::UserTakeover)
    ));
}

#[test]
fn preferred_takeover_and_unbound_routes_never_share_the_foreground() {
    let windows = surfaces();
    let implicit = ComputerExecutionRequest::pixel(
        ComputerAction::Click {
            at: windows[1].bounds.clone(),
        },
        None,
    )
    .background_only();
    let shortcut = ComputerExecutionRequest::pixel(
        ComputerAction::Hotkey {
            keys: vec!["meta".into(), "tab".into()],
            target: None,
        },
        Some(windows[1].id.clone()),
    )
    .background_only();
    for request in [
        pointer().background_preferred(),
        pointer().takeover_only(),
        implicit,
        shortcut,
    ] {
        let guard = guard();
        let lease = bind(&guard, &request, &windows);
        guard
            .monitor
            .hardware_for_test(InputEventKind::Keyboard, USER);
        assert!(matches!(
            guard.preflight(&lease, &windows, None, false, request.allows_background()),
            Err(BrokerError::UserTakeover | BrokerError::TargetForegroundChanged { .. })
        ));
    }
}

#[test]
fn ambiguous_or_changed_windows_do_not_retain_isolation() {
    let original = surfaces();
    let guard = guard();
    #[cfg(target_os = "macos")]
    let request = application();
    #[cfg(windows)]
    let request = invoke();
    let mut lease = bind(&guard, &request, &original);
    guard
        .monitor
        .hardware_for_test(InputEventKind::Keyboard, USER);
    guard
        .preflight(&lease, &original, None, false, true)
        .unwrap();
    let changes: &[fn(&mut Vec<Window>)] = &[
        |w| w[0].id = WindowId::new("other"),
        |w| w[0].process_id = None,
        |w| w[0].process_id = Some(TARGET),
        |w| w[1].id = WindowId::new("replacement"),
        |w| w[1].process_id = None,
        |w| w[1].active = true,
        |w| w[1].bounds.point.x += 10.0,
        |w| w.push(w[0].clone()),
        #[cfg(target_os = "macos")]
        |w| {
            let mut sibling = w[1].clone();
            sibling.id = WindowId::new("second");
            w.push(sibling);
        },
    ];
    for change in changes {
        let mut windows = original.clone();
        change(&mut windows);
        assert!(matches!(
            guard.preflight(&lease, &windows, None, false, true),
            Err(BrokerError::UserTakeover)
        ));
        assert!(matches!(
            guard.postflight(&mut lease, || Some(windows)),
            Err(BrokerError::OutcomeUnknown { code, .. }) if code == "USER_TAKEOVER"
        ));
    }
    assert!(guard
        .postflight(&mut lease, || None)
        .unwrap_err()
        .outcome_unknown());
}

#[test]
fn other_injection_unknown_activity_and_lost_permission_still_block() {
    let windows = surfaces();
    for source in [InputSource::OtherInjected, InputSource::Unknown] {
        let guard = guard();
        let lease = bind(&guard, &pointer(), &windows);
        guard
            .monitor
            .hardware_for_test(InputEventKind::MouseWheel, USER);
        guard
            .monitor
            .record_for_test(source, InputEventKind::Keyboard);
        assert!(matches!(
            guard.preflight(&lease, &windows, None, false, true),
            Err(BrokerError::ExternalInputConflict | BrokerError::UserActivityUnknown(_))
        ));
    }
    let guard = guard();
    let mut lease = bind(&guard, &pointer(), &windows);
    guard
        .monitor
        .hardware_for_test(InputEventKind::MouseButton, USER);
    guard.monitor.disconnect_for_test();
    assert!(matches!(
        guard.postflight(&mut lease, || Some(windows)),
        Err(BrokerError::OutcomeUnknown { code, .. }) if code == "USER_ACTIVITY_UNKNOWN"
    ));
}

#[test]
fn windows_requires_an_explicit_uia_or_control_target() {
    use crate::background_input::windows_shareable;

    let windows = surfaces();
    let focus = ComputerExecutionRequest::semantic(SemanticAction::Focus {
        element_id: ElementId::new("control"),
    })
    .background_only();
    let keys = ComputerExecutionRequest::pixel(
        ComputerAction::KeyPress {
            key: "a".into(),
            target: None,
        },
        Some(windows[1].id.clone()),
    )
    .background_only();
    let implicit = ComputerExecutionRequest::pixel(
        ComputerAction::Click {
            at: windows[1].bounds.clone(),
        },
        None,
    )
    .background_only();
    for request in [focus, keys, implicit, application()] {
        assert!(!windows_shareable(&request.intent));
        #[cfg(windows)]
        assert!(bind(&guard(), &request, &windows)
            .background_input
            .is_none());
    }
    for request in [pointer(), invoke()] {
        assert!(windows_shareable(&request.intent));
    }
}

#[cfg(windows)]
#[test]
fn foreground_event_without_keyboard_or_mouse_revokes_uia_sharing() {
    let windows = surfaces();
    let guard = guard();
    let mut lease = bind(&guard, &invoke(), &windows);
    guard
        .preflight(&lease, &windows, None, false, true)
        .unwrap();
    // The window list looks unchanged after switching away and back.
    guard.monitor.foreground_for_test(3);
    assert!(matches!(
        guard.preflight(&lease, &windows, None, false, true),
        Err(BrokerError::ForegroundConflict { .. })
    ));
    assert!(matches!(
        guard.postflight(&mut lease, || Some(windows)),
        Err(BrokerError::OutcomeUnknown { code, .. }) if code == "FOREGROUND_CONFLICT"
    ));
}

#[cfg(windows)]
#[test]
fn missing_foreground_observer_or_uncertain_pointer_denies_concurrent_uia() {
    let windows = surfaces();
    for (epoch, pid) in [(0, USER), (1, 0), (1, TARGET)] {
        let guard = guard();
        guard.monitor.foreground_for_test(epoch);
        let lease = bind(&guard, &invoke(), &windows);
        guard
            .monitor
            .hardware_for_test(InputEventKind::MouseMove, pid);
        assert!(matches!(
            guard.preflight(&lease, &windows, None, false, true),
            Err(BrokerError::UserTakeover)
        ));
    }
    let guard = guard();
    let lease = bind(&guard, &invoke(), &windows);
    guard
        .monitor
        .record_for_test(InputSource::OtherInjected, InputEventKind::MouseMove);
    assert!(matches!(
        guard.preflight(&lease, &windows, None, false, true),
        Err(BrokerError::ExternalInputConflict)
    ));
}

#[cfg(all(target_os = "macos", feature = "interactive-e2e"))]
#[test]
#[ignore = "requires two owned fixture windows and physical input"]
fn hardware_during_background_invoke() {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn CGPreflightListenEventAccess() -> bool;
    }
    assert!(
        unsafe { AXIsProcessTrusted() && CGPreflightListenEventAccess() },
        "existing Accessibility and Input Monitoring grants required"
    );
    run_background_invokes(12)
}

#[cfg(all(windows, feature = "interactive-e2e"))]
#[test]
#[ignore = "requires two owned Win32 fixture windows and physical keyboard and wheel input"]
fn windows_hardware_during_background_invoke() {
    run_background_invokes(32)
}

// Take deltas from the live broker, never from timings or simulated events.
#[cfg(feature = "interactive-e2e")]
fn run_background_invokes(count: usize) {
    use crate::{
        BrokerExecutionRequest, ComputerApprovalProfile, ComputerEvent, ComputerEventKind,
        ComputerEventSink, ComputerExecutionBroker, ComputerExecutionOutcome,
        InputActivitySnapshot,
    };
    use alice_computer_use_core::ComputerExecutionStrategy;
    use alice_computer_use_sidecar_client::{ComputerHostService, ComputerHostServiceConfig};
    use std::{
        env,
        path::PathBuf,
        sync::Mutex,
        time::{Duration, Instant},
    };

    struct Dispatch {
        monitor: Arc<InputActivityMonitor>,
        samples: Mutex<Vec<InputActivitySnapshot>>,
    }

    impl ComputerEventSink for Dispatch {
        fn emit(&self, event: ComputerEvent) {
            if matches!(
                event.event_type,
                ComputerEventKind::ActionStarted | ComputerEventKind::ActionCompleted
            ) {
                self.samples.lock().unwrap().push(self.monitor.snapshot());
            }
        }
    }

    let pid = |name| {
        env::var(name)
            .expect("use the platform's interactive fixture runner")
            .parse::<u32>()
            .unwrap()
    };
    let front = pid("ALICE_FIXTURE_FRONT");
    let back = pid("ALICE_FIXTURE_BACK");
    let token = env::var("ALICE_FIXTURE_BUTTON").unwrap();
    let sidecar = PathBuf::from(env::var_os("ALICE_FIXTURE_SIDECAR").unwrap());
    assert!(front != back && front > 0 && back > 0 && !token.is_empty());
    #[cfg(windows)]
    assert_eq!(token, "Alice Invoke");
    let broker = ComputerExecutionBroker::new(ComputerHostService::new(
        ComputerHostServiceConfig::new(sidecar, Duration::from_secs(5)),
    ));
    assert!(broker.input_activity_monitor_available());
    let witness = Arc::new(Dispatch {
        monitor: Arc::clone(&broker.interaction.monitor),
        samples: Mutex::new(Vec::new()),
    });
    broker.install_event_sink(witness.clone());
    let session = broker.open_session(session().owner).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let target = loop {
        let windows = broker.window_list(&session).unwrap();
        let source_active = windows
            .iter()
            .any(|w| w.active && w.process_id == Some(front));
        let mut owned = windows.iter().filter(|w| w.process_id == Some(back));
        if let Some(window) = owned.next() {
            assert!(
                !window.active && owned.next().is_none(),
                "ambiguous or active target"
            );
            if source_active {
                #[cfg(windows)]
                assert_eq!(window.title, "Alice Background 0");
                break window.id.clone();
            }
        }
        assert!(
            Instant::now() < deadline,
            "foreground fixture was not selected"
        );
        std::thread::sleep(Duration::from_millis(100));
    };

    #[cfg(windows)]
    let baseline = witness.monitor.snapshot();
    let mut keys = 0;
    let mut pointer = 0;
    for attempt in 0..count {
        #[cfg(windows)]
        let started = Instant::now();
        let tree = broker
            .semantic_observe(&session, &target, Default::default())
            .unwrap();
        let mut buttons = tree.elements.iter().filter(|e| {
            // UIA's localized role can differ by Windows display language.
            #[cfg(windows)]
            let button = e.control_type == "button" && e.capabilities.invokable;
            #[cfg(target_os = "macos")]
            let button = e.role == "AXButton";
            button && e.name.as_deref() == Some(token.as_str()) && e.enabled
        });
        let element_id = buttons.next().expect("fixture button missing").id.clone();
        assert!(buttons.next().is_none());
        let mut execution =
            ComputerExecutionRequest::semantic(SemanticAction::Invoke { element_id })
                .background_only();
        execution.strategy = ComputerExecutionStrategy::SemanticOnly;
        let lease = broker.acquire_desktop_lease(&session).unwrap();
        let context = broker
            .prepare_execution_batch(&session, &lease, Some(target.clone()), false, true)
            .unwrap();
        assert!(context
            .windows
            .iter()
            .any(|w| w.active && w.process_id == Some(front)));
        let outcome = broker
            .execute_with_profile_in_batch(
                BrokerExecutionRequest {
                    request_id: format!("fixture-{attempt}"),
                    session: session.clone(),
                    lease: lease.clone(),
                    execution,
                },
                ComputerApprovalProfile::Autonomous,
                &context,
            )
            .unwrap_or_else(|e| panic!("guard refused {}", e.code()));
        broker.release_desktop_lease(&lease).unwrap();
        assert!(
            outcome.final_outcome == ComputerExecutionOutcome::Performed && !outcome.fallback_used
        );
        #[cfg(windows)]
        {
            assert!(outcome.verification.verified);
            assert_eq!(outcome.attempts.len(), 1);
            assert_eq!(
                outcome.attempts[0].method,
                alice_computer_use_core::ComputerExecutionMethod::SemanticInvoke
            );
            let windows = broker.window_list(&session).unwrap();
            assert!(windows
                .iter()
                .any(|w| w.active && w.process_id == Some(front)));
            let delivered = windows.iter().find(|w| w.id == target).unwrap();
            assert!(!delivered.active && delivered.process_id == Some(back));
            // The fixture increments the title only from BN_CLICKED.
            assert_eq!(delivered.title, format!("Alice Background {}", attempt + 1));
        }
        let mut samples = witness.samples.lock().unwrap();
        assert_eq!(samples.len(), 2);
        let before = samples[0];
        let after = samples[1];
        samples.clear();
        drop(samples);
        assert!(
            before.monitor_available
                && after.monitor_available
                && after.unknown_sequence == before.unknown_sequence
        );
        if after.hardware_sequence != before.hardware_sequence {
            assert!(
                after.hardware_only_to(&before, front),
                "unverified input recipient"
            );
            keys += after.hardware_keyboard_sequence - before.hardware_keyboard_sequence;
            pointer += after.hardware_mouse_wheel_sequence - before.hardware_mouse_wheel_sequence;
            #[cfg(target_os = "macos")]
            {
                pointer +=
                    after.hardware_mouse_button_sequence - before.hardware_mouse_button_sequence;
            }
        }
        println!("progress {keys} {pointer}");
        #[cfg(windows)]
        if attempt + 1 < count {
            // Give the operator time to use both devices. Idle gaps do not
            // count toward proof of activity during ActionStarted..Completed.
            std::thread::sleep(Duration::from_millis(300).saturating_sub(started.elapsed()));
        }
    }
    assert!(
        keys > 0 && pointer > 0,
        "no concurrent proof for both keyboard and mouse"
    );
    #[cfg(windows)]
    {
        let end = witness.monitor.snapshot();
        assert!(baseline.monitor_available && end.monitor_available);
        assert_eq!(end.unknown_sequence, baseline.unknown_sequence);
        assert_eq!(
            end.alice_injected_sequence,
            baseline.alice_injected_sequence
        );
        assert!(!end.foreground_changed_since(&baseline));
        assert!(end.hardware_only_to(&baseline, front));
        println!("Broker observed {keys} keyboard and {pointer} wheel events during dispatch");
    }
    #[cfg(target_os = "macos")]
    println!("Broker observed {keys} keyboard and {pointer} button/wheel events during dispatch");
}
