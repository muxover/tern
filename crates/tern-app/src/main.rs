// No console window in any build; problems are reported in the window itself.
#![windows_subsystem = "windows"]

mod accent;
mod errors;
#[cfg(debug_assertions)]
mod selftest;
mod session;
mod transfers;
mod update;

use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tern_core::{CheckStep, Entry, TrashItem};

use session::Session;
use transfers::{Job, Transfers};

pub struct AppState {
	session: Session,
	transfers: Transfers,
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
	let Some(folder) = app.dialog().file().set_title("Download To").blocking_pick_folder() else {
		return Ok(());
	};
	let dir = folder.into_path().map_err(|e| e.to_string())?;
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

// Only Tern's own release pages, so the page can never be made to open anything else.
#[tauri::command]
async fn open_release(url: String, app: AppHandle) -> Result<(), String> {
	use tauri_plugin_opener::OpenerExt;
	if !url.starts_with("https://github.com/muxover/tern/releases/") {
		return Err("That link is not a Tern release page.".into());
	}
	app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_update() -> Result<Option<update::Update>, String> {
	update::check().await
}

// Bytes per second for every upload together; 0 removes the limit.
#[tauri::command]
fn set_upload_limit(bytes_per_sec: u64) {
	tern_core::set_upload_limit(bytes_per_sec);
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
}

#[tauri::command]
fn platform() -> Platform {
	Platform {
		accent: accent::system_accent(),
		mica: accent::has_mica(),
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

fn main() {
	tauri::Builder::default()
		.plugin(tauri_plugin_dialog::init())
		.plugin(tauri_plugin_opener::init())
		.setup(|app| {
			app.manage(AppState {
				session: Session::new(app.handle().clone()),
				transfers: Transfers::default(),
			});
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
			open_release,
			set_upload_limit,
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
