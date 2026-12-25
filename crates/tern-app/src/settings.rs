use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

pub const FILE: &str = "settings.json";
const MAX_AT_ONCE: usize = 5;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
	#[default]
	System,
	Light,
	Dark,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
	pub theme: Theme,
	// None asks every time.
	pub download_dir: Option<PathBuf>,
	pub files_at_once: usize,
	pub upload_mbps: u32,
	pub keep_in_tray: bool,
	pub notify: bool,
}

impl Default for Settings {
	fn default() -> Self {
		Settings {
			theme: Theme::System,
			download_dir: None,
			files_at_once: 2,
			upload_mbps: 0,
			keep_in_tray: true,
			notify: true,
		}
	}
}

impl Settings {
	pub fn at_once(&self) -> usize {
		self.files_at_once.clamp(1, MAX_AT_ONCE)
	}

	pub fn apply(&self, app: &AppHandle) {
		tern_core::set_upload_limit(u64::from(self.upload_mbps) * 1_000_000 / 8);
		let theme = match self.theme {
			Theme::System => None,
			Theme::Light => Some(tauri::Theme::Light),
			Theme::Dark => Some(tauri::Theme::Dark),
		};
		if let Some(window) = app.get_webview_window("main")
			&& let Err(e) = window.set_theme(theme)
		{
			eprintln!("Tern: could not set the theme: {e}");
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_file_from_another_version_still_loads() {
		let s: Settings = serde_json::from_str(r#"{"theme":"light","filesAtOnce":99,"later":true}"#).unwrap();
		assert!(s.theme == Theme::Light && s.at_once() == 5 && s.notify);
	}
}
