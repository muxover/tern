// Quick look: hands a file on TeraBox to the window as http://preview.localhost/<id>/<name>, piece by
// piece, so a video plays without being downloaded first.
use tauri::http::{Request, Response, StatusCode, header};
use tauri::{AppHandle, Manager};

use crate::AppState;

const STEP: u64 = 2 * 1024 * 1024;

fn mime(name: &str) -> Option<&'static str> {
	let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
	Some(match ext.as_str() {
		"pdf" => "application/pdf",
		"jpg" | "jpeg" => "image/jpeg",
		"png" => "image/png",
		"gif" => "image/gif",
		"webp" => "image/webp",
		"bmp" => "image/bmp",
		"mp4" | "m4v" | "mov" => "video/mp4",
		"webm" => "video/webm",
		_ => return None,
	})
}

fn refuse(status: StatusCode) -> Response<Vec<u8>> {
	let mut r = Response::new(Vec::new());
	*r.status_mut() = status;
	r
}

// `bytes=a-b` or `bytes=a-`; anything fancier is answered as if no range was asked for.
fn parse_range(raw: &str) -> Option<(u64, Option<u64>)> {
	let (from, to) = raw.trim().strip_prefix("bytes=")?.split_once('-')?;
	let from = from.parse().ok()?;
	let to = if to.is_empty() {
		None
	} else {
		Some(to.parse::<u64>().ok().filter(|t| *t >= from)?)
	};
	Some((from, to))
}

pub async fn serve(app: &AppHandle, req: Request<Vec<u8>>) -> Response<Vec<u8>> {
	let mut parts = req.uri().path().trim_start_matches('/').splitn(2, '/');
	let id = parts.next().and_then(|p| p.parse::<u64>().ok());
	let kind = parts.next().and_then(mime);
	let (Some(id), Some(kind)) = (id, kind) else {
		return refuse(StatusCode::NOT_FOUND);
	};
	let range = req
		.headers()
		.get(header::RANGE)
		.and_then(|v| v.to_str().ok())
		.and_then(parse_range);
	let (from, to) = match range {
		Some((from, to)) => (from, Some(to.map_or(from + STEP, |t| (t + 1).min(from + STEP)))),
		None => (0, None),
	};
	let read = app
		.state::<AppState>()
		.session
		.call(|c| async move { c.read(id, from, to).await })
		.await;
	let (body, total) = match read {
		Ok(got) => got,
		Err(e) => {
			eprintln!("Tern: preview failed: {e}");
			return refuse(StatusCode::BAD_GATEWAY);
		}
	};
	let mut answer = Response::builder()
		.header(header::CONTENT_TYPE, kind)
		.header(header::ACCEPT_RANGES, "bytes")
		.header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
	if range.is_some() && !body.is_empty() {
		let last = from + body.len() as u64 - 1;
		answer = answer
			.status(StatusCode::PARTIAL_CONTENT)
			.header(header::CONTENT_RANGE, format!("bytes {from}-{last}/{total}"));
	}
	answer
		.body(body.to_vec())
		.unwrap_or_else(|_| refuse(StatusCode::INTERNAL_SERVER_ERROR))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_the_ranges_a_player_sends() {
		assert_eq!(parse_range("bytes=0-"), Some((0, None)));
		assert_eq!(parse_range("bytes=100-199"), Some((100, Some(199))));
		assert_eq!(parse_range("bytes=200-100"), None);
		assert_eq!(parse_range("bytes=-500"), None);
	}

	#[test]
	fn only_plain_media_is_served() {
		assert_eq!(mime("Scan.PDF"), Some("application/pdf"));
		assert_eq!(mime("page.html"), None);
		assert_eq!(mime("drawing.svg"), None);
	}
}
