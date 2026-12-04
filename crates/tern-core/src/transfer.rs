use std::ffi::OsString;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::stream::{self, FuturesUnordered, StreamExt};

use md5::{Digest, Md5};
use reqwest::StatusCode;
use reqwest::multipart::{Form, Part};
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use url::Url;

use crate::api;
use crate::client::{now_secs, read_pcs_json};
use crate::{Cancel, Client, Entry, Error, Progress, Uploaded};

// Slow home uplinks drop long requests now and then; a block gets several patient retries.
const BLOCK_ATTEMPTS: usize = 6;
// Three blocks fill a slow line without stretching each request out; the official uploader uses five.
const PARALLEL_BLOCKS: usize = 3;
const DOWNLOAD_ATTEMPTS: usize = 5;
const BACKOFF: [Duration; 5] = [
	Duration::from_secs(1),
	Duration::from_secs(2),
	Duration::from_secs(4),
	Duration::from_secs(8),
	Duration::from_secs(15),
];
// A transfer with no data moving for this long is treated as dropped and retried.
const STALL: Duration = Duration::from_secs(60);
// Progress is reported as bytes leave, in pieces this size.
const SEND_CHUNK: usize = 64 * 1024;
const PART_SUFFIX: &str = ".tern-part";
// How long the upload server may take to answer once a block has been sent.
const ANSWER_WAIT: Duration = Duration::from_secs(120);

impl Client {
	pub async fn upload(
		&self,
		local: &Path,
		remote_path: &str,
		progress: &dyn Progress,
		cancel: &Cancel,
	) -> Result<Uploaded, Error> {
		let mut file = File::open(local).await?;
		let meta = file.metadata().await?;
		let size = meta.len();
		let mtime = meta
			.modified()
			.ok()
			.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
			.and_then(|d| i64::try_from(d.as_secs()).ok())
			.unwrap_or_else(now_secs);

		let md5s = hash_blocks(&mut file, size, cancel).await?;
		let pre = self.call(api::precreate(remote_path, size, &md5s, mtime)).await?;
		let pre = api::parse_precreate(&pre, md5s.len())?;

		if pre.rapid {
			if !pre.complete {
				self.call(api::create_file(remote_path, size, &pre, &md5s, mtime))
					.await?;
			}
			progress.advanced(size, size);
			return Ok(Uploaded::AlreadyOnServer);
		}

		if !pre.needed.is_empty() {
			let host = self.upload_host().await;
			let name = remote_path.rsplit('/').next().unwrap_or(remote_path).to_string();
			let sent = AtomicU64::new(0);
			let job = BlockJob {
				local,
				remote_path,
				host: &host,
				name: &name,
				pre: &pre,
				md5s: &md5s,
				size,
				sent: &sent,
				progress,
				cancel,
			};
			// Each block reads its own slice of the file, so several can be in flight at once.
			let mut queue = pre.needed.iter().copied();
			let mut running = FuturesUnordered::new();
			for index in queue.by_ref().take(PARALLEL_BLOCKS) {
				running.push(self.upload_block(&job, index));
			}
			while let Some(result) = running.next().await {
				result?;
				if let Some(index) = queue.next() {
					running.push(self.upload_block(&job, index));
				}
			}
		}

		if cancel.is_cancelled() {
			return Err(Error::Cancelled);
		}
		let v = self
			.call(api::create_file(remote_path, size, &pre, &md5s, mtime))
			.await?;
		let entry = api::parse_created("create", &v, remote_path, false, size, mtime)?;
		progress.advanced(size, size);
		Ok(Uploaded::Sent(entry))
	}

	pub async fn download(
		&self,
		entry: &Entry,
		local: &Path,
		progress: &dyn Progress,
		cancel: &Cancel,
	) -> Result<(), Error> {
		if entry.is_dir {
			return Err(Error::bad("download", "folders cannot be downloaded as one file"));
		}
		if fs::try_exists(local).await? {
			return Err(Error::Exists(local.to_path_buf()));
		}
		let part = part_path(local, entry.fs_id);

		let mut last_err = None;
		for attempt in 0..DOWNLOAD_ATTEMPTS {
			if cancel.is_cancelled() {
				return Err(Error::Cancelled);
			}
			if attempt > 0 {
				tokio::select! {
					() = tokio::time::sleep(BACKOFF[attempt - 1]) => {}
					() = cancel.cancelled() => return Err(Error::Cancelled),
				}
			}
			match self.download_attempt(entry, &part, progress, cancel).await {
				Ok(()) => {
					if fs::try_exists(local).await? {
						return Err(Error::Exists(local.to_path_buf()));
					}
					fs::rename(&part, local).await?;
					return Ok(());
				}
				Err(e) if retryable_download(&e) => last_err = Some(e),
				Err(e) => return Err(e),
			}
		}
		Err(last_err.unwrap_or_else(|| Error::bad("download", "the download did not finish")))
	}

