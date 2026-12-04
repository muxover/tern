mod api;
mod client;
mod error;
mod limit;
mod transfer;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use client::Client;
pub use error::Error;
pub use limit::{set_upload_limit, upload_limit};
pub use transfer::part_path;

#[derive(Clone)]
pub struct Credentials {
	pub cookie_header: String,
	pub user_agent: String,
}

impl fmt::Debug for Credentials {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Credentials")
			.field("cookie_header", &"<redacted>")
			.field("user_agent", &self.user_agent)
			.finish()
	}
}

#[derive(Debug, Clone)]
pub struct Endpoints {
	pub web: url::Url,
	pub locate_upload: url::Url,
}

impl Default for Endpoints {
	fn default() -> Self {
		// Both are compile-time constants that parse; a failure here is a programming error.
		Endpoints {
			web: url::Url::parse(api::DEFAULT_WEB).expect("default web host is a valid URL"),
			locate_upload: url::Url::parse(api::DEFAULT_LOCATE_UPLOAD).expect("default upload host is a valid URL"),
		}
	}
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
	pub fs_id: u64,
	pub path: String,
	pub name: String,
	pub is_dir: bool,
	pub size: u64,
	pub modified: i64,
}

// Something in TeraBox's Recycle Bin.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TrashItem {
	#[serde(flatten)]
	pub entry: Entry,
	pub days_left: Option<i64>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Quota {
	pub total: u64,
	pub used: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub enum Uploaded {
	Sent(Entry),
	AlreadyOnServer,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CheckStep {
	pub name: String,
	pub ok: bool,
	pub detail: String,
}

pub trait Progress: Send + Sync {
	fn advanced(&self, done: u64, total: u64);
}

#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
	pub fn cancel(&self) {
		self.0.store(true, Ordering::SeqCst);
	}

	pub fn is_cancelled(&self) -> bool {
		self.0.load(Ordering::SeqCst)
	}

	// Resolves once cancelled, so a wait or a request can be cut short.
	pub async fn cancelled(&self) {
		while !self.is_cancelled() {
			tokio::time::sleep(std::time::Duration::from_millis(200)).await;
		}
	}
}
