// Small JSON files in Tern's own folder: the settings and the transfer queue.
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tauri::{AppHandle, Manager};

pub fn file(app: &AppHandle, name: &str) -> tauri::Result<PathBuf> {
	#[cfg(debug_assertions)]
	if let Some(dir) = std::env::var_os("TERN_DATA") {
		return Ok(PathBuf::from(dir).join(name));
	}
	Ok(app.path().app_local_data_dir()?.join(name))
}

pub fn load<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
	match std::fs::read(path) {
		Ok(raw) => Ok(Some(serde_json::from_slice(&raw)?)),
		Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
		Err(e) => Err(e),
	}
}

// Written beside the real file and swapped in, so a crash leaves the old one whole.
pub fn save<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
	if let Some(dir) = path.parent() {
		std::fs::create_dir_all(dir)?;
	}
	let tmp = path.with_extension("json.new");
	std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
	std::fs::rename(&tmp, path)
}
