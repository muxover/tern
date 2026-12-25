use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("Signed out of TeraBox. Sign in again.")]
	SignedOut,
	// errno 4000023, "need verify": a stale jsToken, or a captcha waiting on the website.
	#[error("TeraBox wants you to verify your account. Open terabox.com in your browser, then try again.")]
	Verify,
	#[error("Signed in, but TeraBox's page did not include the {0}. Tern may need an update.")]
	TokenMissing(&'static str),
	#[error("TeraBox refused {call} (error {errno})")]
	Api {
		call: &'static str,
		errno: i64,
		message: String,
	},
	#[error("TeraBox sent an unexpected answer to {call}: {detail}")]
	BadResponse { call: &'static str, detail: String },
	#[error("Network error: {0}")]
	Http(#[source] reqwest::Error),
	#[error("File error: {0}")]
	Io(#[from] std::io::Error),
	#[error("Cancelled.")]
	Cancelled,
	#[error("{} already exists.", .0.display())]
	Exists(PathBuf),
}

// Request URLs carry jsToken, so the URL is dropped before the error can be shown or logged.
impl From<reqwest::Error> for Error {
	fn from(e: reqwest::Error) -> Self {
		Error::Http(e.without_url())
	}
}

impl Error {
	pub(crate) fn bad(call: &'static str, detail: impl Into<String>) -> Self {
		Error::BadResponse {
			call,
			detail: detail.into(),
		}
	}
}
