// No console window in any build; problems are reported in the window itself.
#![windows_subsystem = "windows"]

mod accent;
mod desktop;
mod errors;
mod preview;
#[cfg(debug_assertions)]
mod selftest;
mod session;
mod settings;
mod store;
mod transfers;
mod update;

use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tern_core::{CheckStep, Entry, Thumbs, TrashItem};

use session::Session;
use settings::Settings;
use transfers::{Clash, Job, Transfers};

// Enough for a few very large folders; past this the oldest listing's pictures are asked for again.
const MAX_THUMBS: usize = 20_000;

pub struct AppState {
	session: Session,
	transfers: Transfers,
	settings: Mutex<Settings>,
	thumbs: Mutex<HashMap<u64, Thumbs>>,
}

impl AppState {
	pub fn settings(&self) -> Settings {
		self.settings.lock().unwrap_or_else(PoisonError::into_inner).clone()
	}

	fn keep_thumbs(&self, entries: &[Entry]) {
		let mut thumbs = self.thumbs.lock().unwrap_or_else(PoisonError::into_inner);
		if thumbs.len() > MAX_THUMBS {
			thumbs.clear();
		}
		thumbs.extend(entries.iter().filter_map(|e| Some((e.fs_id, e.thumbs.clone()?))));
	}
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
	signed_in: bool,
	// Offline at start with a saved session: not signed out, just waiting for the connection.
	offline: bool,
	used: Option<u64>,
	total: Option<u64>,
	error: Option<String>,
}

#[tauri::command]
async fn status(state: State<'_, AppState>) -> Result<Status, String> {
	let Some(client) = state.session.client_or_restore().await else {
		return Ok(Status {
			signed_in: false,
			offline: state.session.unreachable(),
			used: None,
			total: None,
			error: state.session.last_error().await,
		});
	};
	let quota = match client.quota().await {
		Err(e) if session::is_session_error(&e) => match state.session.recover(&client, &e).await {
			Some(fresh) => fresh.quota().await,
			None => Err(e),
		},
		other => other,
	};
	match quota {
		Ok(q) => Ok(Status {
			signed_in: true,
			offline: false,
			used: Some(q.used),
			total: Some(q.total),
			error: None,
		}),
		Err(e) => {
			let signed_in = state.session.client().await.is_some();
			Ok(Status {
				signed_in,
				offline: false,
				used: None,
				total: None,
				error: Some(errors::plain(&e)),
			})
		}
	}
}

#[tauri::command]
async fn sign_in(app: AppHandle) -> Result<(), String> {
	session::open_sign_in(&app).map_err(|e| e.to_string())
}

