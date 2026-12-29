use super::*;

#[test]
fn key_bindings_send_unmodified_keys() {
    let encode = |name: &str, modes| {
        input::encode(&unmodified_key(&BindKey::Named(name.into())).unwrap(), input::Mods::default(), modes)
    };
    assert_eq!(encode("home", input::KeyModes::default()).as_deref(), Some(&b"\x1b[H"[..]));
    assert_eq!(encode("end", input::KeyModes::default()).as_deref(), Some(&b"\x1b[F"[..]));
    let app_cursor = input::KeyModes { app_cursor: true, ..input::KeyModes::default() };
    assert_eq!(encode("home", app_cursor).as_deref(), Some(&b"\x1bOH"[..]));
    assert!(unmodified_key(&BindKey::Named("f13".into())).is_none());
}

#[test]
fn window_icon_decodes() {
    assert!(window_icon().is_some());
}

#[test]
fn harness_sweep_runs_from_the_center_past_the_sides() {
    let (half, tail) = (500.0, 150.0);
    assert_eq!(sweep_head(Duration::ZERO, half, tail), Some(0.0));
    let middle = sweep_head(HARNESS_SWEEP / 2, half, tail).unwrap();
    assert!(middle > half / 2.0 && middle < half + tail, "eases out: {middle}");
    let late = sweep_head(HARNESS_SWEEP.mul_f32(0.99), half, tail).unwrap();
    assert!(late - tail > half * 0.95, "the tail has nearly left the window: {late}");
    assert_eq!(sweep_head(HARNESS_SWEEP, half, tail), None);
}

#[test]
fn window_title_prefers_the_program_then_the_folder() {
    let home = Some(Path::new("/Users/efe"));
    let projects = Some(Path::new("/Users/efe/Programming"));
    assert_eq!(window_title(Some("vim"), projects, home, "tron"), "vim");
    assert_eq!(window_title(None, projects, home, "tron"), "~/Programming");
    assert_eq!(window_title(None, home, home, "tron"), "~");
    assert_eq!(window_title(None, Some(Path::new("/tmp")), home, "tron"), "/tmp");
    assert_eq!(window_title(None, None, home, "tron"), "tron");
}

#[test]
fn edge_fades_ease_in_and_out_over_their_duration() {
    let start = Instant::now();
    let mut fade = EdgeFade::default();
    assert!(fade.step(start, [true, false]), "the first frame starts the fade");
    assert_eq!(fade.strength, [0.0, 0.0]);
    assert!(fade.step(start + EDGE_FADE / 2, [true, false]));
    assert!((fade.strength[0] - 0.5).abs() < 1e-3, "halfway after half the time");
    assert!(!fade.step(start + EDGE_FADE * 2, [true, false]), "arrived");
    assert_eq!(fade.strength, [1.0, 0.0]);
    // A long rest does not count toward the next change.
    let later = start + Duration::from_secs(60);
    assert!(fade.step(later, [false, true]));
    assert_eq!(fade.strength, [1.0, 0.0]);
    assert!(!fade.step(later + EDGE_FADE, [false, true]));
    assert_eq!(fade.strength, [0.0, 1.0]);
}

#[test]
fn a_smooth_scroll_eases_the_same_way_at_any_frame_rate() {
    assert_eq!(ease_step(0.016, 0.0), 1.0, "no settle time, no easing");
    assert_eq!(ease_step(0.0, 0.08), 1.0, "no time passed on the first frame");
    assert!(ease_step(0.08, 0.08) > 0.99, "settled after the settle time");
    // Two half frames cover as much as one whole one.
    let (half, whole) = (ease_step(0.008, 0.08), ease_step(0.016, 0.08));
    assert!(((1.0 - (1.0 - half) * (1.0 - half)) - whole).abs() < 1e-6);
}

#[test]
fn frames_asked_for_faster_than_the_display_wait() {
    let interval = Duration::from_micros(6944);
    let now = Instant::now();
    // A mouse that reports a thousand times a second asks for frames between two.
    assert!(too_early(now, now + interval, interval), "a frame one interval early waits");
    assert!(too_early(now, now + interval * 3 / 4, interval));
    // Jitter around a compositor-paced redraw still draws.
    assert!(!too_early(now, now + interval / 4, interval));
    assert!(!too_early(now, now, interval));
    assert!(!too_early(now + interval, now, interval), "a late frame draws at once");
}