	async fn download_attempt(
		&self,
		entry: &Entry,
		part: &Path,
		progress: &dyn Progress,
		cancel: &Cancel,
	) -> Result<(), Error> {
		let total = entry.size;
		let mut have = match fs::metadata(part).await {
			Ok(m) => m.len(),
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
			Err(e) => return Err(e.into()),
		};
		if have > total {
			fs::remove_file(part).await?;
			have = 0;
		}
		if have == total && fs::try_exists(part).await? {
			progress.advanced(total, total);
			return Ok(());
		}

		let link = self.download_link(entry.fs_id).await?;
		let resp = tokio::time::timeout(STALL, self.fetch(link, have))
			.await
			.map_err(|_| Error::bad("download", "the connection stalled"))??;
		let mut out = match resp.status() {
			// Appending is only safe if the server resumes exactly where the part file ends.
			StatusCode::PARTIAL_CONTENT if resumes_at(&resp, have, total) => {
				OpenOptions::new().create(true).append(true).open(part).await?
			}
			StatusCode::PARTIAL_CONTENT => {
				fs::remove_file(part).await?;
				return Err(Error::bad(
					"download",
					"the server resumed at the wrong place; restarting",
				));
			}
			StatusCode::RANGE_NOT_SATISFIABLE => {
				// The partial file no longer matches what the server has; start over.
				fs::remove_file(part).await?;
				return Err(Error::bad("download", "the partial file did not match; restarting"));
			}
			s if s.is_success() => {
				have = 0;
				OpenOptions::new()
					.create(true)
					.write(true)
					.truncate(true)
					.open(part)
					.await?
			}
			_ => {
				resp.error_for_status()?;
				return Err(Error::bad("download", "unexpected status"));
			}
		};
		let mut resp = resp;
		progress.advanced(have, total);
		while let Some(chunk) = tokio::time::timeout(STALL, resp.chunk())
			.await
			.map_err(|_| Error::bad("download", "the connection stalled"))??
		{
			out.write_all(&chunk).await?;
			have += chunk.len() as u64;
			progress.advanced(have, total);
			if cancel.is_cancelled() {
				out.flush().await?;
				return Err(Error::Cancelled);
			}
		}
		out.flush().await?;
		out.sync_all().await?;
		drop(out);

		if have < total {
			return Err(Error::bad("download", "the connection closed early"));
		}
		if have > total {
			fs::remove_file(part).await?;
			return Err(Error::bad("download", format!("got {have} bytes, expected {total}")));
		}
		Ok(())
	}

	// The server blocks are sent to; shown by the connection check and used by every upload.
	async fn upload_block(&self, job: &BlockJob<'_>, index: usize) -> Result<(), Error> {
		if job.cancel.is_cancelled() {
			return Err(Error::Cancelled);
		}
		let mut file = File::open(job.local).await?;
		let mut buf = Vec::new();
		read_block(&mut file, index, block_len(job.size, index), &mut buf).await?;
		let url = api::superfile2_url(job.host, job.remote_path, job.pre, index)
			.map_err(|_| Error::bad("upload", "the upload host is not a valid URL"))?;
		self.send_block(
			url,
			job.name,
			bytes::Bytes::from(buf),
			&job.md5s[index],
			job.sent,
			job.size,
			job.progress,
			job.cancel,
		)
		.await
	}

	// Looked up once per session (it takes seconds), and again only after it starts failing.
	pub async fn upload_host(&self) -> Url {
		let mut cached = self.inner.upload_host.lock().await;
		if let Some(host) = cached.as_ref() {
			return host.clone();
		}
		let host = match self.locate_upload().await {
			Some(host) => host,
			// Spec: if locateupload fails, upload to the API host itself.
			None => match Url::parse(&self.inner.api_host) {
				Ok(h) => h,
				Err(_) => self.inner.endpoints.locate_upload.clone(),
			},
		};
		*cached = Some(host.clone());
		host
	}

	async fn forget_upload_host(&self) {
		*self.inner.upload_host.lock().await = None;
	}

