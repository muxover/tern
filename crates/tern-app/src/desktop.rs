// The tray icon, notifications, and what closing the window means.
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::AppState;

const TRAY: &str = "tern";
static TRAY_SHOWN: AtomicBool = AtomicBool::new(false);
static QUITTING: AtomicBool = AtomicBool::new(false);

pub fn build_tray(app: &AppHandle) -> tauri::Result<()> {
	let open = MenuItem::with_id(app, "open", "Open Tern", true, None::<&str>)?;
	let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
	let mut tray = TrayIconBuilder::with_id(TRAY)
		.tooltip("Tern")
		.menu(&Menu::with_items(app, &[&open, &quit])?)
		.show_menu_on_left_click(false)
		.on_menu_event(|app, event| match event.id().as_ref() {
			"open" => show(app),
			"quit" => quit_soon(app),
			_ => {}
		})
		.on_tray_icon_event(|tray, event| {
			if let TrayIconEvent::Click {
				button: MouseButton::Left,
				button_state: MouseButtonState::Up,
				..
			} = event
			{
				show(tray.app_handle());
			}
		});
	if let Some(icon) = app.default_window_icon() {
		tray = tray.icon(icon.clone());
	}
	tray.build(app)?.set_visible(false)
}

// The icon is there only while something is transferring.
pub fn set_busy(app: &AppHandle, busy: bool, tooltip: &str) {
	let Some(tray) = app.tray_by_id(TRAY) else { return };
	let mut result = Ok(());
	if busy {
		result = tray.set_tooltip(Some(tooltip));
	}
	if TRAY_SHOWN.swap(busy, Ordering::SeqCst) != busy {
		result = result.and(tray.set_visible(busy));
	}
	if let Err(e) = result {
		eprintln!("Tern: could not update the tray icon: {e}");
	}
}

pub fn show(app: &AppHandle) {
	if let Some(window) = app.get_webview_window("main") {
		let shown = window
			.show()
			.and_then(|()| window.unminimize())
			.and_then(|()| window.set_focus());
		if let Err(e) = shown {
			eprintln!("Tern: could not show the window: {e}");
		}
	}
}

pub fn hidden(app: &AppHandle) -> bool {
	app.get_webview_window("main")
		.is_some_and(|w| !w.is_visible().unwrap_or(true))
}

pub fn in_front(app: &AppHandle) -> bool {
	app.get_webview_window("main")
		.is_some_and(|w| w.is_focused().unwrap_or(false))
}

pub fn notify(app: &AppHandle, title: &str, body: &str) {
	if !app.state::<AppState>().settings().notify {
		return;
	}
	if let Err(e) = app.notification().builder().title(title).body(body).show() {
		eprintln!("Tern: could not show a notification: {e}");
	}
}

pub fn close(app: &AppHandle) {
	let state = app.state::<AppState>();
	if state.transfers.active() > 0
		&& state.settings().keep_in_tray
		&& let Some(window) = app.get_webview_window("main")
		&& window.hide().is_ok()
	{
		// A video must not go on playing in a window nobody can see.
		if let Err(e) = window.emit("hidden", ()) {
			eprintln!("Tern: could not tell the window it was hidden: {e}");
		}
		notify(
			app,
			"Still transferring",
			"Tern closes by itself when the transfers finish.",
		);
		return;
	}
	quit_soon(app);
}

// With the window closed there is nothing left to stay for once the last transfer ends.
pub fn settled(app: &AppHandle) {
	if hidden(app) && app.state::<AppState>().transfers.active() == 0 {
		quit_soon(app);
	}
}

pub fn quit_soon(app: &AppHandle) {
	if QUITTING.swap(true, Ordering::SeqCst) {
		return;
	}
	let app = app.clone();
	tauri::async_runtime::spawn(async move {
		app.state::<AppState>().transfers.shut_down(&app).await;
		// Lets a notification that was just sent reach Windows.
		tokio::time::sleep(Duration::from_millis(300)).await;
		app.exit(0);
	});
}