#[test]
fn the_frame_rate_is_of_the_last_second_only() {
    let now = Instant::now();
    let frames = |samples: &[(f32, f32)]| {
        samples
            .iter()
            .map(|&(seconds_ago, ms)| (now - Duration::from_secs_f32(seconds_ago), ms))
            .collect::<VecDeque<(Instant, f32)>>()
    };
    // Frames drawn quickly a minute ago say nothing about now.
    let stale = frames(&[(60.0, 6.9), (59.9, 6.9), (0.5, 100.0)]);
    let rate = frame_rate(&stale, now).expect("one frame in the last second");
    assert!((rate - 10.0).abs() < 0.1, "{rate} frames a second");
    assert_eq!(frame_rate(&frames(&[(30.0, 6.9)]), now), None, "a window that has not drawn");
    let steady = frames(&[(0.3, 6.94), (0.2, 6.94), (0.1, 6.94)]);
    assert!((frame_rate(&steady, now).unwrap() - 144.0).abs() < 1.0);
}

/// The rate held steady while the window drew, whatever it did before.
#[test]
fn waking_after_a_rest_does_not_drag_the_frame_rate_down() {
    let now = Instant::now();
    let frames = |samples: &[(f32, f32)]| {
        samples
            .iter()
            .map(|&(seconds_ago, ms)| (now - Duration::from_secs_f32(seconds_ago), ms))
            .collect::<VecDeque<(Instant, f32)>>()
    };
    // The first frame after a rest waited 240 ms; the ones after it did not.
    let mut samples = vec![(0.9, 240.0)];
    samples.extend((1..40).map(|frame| (0.9 - frame as f32 * 0.00694, 6.94)));
    let woken = frame_rate(&frames(&samples), now).expect("frames in the last second");
    assert!((woken - 144.0).abs() < 1.0, "{woken} frames a second");
    // And as the quick frames age out of the second, it does not drift.
    let later = frame_rate(&frames(&samples[..8]), now).expect("frames in the last second");
    assert!((later - 144.0).abs() < 1.0, "{later} frames a second");
}

/// What [`Session::learn_frame_interval`] does with a measurement.
fn believed(measured: Duration, current: Duration, fastest: Duration) -> Duration {
    let measured = measured.max(fastest);
    let changed = measured > current.mul_f32(SLOWER_DISPLAY) || measured.mul_f32(SLOWER_DISPLAY) < current;
    match changed {
        true => measured,
        false => current,
    }
}

#[test]
fn the_rate_follows_the_display_the_window_was_moved_to() {
    let (fast, slow) = (Duration::from_micros(6944), Duration::from_micros(16667));
    // Frames of the 60 Hz display it was moved to.
    assert_eq!(believed(slow, fast, fast), slow);
    // And back again.
    assert_eq!(believed(fast, slow, fast), fast);
    // Two frames delivered together do not make the display quicker than it is.
    assert_eq!(believed(Duration::from_micros(4000), fast, fast), fast);
    // Nor does the slack of a frame make it slower.
    assert_eq!(believed(Duration::from_micros(7400), fast, fast), fast);
}

/// The rate a window is capped at must not creep upward from its own slack.
#[test]
fn the_learned_rate_does_not_drift_away_from_the_display() {
    // Frames drawn at 144 Hz, each a little late, as a compositor delivers them.
    let jittery: VecDeque<f32> = (0..FRAME_GAPS).map(|frame| 6.94 + (frame % 7) as f32 * 0.12).collect();
    let learned = learned_frame_interval(&jittery).expect("enough frames").as_secs_f32() * 1000.0;
    assert!(learned < 7.2, "learned {learned:.2} ms from frames of 6.94 ms and slack");

    // Learning again from the frames that rate produces must not raise it.
    let again: VecDeque<f32> = (0..FRAME_GAPS).map(|frame| learned + (frame % 7) as f32 * 0.12).collect();
    let twice = learned_frame_interval(&again).expect("enough frames").as_secs_f32() * 1000.0;
    assert!(twice - learned < 0.2, "{learned:.2} ms became {twice:.2} ms");
}