	pub(crate) async fn locate_upload(&self) -> Option<Url> {
		let url = api::locate_upload_url(&self.inner.endpoints.locate_upload).ok()?;
		let resp = self.with_session(self.inner.http.get(url)).send().await.ok()?;
		let v = read_pcs_json("locate upload", resp).await.ok()?;
		api::parse_upload_host(&v)
	}

	#[allow(clippy::too_many_arguments)]
	async fn send_block(
		&self,
		url: Url,
		name: &str,
		data: bytes::Bytes,
		expected_md5: &str,
		sent: &AtomicU64,
		size: u64,
		progress: &dyn Progress,
		cancel: &Cancel,
	) -> Result<(), Error> {
		let mut last_err = None;
		let mut url = url;
		for attempt in 0..BLOCK_ATTEMPTS {
			if cancel.is_cancelled() {
				return Err(Error::Cancelled);
			}
			if attempt > 0 {
				tokio::select! {
					() = tokio::time::sleep(BACKOFF[(attempt - 1).min(BACKOFF.len() - 1)]) => {}
					() = cancel.cancelled() => return Err(Error::Cancelled),
				}
				// After two failures the upload server itself may be the problem; ask for another.
				if attempt >= 2 {
					self.forget_upload_host().await;
					let host = self.upload_host().await;
					if let Some(moved) = rehost(&url, &host) {
						url = moved;
					}
				}
			}
			let counted = AtomicU64::new(0);
			let once = self.send_block_once(
				url.clone(),
				name,
				data.clone(),
				expected_md5,
				sent,
				&counted,
				size,
				progress,
			);
			let outcome = tokio::select! {
				r = once => r,
				() = cancel.cancelled() => Err(Error::Cancelled),
			};
			match outcome {
				Ok(()) => return Ok(()),
				Err(e) => {
					// Take back what this attempt reported so the total stays true.
					let back = counted.load(Ordering::SeqCst);
					let now = sent.fetch_sub(back, Ordering::SeqCst).saturating_sub(back);
					progress.advanced(now, size);
					match e {
						Error::SignedOut | Error::Cancelled | Error::Io(_) => return Err(e),
						e => last_err = Some(e),
					}
				}
			}
		}
		Err(last_err.unwrap_or_else(|| Error::bad("upload", "a block could not be sent")))
	}

	#[allow(clippy::too_many_arguments)]
	async fn send_block_once(
		&self,
		url: Url,
		name: &str,
		data: bytes::Bytes,
		expected_md5: &str,
		sent: &AtomicU64,
		counted: &AtomicU64,
		size: u64,
		progress: &dyn Progress,
	) -> Result<(), Error> {
		let len = data.len() as u64;
		let pieces: Vec<bytes::Bytes> = (0..data.len())
			.step_by(SEND_CHUNK)
			.map(|i| data.slice(i..(i + SEND_CHUNK).min(data.len())))
			.collect();
		// The connection pulls the body as it sends; each piece reports itself over a channel,
		// and this call counts them while the request runs.
		let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
		let body = stream::iter(pieces).then(move |piece| {
			let tx = tx.clone();
			async move {
				crate::limit::take(piece.len()).await;
				// The receiver only goes away once the request is over; nothing is left to count then.
				let _ = tx.send(piece.len() as u64);
				Ok::<_, std::io::Error>(piece)
			}
		});
		let part = Part::stream_with_length(reqwest::Body::wrap_stream(body), len)
			.file_name(name.to_string())
			.mime_str("application/octet-stream")?;
		let form = Form::new().part(api::UPLOAD_FIELD, part);
		let request = async {
			let resp = self
				.with_session(self.inner.http.post(url))
				.multipart(form)
				.send()
				.await?;
			read_pcs_json("upload", resp).await
		};
		let count = |n: u64| {
			counted.fetch_add(n, Ordering::SeqCst);
			let now = sent.fetch_add(n, Ordering::SeqCst) + n;
			progress.advanced(now.min(size), size);
		};
		tokio::pin!(request);
		let v = loop {
			tokio::select! {
				result = &mut request => break result,
				got = tokio::time::timeout(STALL, rx.recv()) => match got {
					Ok(Some(n)) => count(n),
					// The body is gone, so the request is about to finish; a server that never answers is a stall.
					Ok(None) => match tokio::time::timeout(ANSWER_WAIT, &mut request).await {
						Ok(result) => break result,
						Err(_) => return Err(Error::bad("upload", "the connection stalled")),
					},
					Err(_) => return Err(Error::bad("upload", "the connection stalled")),
				},
			}
		};
		while let Ok(n) = rx.try_recv() {
			count(n);
		}
		let v = v?;
		let md5 = api::parse_block_md5(&v)?;
		if md5 != expected_md5 {
			return Err(Error::bad("upload", "the server's checksum for a block did not match"));
		}
		Ok(())
	}
}

