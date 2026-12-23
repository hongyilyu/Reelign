mod library;
mod theme;

use std::process::ExitCode;

use gpui::{
    App, AppContext, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, actions, px,
    size,
};
use library::Library;
use reelign_app::Backend;

actions!(reelign, [Quit, Tab, BackTab, OpenSettings]);

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    if let Some(status) = reelign_app::worker_mode()? {
        return Ok(status);
    }

    let backend = Backend::start()?;
    gpui_platform::application().run(move |cx: &mut App| {
        let (quit, settings) = if cfg!(target_os = "macos") {
            ("cmd-q", "cmd-,")
        } else {
            ("ctrl-q", "ctrl-,")
        };
        cx.bind_keys([
            KeyBinding::new(quit, Quit, None),
            KeyBinding::new(settings, OpenSettings, None),
            KeyBinding::new("tab", Tab, None),
            KeyBinding::new("shift-tab", BackTab, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        theme::load_fonts(cx);
        let bounds = Bounds::centered(None, size(px(1120.), px(740.)), cx);
        let options = WindowOptions {
            app_id: Some("reelign".into()),
            titlebar: Some(TitlebarOptions {
                title: Some("Reelign".into()),
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(480.), px(350.))),
            ..Default::default()
        };
        cx.spawn(async move |cx| {
            let opened = cx
                .open_window(options, move |window, cx| {
                    cx.new(|cx| Library::new(backend, window, cx))
                })
                .await;
            match opened {
                Ok(_) => cx.update(|cx| cx.activate(true)),
                Err(err) => {
                    eprintln!("Unable to open Reelign: {err}");
                    cx.update(|cx| cx.quit());
                }
            }
        })
        .detach();
    });
    Ok(ExitCode::SUCCESS)
}