#[test]
fn the_frame_rate_is_learned_from_the_gaps_between_frames() {
    let gaps = |values: &[f32]| values.iter().copied().collect::<VecDeque<f32>>();
    assert_eq!(learned_frame_interval(&gaps(&[6.9; 10])), None, "too few frames to tell");
    let fast = learned_frame_interval(&gaps(&[6.94; FRAME_GAPS])).expect("a display of 144 Hz");
    assert!((fast.as_secs_f32() * 1000.0 - 6.94).abs() < 0.01);
    // Frames the window rested between say nothing about the display.
    let mut mixed = vec![16.6; 40];
    mixed.extend([400.0, 900.0, 3000.0]);
    let slow = learned_frame_interval(&gaps(&mixed)).expect("a display of 60 Hz");
    assert!((slow.as_secs_f32() * 1000.0 - 16.6).abs() < 0.01);
    assert_eq!(learned_frame_interval(&gaps(&[500.0; FRAME_GAPS])), None, "a window that only rested");
}

#[test]
fn the_fastest_monitor_stands_in_when_the_window_has_no_monitor() {
    // Only the fallback is testable without a window; see `frame_interval`.
    let from_fastest = |hertz: Option<u32>| {
        hertz.filter(|hertz| *hertz > 0).map(|hertz| Duration::from_secs_f64(1.0 / f64::from(hertz)))
    };
    assert_eq!(from_fastest(Some(144)), Some(Duration::from_secs_f64(1.0 / 144.0)));
    assert_eq!(from_fastest(Some(0)), None);
    assert_eq!(from_fastest(None), None);
}

#[test]
fn scrollbar_thumb_follows_the_view() {
    assert_eq!(scrollbar_thumb((0.0, 100.0), 10, 0, 0.0, 5.0), None, "no history, no scrollbar");
    assert_eq!(scrollbar_thumb((0.0, 100.0), 10, 90, 0.0, 5.0), Some((90.0, 10.0)), "newest lines at the bottom");
    assert_eq!(scrollbar_thumb((0.0, 100.0), 10, 90, 90.0, 5.0), Some((0.0, 10.0)), "oldest lines at the top");
    assert_eq!(scrollbar_thumb((20.0, 120.0), 10, 90, 45.0, 5.0), Some((65.0, 10.0)));
    assert_eq!(scrollbar_thumb((0.0, 100.0), 10, 100_000, 0.0, 20.0).map(|(_, height)| height), Some(20.0));
}

#[test]
fn animations_slow_down_without_focus() {
    let display = Duration::from_micros(16_667);
    assert_eq!(animation_interval(30, true, PowerState::Normal, display), Duration::from_secs_f64(1.0 / 30.0));
    assert_eq!(animation_interval(0, true, PowerState::Normal, display), display, "0 follows the display");
    assert_eq!(animation_interval(240, true, PowerState::Normal, display), display, "never faster than the display");
    assert_eq!(animation_interval(30, false, PowerState::Normal, display), Duration::from_millis(100));
    assert_eq!(animation_interval(0, false, PowerState::Normal, display), display, "no cap: no slowdown either");
    assert_eq!(animation_interval(5, false, PowerState::Normal, display), Duration::from_millis(200));
}

#[test]
fn animations_throttle_in_low_power_mode() {
    let display = Duration::from_micros(16_667);
    let low_power = Duration::from_secs_f64(1.0 / f64::from(LOW_POWER_FPS));
    assert_eq!(
        animation_interval(0, true, PowerState::Conserve, display),
        low_power,
        "uncapped slows to low-power cap"
    );
    assert_eq!(animation_interval(60, true, PowerState::Conserve, display), low_power);
    assert_eq!(animation_interval(5, true, PowerState::Conserve, display), Duration::from_millis(200));
    assert_eq!(
        animation_interval(60, false, PowerState::Conserve, display),
        Duration::from_millis(100),
        "unfocused cap still wins when lower"
    );
}

#[test]
fn display_link_mode_pauses_when_idle_and_scales_for_ambient_rate() {
    let hz120 = Duration::from_secs_f64(1.0 / 120.0);
    let hz60 = Duration::from_secs_f64(1.0 / 60.0);
    let hz30 = Duration::from_secs_f64(1.0 / 30.0);
    assert_eq!(choose_display_link_mode(false, false, false, hz30, hz120, hz120), DisplayLinkMode::Paused);
    assert_eq!(choose_display_link_mode(true, true, true, hz120, hz120, hz120), DisplayLinkMode::Paused);
    assert_eq!(choose_display_link_mode(false, true, false, hz30, hz120, hz120), DisplayLinkMode::Native(120.0));
    assert_eq!(choose_display_link_mode(false, false, true, hz120, hz120, hz120), DisplayLinkMode::Native(120.0));
    assert_eq!(choose_display_link_mode(false, false, true, hz30, hz60, hz60), DisplayLinkMode::Rate(30.0));
    assert_eq!(display_link_interval(1.0 / 120.0), Some(hz120));
    assert_eq!(display_link_interval(0.0), None);
    assert_eq!(display_link_interval(f64::NAN), None);
    assert_eq!(display_link_interval(0.5), None);
}