#[tauri::command]
async fn sign_out(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	state.transfers.cancel_all(&app).await;
	state.thumbs.lock().unwrap_or_else(PoisonError::into_inner).clear();
	state.session.sign_out(&app).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn list(dir: String, state: State<'_, AppState>) -> Result<Vec<Entry>, String> {
	let mut entries = state
		.session
		.call(|c| {
			let dir = dir.clone();
			async move { c.list(&dir).await }
		})
		.await?;
	state.keep_thumbs(&entries);
	entries.sort_by(|a, b| {
		b.is_dir
			.cmp(&a.is_dir)
			.then_with(|| natural_key(&a.name).cmp(&natural_key(&b.name)))
	});
	Ok(entries)
}

#[tauri::command]
async fn create_folder(path: String, state: State<'_, AppState>) -> Result<Entry, String> {
	state
		.session
		.call(|c| {
			let path = path.clone();
			async move { c.create_folder(&path).await }
		})
		.await
}

#[tauri::command]
async fn delete(paths: Vec<String>, state: State<'_, AppState>) -> Result<(), String> {
	state
		.session
		.call(|c| {
			let paths = paths.clone();
			async move { c.delete(&paths).await }
		})
		.await
}

#[tauri::command]
async fn rename(path: String, new_name: String, state: State<'_, AppState>) -> Result<(), String> {
	state
		.session
		.call(|c| {
			let path = path.clone();
			let new_name = new_name.clone();
			async move { c.rename(&path, &new_name).await }
		})
		.await
}

#[tauri::command]
async fn move_items(paths: Vec<String>, dest: String, state: State<'_, AppState>) -> Result<(), String> {
	state
		.session
		.call(|c| {
			let paths = paths.clone();
			let dest = dest.clone();
			async move { c.move_to(&paths, &dest).await }
		})
		.await
}

#[tauri::command]
async fn copy_items(paths: Vec<String>, dest: String, state: State<'_, AppState>) -> Result<(), String> {
	state
		.session
		.call(|c| {
			let paths = paths.clone();
			let dest = dest.clone();
			async move { c.copy_to(&paths, &dest).await }
		})
		.await
}

#[tauri::command]
async fn search(key: String, state: State<'_, AppState>) -> Result<Vec<Entry>, String> {
	let mut found = state
		.session
		.call(|c| {
			let key = key.clone();
			async move { c.search(&key, 500).await }
		})
		.await?;
	state.keep_thumbs(&found);
	found.sort_by(|a, b| {
		b.is_dir
			.cmp(&a.is_dir)
			.then_with(|| natural_key(&a.name).cmp(&natural_key(&b.name)))
	});
	Ok(found)
}

#[tauri::command]
async fn trash(state: State<'_, AppState>) -> Result<Vec<TrashItem>, String> {
	state.session.call(|c| async move { c.trash().await }).await
}

#[tauri::command]
async fn restore(ids: Vec<u64>, state: State<'_, AppState>) -> Result<(), String> {
	state
		.session
		.call(|c| {
			let ids = ids.clone();
			async move { c.restore(&ids).await }
		})
		.await
}

#[tauri::command]
async fn delete_forever(ids: Vec<u64>, state: State<'_, AppState>) -> Result<(), String> {
	state
		.session
		.call(|c| {
			let ids = ids.clone();
			async move { c.delete_forever(&ids).await }
		})
		.await
}

#[tauri::command]
async fn check(state: State<'_, AppState>) -> Result<Vec<CheckStep>, String> {
	let client = state.session.require().await?;
	Ok(client.check().await)
}

#[tauri::command]
async fn upload_files(remote_dir: String, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	let Some(files) = app.dialog().file().set_title("Upload Files").blocking_pick_files() else {
		return Ok(());
	};
	let paths = files.into_iter().filter_map(|f| f.into_path().ok()).collect();
	state.transfers.upload(&app, paths, remote_dir).await;
	Ok(())
}

#[tauri::command]
async fn upload_folder(remote_dir: String, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	let Some(folder) = app.dialog().file().set_title("Upload a Folder").blocking_pick_folder() else {
		return Ok(());
	};
	let path = folder.into_path().map_err(|e| e.to_string())?;
	state.transfers.upload(&app, vec![path], remote_dir).await;
	Ok(())
}

#[tauri::command]
async fn upload_paths(
	paths: Vec<String>,
	remote_dir: String,
	app: AppHandle,
	state: State<'_, AppState>,
) -> Result<(), String> {
	state
		.transfers
		.upload(&app, paths.into_iter().map(Into::into).collect(), remote_dir)
		.await;
	Ok(())
}

#[tauri::command]
async fn download(entries: Vec<Entry>, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	// A chosen folder that is gone (a drive unplugged, say) falls back to asking.
	let dir = match state.settings().download_dir.filter(|d| d.is_dir()) {
		Some(dir) => dir,
		None => {
			let Some(folder) = app.dialog().file().set_title("Download To").blocking_pick_folder() else {
				return Ok(());
			};
			folder.into_path().map_err(|e| e.to_string())?
		}
	};
	state.transfers.download(&app, entries, dir).await;
	Ok(())
}

#[tauri::command]
async fn transfers(state: State<'_, AppState>) -> Result<Vec<Job>, String> {
	Ok(state.transfers.snapshot().await)
}

#[tauri::command]
async fn cancel_transfer(id: u64, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	state.transfers.cancel(&app, id).await;
	Ok(())
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<update::Update>, String> {
	update::check(&app).await
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
	update::install(&app).await
}

#[tauri::command]
fn settings(state: State<'_, AppState>) -> Settings {
	state.settings()
}

#[tauri::command]
async fn save_settings(settings: Settings, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	settings.apply(&app);
	*state.settings.lock().unwrap_or_else(PoisonError::into_inner) = settings.clone();
	let path = store::file(&app, settings::FILE).map_err(|e| e.to_string())?;
	store::save(&path, &settings).map_err(|e| format!("The settings could not be saved: {e}"))
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
	let Some(folder) = app.dialog().file().set_title("Download Folder").blocking_pick_folder() else {
		return Ok(None);
	};
	let path = folder.into_path().map_err(|e| e.to_string())?;
	Ok(Some(path.display().to_string()))
}

#[tauri::command]
async fn resolve_clash(id: u64, choice: Clash, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	state.transfers.resolve(&app, id, choice);
	Ok(())
}

#[tauri::command]
async fn thumbnail(id: u64, large: bool, state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
	let found = {
		let thumbs = state.thumbs.lock().unwrap_or_else(PoisonError::into_inner);
		thumbs.get(&id).cloned()
	};
	let Some(thumbs) = found else {
		return Err("No preview for this file.".into());
	};
	let url = if large { thumbs.large } else { thumbs.small };
	let client = state.session.require().await?;
	let bytes = client.thumbnail(&url).await.map_err(|e| errors::plain(&e))?;
	Ok(tauri::ipc::Response::new(bytes.to_vec()))
}

// Tries the first byte, so a preview that can't load says why.
#[tauri::command]
async fn can_preview(id: u64, state: State<'_, AppState>) -> Result<(), String> {
	state
		.session
		.call(|c| async move { c.read(id, 0, Some(1)).await })
		.await?;
	Ok(())
}

#[tauri::command]
async fn pause_transfer(id: u64, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	state.transfers.pause(&app, id).await;
	Ok(())
}

#[tauri::command]
async fn retry_transfer(id: u64, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	state.transfers.retry(&app, id).await;
	Ok(())
}

#[tauri::command]
async fn clear_finished(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
	state.transfers.clear_finished(&app).await;
	Ok(())
}

#[derive(Serialize)]
struct Platform {
	accent: Option<String>,
	mica: bool,
	version: String,
}

#[tauri::command]
fn platform(app: AppHandle) -> Platform {
	Platform {
		accent: accent::system_accent(),
		mica: accent::has_mica(),
		version: app.package_info().version.to_string(),
	}
}

#[tauri::command]
async fn reveal(path: String, app: AppHandle) -> Result<(), String> {
	use tauri_plugin_opener::OpenerExt;
	app.opener().reveal_item_in_dir(path).map_err(|e| e.to_string())
}

// Sorts "Lecture 2" before "Lecture 10".
fn natural_key(name: &str) -> Vec<(u8, String, u64)> {
	let mut out = Vec::new();
	let mut chars = name.chars().peekable();
	while let Some(&c) = chars.peek() {
		if c.is_ascii_digit() {
			let mut n = String::new();
			while let Some(&d) = chars.peek().filter(|d| d.is_ascii_digit()) {
				n.push(d);
				chars.next();
			}
			out.push((0, String::new(), n.parse().unwrap_or(u64::MAX)));
		} else {
			let mut s = String::new();
			while let Some(&d) = chars.peek().filter(|d| !d.is_ascii_digit()) {
				s.extend(d.to_lowercase());
				chars.next();
			}
			out.push((1, s, 0));
		}
	}
	out
}

fn load_settings(app: &AppHandle) -> Settings {
	let loaded = store::file(app, settings::FILE)
		.map_err(|e| e.to_string())
		.and_then(|p| store::load(&p).map_err(|e| e.to_string()));
	loaded
		.unwrap_or_else(|e| {
			eprintln!("Tern: could not read the settings, using the defaults: {e}");
			None
		})
		.unwrap_or_default()
}

fn main() {
	tauri::Builder::default()
		// First, so a second start only brings the running window forward.
		.plugin(tauri_plugin_single_instance::init(|app, _, _| desktop::show(app)))
		.plugin(tauri_plugin_dialog::init())
		.plugin(tauri_plugin_opener::init())
		.plugin(tauri_plugin_notification::init())
		.plugin(tauri_plugin_updater::Builder::new().build())
		.register_asynchronous_uri_scheme_protocol("preview", |ctx, req, responder| {
			// The sign-in window shows TeraBox's own pages; they get nothing from here.
			if ctx.webview_label() != "main" {
				return;
			}
			let app = ctx.app_handle().clone();
			tauri::async_runtime::spawn(async move { responder.respond(preview::serve(&app, req).await) });
		})
		.on_window_event(|window, event| {
			if window.label() == "main"
				&& let tauri::WindowEvent::CloseRequested { api, .. } = event
			{
				api.prevent_close();
				desktop::close(window.app_handle());
			}
		})
		.setup(|app| {
			app.manage(AppState {
				session: Session::new(app.handle().clone()),
				transfers: Transfers::default(),
				settings: Mutex::new(load_settings(app.handle())),
				thumbs: Mutex::default(),
			});
			let state = app.state::<AppState>();
			state.transfers.load(app.handle());
			state.settings().apply(app.handle());
			desktop::build_tray(app.handle())?;
			if let Some(window) = app.get_webview_window("main") {
				window.show()?;
			}
			#[cfg(debug_assertions)]
			selftest::spawn(app.handle().clone());
			Ok(())
		})
		.invoke_handler(tauri::generate_handler![
			status,
			sign_in,
			sign_out,
			list,
			create_folder,
			delete,
			check,
			rename,
			move_items,
			copy_items,
			search,
			trash,
			restore,
			delete_forever,
			upload_files,
			upload_folder,
			upload_paths,
			download,
			transfers,
			cancel_transfer,
			check_update,
			install_update,
			settings,
			save_settings,
			pick_folder,
			resolve_clash,
			thumbnail,
			can_preview,
			pause_transfer,
			retry_transfer,
			clear_finished,
			platform,
			reveal,
		])
		.run(tauri::generate_context!())
		.unwrap_or_else(|e| {
			eprintln!("Tern could not start: {e}");
			std::process::exit(1);
		});
}
