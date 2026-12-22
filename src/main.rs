// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod app;
mod commands;
mod model;
mod thumbs;


fn main() -> Result<(), slint::PlatformError> {
    // Optional start folder: `finder-rs C:\some\folder` (also how Windows
    // opens folders when this is the default file explorer).
    let arg = std::env::args().nth(1).map(|a| a.trim().trim_matches('"').to_string());
    finder_rs::core::explorer_catch::log(&format!("start {arg:?}"));
    // Started at sign-in for the "open X Finder" key: wait hidden.
    let hidden = arg.as_deref() == Some("--hidden");
    if hidden && app::instance::is_running() {
        return Ok(());
    }
    let arg = arg.filter(|_| !hidden);
    // Left in start-up by an earlier version's helper: nothing to open.
    if arg.as_deref() == Some("--background") {
        finder_rs::core::default_explorer::remove_background();
        return Ok(());
    }
    // Virtual folders (Control Panel, Recycle Bin, "shell:…") stay with Explorer.
    if let Some(a) = &arg
        && (a.starts_with("::") || a.to_lowercase().starts_with("shell:"))
    {
        let _ = std::process::Command::new("explorer.exe").arg(a).spawn();
        return Ok(());
    }
    // An app's "Show in folder": for a moment this process poses as an
    // Explorer window on that folder, so Windows tells it which file to
    // select. No Explorer window opens (see app/shell_window.rs).
    #[cfg(windows)]
    let arg = match arg.as_deref().and_then(app::instance::shown_by_app) {
        Some(dir) => match app::shell_window::catch_selection(&dir, std::time::Duration::from_millis(600)) {
            Some(name) => Some(format!("/select,{}", dir.join(name).display())),
            None => arg,
        },
        None => arg,
    };
    // Already running and given a folder: it opens as a tab in that window.
    if let Some(a) = &arg
        && std::env::var_os("FINDER_SNAPSHOT").is_none()
        && app::instance::forward_to_running(a)
    {
        finder_rs::core::explorer_catch::log("forwarded");
        return Ok(());
    }
    // A folder, or a file (its folder opens with it selected).
    let (start, select) = app::instance::start_from_arg(arg.as_deref());

    // Software rendering keeps idle RAM in the tens of MB (plan §1).
    // SLINT_BACKEND still wins if set.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        let selector = slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into());
        // Hidden start: created off-screen, then hidden (see start_hidden).
        let selector = if hidden {
            selector.with_winit_window_attributes_hook(|a| {
                a.with_position(slint::winit_030::winit::dpi::PhysicalPosition::new(-32000, -32000)).with_active(false)
            })
        } else {
            selector
        };
        selector.select()?;
    }

    // Native Windows menus ("More Options…") follow the system dark mode.
    finder_rs::core::shellx::enable_dark_menus();

    let ui = MainWindow::new()?;
    if !hidden {
        app::restore_window(&ui);
    }
    app::install(&ui, start, select);
    if hidden {
        app::start_hidden(&ui);
    }

    // Files dragged in from Explorer or other apps.
    {
        use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
        ui.window().on_winit_window_event(|window, event| {
            match event {
                WindowEvent::DroppedFile(path) => app::external_drop(path.clone()),
                // Windows switched light/dark: "System" appearance follows it.
                WindowEvent::ThemeChanged(_) => app::apply_appearance(),
                // Stop Quick Look playback while the event loop still runs
                // (the Windows player can't shut down after it has ended).
                WindowEvent::CloseRequested => {
                    app::remember_window(window);
                    app::stop_playback();
                    // With an "open X Finder" key set, closing only hides.
                    if app::hide_to_background() {
                        return EventResult::PreventDefault;
                    }
                }
                WindowEvent::Destroyed => app::stop_playback(),
                // Back from Show Desktop / minimised / another app: draw
                // the whole window again, not just what changed.
                WindowEvent::Focused(true) | WindowEvent::Occluded(false) => app::repaint_all(),
                WindowEvent::Resized(_) => {
                    app::repaint_all();
                    app::window_changed(window);
                }
                WindowEvent::Moved(_) => app::window_changed(window),
                WindowEvent::ScaleFactorChanged { .. } => {
                    slint::Timer::single_shot(std::time::Duration::from_millis(1), app::scale_changed);
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }
    // Once the window exists: light/dark for the app, title bar and menus.
    app::apply_appearance();
    slint::Timer::single_shot(std::time::Duration::from_millis(1), app::apply_appearance);
    // The real display scaling is only known once the window exists.
    slint::Timer::single_shot(std::time::Duration::from_millis(1), app::scale_changed);

    // Taskbar / Alt+Tab icon from the exe's icon resource (all sizes).
    #[cfg(windows)]
    {
        let weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(1), move || {
            use slint::winit_030::WinitWindowAccessor;
            use slint::winit_030::winit::platform::windows::{IconExtWindows, WindowExtWindows};
            use slint::winit_030::winit::window::Icon;
            if let Some(ui) = weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    if let Ok(icon) = Icon::from_resource(1, None) {
                        w.set_taskbar_icon(Some(icon));
                    }
                });
            }
        });
    }

    // Accept folders from later launches once the native window exists.
    {
        let weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(1), move || {
            if let Some(ui) = weak.upgrade() {
                app::instance::listen(&ui);
            }
        });
    }

    app::selftest::start(&ui);

    let result = ui.run();
    app::shutdown();
    result
}