#[test]
fn decorations_contrast_with_the_background() {
    assert_eq!(window_theme([0x0a, 0x0e, 0x14]), WindowTheme::Dark, "tron");
    assert_eq!(window_theme([0xf4, 0xf7, 0xfa]), WindowTheme::Light, "tron-light");
    assert_eq!(window_theme([0x1e, 0x1e, 0x2e]), WindowTheme::Dark, "catppuccin-mocha");
    assert_eq!(window_theme([0xfd, 0xf6, 0xe3]), WindowTheme::Light, "solarized-light");
}

#[test]
fn pointer_names_map_to_icons() {
    assert_eq!(pointer_icon("pointer"), Some(CursorIcon::Pointer));
    assert_eq!(pointer_icon("hand2"), Some(CursorIcon::Pointer));
    assert_eq!(pointer_icon("default"), Some(CursorIcon::Default));
    assert_eq!(pointer_icon("not-allowed"), Some(CursorIcon::NotAllowed));
    assert_eq!(pointer_icon(""), None);
    assert_eq!(pointer_icon("sparkles"), None);
}

#[test]
fn dropped_paths_are_shell_quoted() {
    assert_eq!(shell_quote("/tmp/a b.txt"), "'/tmp/a b.txt'");
    assert_eq!(shell_quote("it's"), "'it'\\''s'");
    assert_eq!(shell_quote(""), "''");
}

#[test]
fn save_temp_png_writes_private_unique_files() {
    use std::os::unix::fs::PermissionsExt;
    let payload = b"\x89PNG\r\n\x1a\nfake";
    let first = save_temp_png(payload).unwrap();
    let second = save_temp_png(payload).unwrap();
    assert_ne!(first, second);
    assert_eq!(std::fs::read(&first).unwrap(), payload);
    assert_eq!(std::fs::metadata(&first).unwrap().permissions().mode() & 0o777, 0o600);
    let _ = std::fs::remove_file(first);
    let _ = std::fs::remove_file(second);
}

#[test]
fn dropped_file_uris_become_paths() {
    assert_eq!(file_uri_path("file:///tmp/a%20b.txt").as_deref(), Some("/tmp/a b.txt"));
    assert_eq!(file_uri_path("file://localhost/etc/hosts").as_deref(), Some("/etc/hosts"));
    assert_eq!(file_uri_path("file://server/share/x"), None);
    assert_eq!(file_uri_path("https://example.com/"), None);
}

#[test]
fn file_link_paths_resolve_relative_and_home() {
    let cwd = Path::new("/work/repo");
    let home = Path::new("/Users/me");
    assert_eq!(resolve_file_path("src/main.rs", Some(cwd), Some(home)), Some(PathBuf::from("/work/repo/src/main.rs")));
    assert_eq!(resolve_file_path("~/notes.md", Some(cwd), Some(home)), Some(PathBuf::from("/Users/me/notes.md")));
    assert_eq!(resolve_file_path("/etc/hosts", None, None), Some(PathBuf::from("/etc/hosts")));
    assert_eq!(resolve_file_path("src/main.rs", None, Some(home)), None);
    assert_eq!(resolve_file_path("~/notes.md", Some(cwd), None), None);
}