// What every block of one upload shares.
struct BlockJob<'a> {
	local: &'a Path,
	remote_path: &'a str,
	host: &'a Url,
	name: &'a str,
	pre: &'a api::Precreated,
	md5s: &'a [String],
	size: u64,
	sent: &'a AtomicU64,
	progress: &'a dyn Progress,
	cancel: &'a Cancel,
}

// Moves a block URL to another upload server, keeping its path and query.
fn rehost(url: &Url, host: &Url) -> Option<Url> {
	let mut moved = url.clone();
	moved.set_scheme(host.scheme()).ok()?;
	moved.set_host(host.host_str()).ok()?;
	moved.set_port(host.port()).ok()?;
	Some(moved)
}

fn retryable_download(e: &Error) -> bool {
	matches!(e, Error::Http(_) | Error::BadResponse { call: "download", .. })
}

// Where a download is written until it is complete. The TeraBox file id is part of the name, so a
// leftover part of a different file with the same name is never resumed into this one.
pub fn part_path(local: &Path, fs_id: u64) -> PathBuf {
	let mut s: OsString = local.as_os_str().to_owned();
	s.push(format!(".{fs_id}{PART_SUFFIX}"));
	PathBuf::from(s)
}

// True when a 206 answer's Content-Range starts at `have` and covers a file of `total` bytes.
fn resumes_at(resp: &reqwest::Response, have: u64, total: u64) -> bool {
	let Some(range) = resp
		.headers()
		.get(reqwest::header::CONTENT_RANGE)
		.and_then(|v| v.to_str().ok())
	else {
		return false;
	};
	content_range_matches(range, have, total)
}

fn content_range_matches(range: &str, have: u64, total: u64) -> bool {
	let Some(rest) = range.trim().strip_prefix("bytes ") else {
		return false;
	};
	let Some((span, size)) = rest.split_once('/') else {
		return false;
	};
	let Some((start, _)) = span.split_once('-') else {
		return false;
	};
	start.trim().parse::<u64>().ok() == Some(have)
		&& (size.trim() == "*" || size.trim().parse::<u64>().ok() == Some(total))
}

fn block_count(size: u64) -> u64 {
	// An empty file still has one (empty) block.
	size.div_ceil(api::BLOCK_SIZE).max(1)
}

fn block_len(size: u64, index: usize) -> u64 {
	let start = index as u64 * api::BLOCK_SIZE;
	size.saturating_sub(start).min(api::BLOCK_SIZE)
}

async fn hash_blocks(file: &mut File, size: u64, cancel: &Cancel) -> Result<Vec<String>, Error> {
	let count = block_count(size);
	let mut md5s = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
	let mut buf = Vec::new();
	for index in 0..count {
		if cancel.is_cancelled() {
			return Err(Error::Cancelled);
		}
		let index = usize::try_from(index).map_err(|_| Error::bad("upload", "the file is too large"))?;
		read_block(file, index, block_len(size, index), &mut buf).await?;
		md5s.push(format!("{:x}", Md5::digest(&buf)));
	}
	Ok(md5s)
}

async fn read_block(file: &mut File, index: usize, len: u64, buf: &mut Vec<u8>) -> Result<(), Error> {
	let len = usize::try_from(len).map_err(|_| Error::bad("upload", "block too large"))?;
	buf.resize(len, 0);
	file.seek(SeekFrom::Start(index as u64 * api::BLOCK_SIZE)).await?;
	file.read_exact(buf).await?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::{content_range_matches, part_path};
	use std::path::Path;

	#[test]
	fn resume_only_where_the_part_ends() {
		assert!(content_range_matches("bytes 4096-9999/10000", 4096, 10000));
		assert!(content_range_matches("bytes 4096-9999/*", 4096, 10000));
		assert!(!content_range_matches("bytes 0-9999/10000", 4096, 10000));
		assert!(!content_range_matches("bytes 4096-11999/12000", 4096, 10000));
		assert!(!content_range_matches("garbage", 4096, 10000));
	}

	#[test]
	fn parts_of_different_files_never_share_a_name() {
		let dest = Path::new("C:/Downloads/report.pdf");
		assert_ne!(part_path(dest, 1), part_path(dest, 2));
	}
}
