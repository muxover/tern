// Asks GitHub whether a newer Tern has been released. Only a plain request for the public release
// list is sent: no account, no files, no identifier beyond the version in the user agent.
use std::time::Duration;

use serde::{Deserialize, Serialize};

const LATEST: &str = "https://api.github.com/repos/muxover/tern/releases/latest";

#[derive(Serialize)]
pub struct Update {
	version: String,
	url: String,
}

#[derive(Deserialize)]
struct Release {
	tag_name: String,
	html_url: String,
}

pub async fn check() -> Result<Option<Update>, String> {
	let current = env!("CARGO_PKG_VERSION");
	let http = reqwest::Client::builder()
		.user_agent(format!("Tern/{current}"))
		.timeout(Duration::from_secs(10))
		.build()
		.map_err(|e| e.to_string())?;
	let resp = http
		.get(LATEST)
		.header("Accept", "application/vnd.github+json")
		.send()
		.await
		.map_err(|e| e.to_string())?;
	// No release published yet.
	if resp.status() == reqwest::StatusCode::NOT_FOUND {
		return Ok(None);
	}
	let release: Release = resp
		.error_for_status()
		.map_err(|e| e.to_string())?
		.json()
		.await
		.map_err(|e| e.to_string())?;
	Ok(newer(&release.tag_name, current).then(|| Update {
		version: release.tag_name.trim_start_matches('v').to_string(),
		url: release.html_url,
	}))
}

fn parse(v: &str) -> Option<(u32, u32, u32)> {
	let mut parts = v.trim().trim_start_matches('v').split('.');
	let mut next = || parts.next()?.parse().ok();
	Some((next()?, next()?, next()?))
}

fn newer(tag: &str, current: &str) -> bool {
	match (parse(tag), parse(current)) {
		(Some(t), Some(c)) => t > c,
		_ => false,
	}
}

#[cfg(test)]
mod tests {
	use super::newer;

	#[test]
	fn compares_versions_by_number() {
		assert!(newer("v0.2.0", "0.1.0"));
		assert!(newer("v0.1.10", "0.1.9"));
		assert!(!newer("v0.1.0", "0.1.0"));
		assert!(!newer("v0.0.9", "0.1.0"));
		assert!(!newer("nightly", "0.1.0"));
	}
}