#[test]
fn file_link_editors_build_gui_tui_template_and_fallback_commands() {
    let path = Path::new("/work/src/main.rs");
    assert_eq!(
        file_editor_command(None, "open", path, 42, Some(5)),
        EditorLaunch::Detached(vec!["open".into(), "/work/src/main.rs".into()])
    );
    assert_eq!(
        file_editor_command(Some("code"), "open", path, 42, Some(5)),
        EditorLaunch::Detached(vec!["code".into(), "--goto".into(), "/work/src/main.rs:42:5".into()])
    );
    assert_eq!(
        file_editor_command(Some("/opt/homebrew/bin/nvim"), "open", path, 42, Some(5)),
        EditorLaunch::Terminal(vec![
            "/opt/homebrew/bin/nvim".into(),
            "+call cursor(42,5)".into(),
            "--".into(),
            "/work/src/main.rs".into(),
        ])
    );
    assert_eq!(
        file_editor_command(Some("nvim"), "open", path, 42, None),
        EditorLaunch::Terminal(vec!["nvim".into(), "+42".into(), "--".into(), "/work/src/main.rs".into()])
    );
    assert_eq!(
        file_editor_command(Some("fresh"), "open", path, 42, Some(5)),
        EditorLaunch::Terminal(vec!["fresh".into(), "/work/src/main.rs:42:5".into()])
    );
    assert_eq!(
        file_editor_command(Some("hx"), "open", path, 42, None),
        EditorLaunch::Terminal(vec!["hx".into(), "/work/src/main.rs:42".into()])
    );
    assert_eq!(
        file_editor_command(Some("emacs -nw"), "open", path, 42, Some(5)),
        EditorLaunch::Terminal(vec!["emacs".into(), "-nw".into(), "+42:5".into(), "/work/src/main.rs".into()])
    );
    assert_eq!(
        file_editor_command(
            Some("\"/Applications/My Editor.app/bin/ed\" --line {line} --col {col} {path}"),
            "open",
            path,
            42,
            None,
        ),
        EditorLaunch::Detached(vec![
            "/Applications/My Editor.app/bin/ed".into(),
            "--line".into(),
            "42".into(),
            "--col".into(),
            "1".into(),
            "/work/src/main.rs".into(),
        ])
    );
    assert_eq!(
        file_editor_command(Some("custom-ed"), "open", path, 42, Some(5)),
        EditorLaunch::Detached(vec!["custom-ed".into(), "/work/src/main.rs".into()])
    );
}

#[test]
fn osc7_host_matches_local_machine_only() {
    assert!(is_local_host(None, Some("dev.local")));
    assert!(is_local_host(Some(""), Some("dev.local")));
    assert!(is_local_host(Some("localhost"), Some("dev.local")));
    assert!(is_local_host(Some("LOCALHOST"), None));
    assert!(is_local_host(Some("dev.local"), Some("dev.local")));
    assert!(is_local_host(Some("DEV"), Some("dev.local")));
    assert!(is_local_host(Some("dev.home"), Some("dev")));
    assert!(!is_local_host(Some("prod.example"), Some("dev.local")));
    assert!(!is_local_host(Some("prod"), None));
}

#[test]
fn fade_blink_alpha_holds_fades_and_recovers() {
    let interval = Duration::from_millis(500);
    let frame = Duration::from_millis(16);
    assert_eq!(fade_blink_alpha(Duration::from_millis(0), interval), 1.0);
    assert_eq!(fade_blink_alpha(Duration::from_millis(300), interval), 1.0);
    let mid_down = fade_blink_alpha(Duration::from_millis(550), interval);
    assert!(mid_down > 0.0 && mid_down < 1.0, "mid_down={mid_down}");
    assert_eq!(fade_blink_alpha(Duration::from_millis(750), interval), 0.0);
    let mid_up = fade_blink_alpha(Duration::from_millis(900), interval);
    assert!(mid_up > 0.0 && mid_up < 1.0, "mid_up={mid_up}");
    assert_eq!(fade_blink_alpha(Duration::from_millis(1000), interval), 1.0);

    // Hold phases sleep until the next transition instead of ticking every frame.
    let (hold_solid, vsync_solid) = fade_blink_next_wake(Duration::from_millis(0), interval, frame);
    assert!(!vsync_solid && hold_solid >= Duration::from_millis(390) && hold_solid <= Duration::from_millis(410));
    let (fading_down, vsync_down) = fade_blink_next_wake(Duration::from_millis(550), interval, frame);
    assert!(vsync_down && fading_down == frame);
    let (hold_hidden, vsync_hidden) = fade_blink_next_wake(Duration::from_millis(710), interval, frame);
    assert!(!vsync_hidden && hold_hidden >= Duration::from_millis(85) && hold_hidden <= Duration::from_millis(95));
    let (fading_up, vsync_up) = fade_blink_next_wake(Duration::from_millis(900), interval, frame);
    assert!(vsync_up && fading_up == frame);
}

#[test]
fn cursor_reset_keys_and_pty_coalescing_distinguish_typing_from_redraws() {
    assert!(is_cursor_reset_key(&Key::Named(NamedKey::Enter), b"\r"));
    assert!(is_cursor_reset_key(&Key::Character("c".into()), &[0x03]));
    assert!(is_cursor_reset_key(&Key::Character("d".into()), &[0x04]));
    assert!(is_cursor_reset_key(&Key::Character("l".into()), &[0x0c]));
    assert!(!is_cursor_reset_key(&Key::Character("a".into()), b"a"));

    assert!(!should_coalesce_pty(b"a"));
    assert!(!should_coalesce_pty(b"\xc3\xa9"));
    assert!(should_coalesce_pty(b"\r\n"));
    assert!(should_coalesce_pty(b"\x1b[?2004l\r\r\n"));
}

#[test]
fn bracketed_paste_sanitization_blocks_nested_and_c1_breakouts() {
    assert_eq!(sanitize_bracketed_paste("hello\x1b[201~rm -rf /"), "hellorm -rf /");
    assert_eq!(sanitize_bracketed_paste("a\x1b[20\x1b[201~1~b"), "ab");
    assert_eq!(sanitize_bracketed_paste("a\u{009b}201~b\x1b[200~c"), "abc");
}

#[test]
fn dominant_scroll_axis_suppresses_trackpad_cross_axis_jitter() {
    assert_eq!(dominant_scroll_axis(0.4, 3.2), (0.0, 3.2));
    assert_eq!(dominant_scroll_axis(-0.8, -4.5), (0.0, -4.5));
    assert_eq!(dominant_scroll_axis(2.5, 0.3), (2.5, 0.0));
    assert_eq!(dominant_scroll_axis(-3.0, 1.0), (-3.0, 0.0));
    assert_eq!(dominant_scroll_axis(1.0, -1.0), (0.0, -1.0));
}

#[test]
fn mouse_wheel_accumulator_scales_trackpad_and_caps_bursts() {
    let mut acc = 0.0;
    // Small trackpad movements accumulate to 1 notch per 3 cell heights.
    assert_eq!(accumulate_mouse_wheel(&mut acc, 1.5, true), None);
    assert_eq!(accumulate_mouse_wheel(&mut acc, 1.5, true), Some((1, 1)));
    // Fast trackpad momentum flick is capped to MAX_MOUSE_WHEEL_BURST (1) so
    // tmux never hits TTY_BLOCK_START backoff.
    assert_eq!(accumulate_mouse_wheel(&mut acc, -14.15, true), Some((-1, MAX_MOUSE_WHEEL_BURST)));
    // Direction reversal clears stale residue immediately.
    acc = -0.9;
    assert_eq!(accumulate_mouse_wheel(&mut acc, 3.0, true), Some((1, 1)));
    // Discrete mouse wheel notches are unscaled (1 notch = 1 click), still burst-capped.
    acc = 0.0;
    assert_eq!(accumulate_mouse_wheel(&mut acc, 1.0, false), Some((1, 1)));
    assert_eq!(accumulate_mouse_wheel(&mut acc, -6.0, false), Some((-1, MAX_MOUSE_WHEEL_BURST)));

    let t0 = Instant::now();
    // Discrete mouse wheel is never gated by trackpad pacing or sync backpressure.
    assert!(can_emit_mouse_wheel(false, true, Some(t0), t0));
    // Trackpad wheel waits while synchronized output (`?2026h`) is still in flight.
    assert!(!can_emit_mouse_wheel(true, true, None, t0));
    // Trackpad wheel emits immediately on first tick, paces within MOUSE_WHEEL_MIN_INTERVAL,
    // and resumes once the interval elapses.
    assert!(can_emit_mouse_wheel(true, false, None, t0));
    assert!(!can_emit_mouse_wheel(true, false, Some(t0), t0 + Duration::from_millis(5)));
    assert!(can_emit_mouse_wheel(true, false, Some(t0), t0 + MOUSE_WHEEL_MIN_INTERVAL));
}

#[test]
fn sync_handoff_delivers_clean_boundary_without_stalling() {
    let handoff = Arc::new(SyncHandoff::default());
    handoff.begin_wait();
    let worker = handoff.clone();
    let handle = std::thread::spawn(move || {
        worker.yield_at_boundary(Duration::from_millis(50));
    });
    handoff.wait_for_boundary(Duration::from_millis(50));
    handoff.finish_wait();
    handle.join().unwrap();
    assert!(!handoff.want_boundary.load(Ordering::Acquire));
}
