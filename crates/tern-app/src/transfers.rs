use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tern_core::{Cancel, Client, Entry, Error, Progress};
use tokio::sync::mpsc;

// Small files spend most of their time on per-file requests, so two go at once.
const PARALLEL_FILES: usize = 2;
// Finished transfers leave the list on their own after this; failed ones stay until dealt with.
const KEEP_DONE: Duration = Duration::from_secs(60);
// Failed files get one more pass at the end of a job, after the line has had a moment.
const RETRY_PAUSE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
	Upload,
	Download,
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
	Queued,
	Preparing,
	Running,
	Done,
	Failed,
	Cancelled,
	Paused,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
	id: u64,
	direction: Direction,
	name: String,
	// The local folder (downloads) or remote folder (uploads) the item goes into.
	destination: String,
	state: JobState,
	done: u64,
	total: u64,
	files_done: u32,
	files_total: u32,
	skipped: u32,
	// Bytes of files that were already there; they count toward progress but not toward speed.
	skipped_bytes: u64,
	failed: u32,
	error: Option<String>,
	retrying: bool,
}

#[derive(Clone)]
enum Work {
	Upload { local: PathBuf, remote_dir: String },
	Download { entry: Entry, local_dir: PathBuf },
}

struct Slot {
	job: Job,
	cancel: Cancel,
	// Kept so a failed job can run again; finished files are skipped on the second run.
	work: Work,
	// Set on sign-out: the job belongs to the old account and leaves as soon as it stops.
	orphan: bool,
	// Set by Pause: the job stops like a cancel but waits to be resumed.
	pausing: bool,
}

#[derive(Default)]
struct Inner {
	slots: Mutex<Vec<Slot>>,
	next_id: AtomicU64,
	uploads: OnceLock<mpsc::UnboundedSender<u64>>,
	downloads: OnceLock<mpsc::UnboundedSender<u64>>,
	last_emit: Mutex<Option<Instant>>,
}

#[derive(Default, Clone)]
pub struct Transfers {
	inner: Arc<Inner>,
}

#[derive(Clone, Serialize)]
struct Landed {
	dir: String,
}

impl Transfers {
	pub async fn upload(&self, app: &AppHandle, paths: Vec<PathBuf>, remote_dir: String) {
		for local in paths {
			let name = file_name(&local);
			self.push(
				app,
				Direction::Upload,
				name,
				remote_dir.clone(),
				Work::Upload {
					local,
					remote_dir: remote_dir.clone(),
				},
			);
		}
	}

	pub async fn download(&self, app: &AppHandle, entries: Vec<Entry>, local_dir: PathBuf) {
		let destination = local_dir.display().to_string();
		for entry in entries {
			let name = entry.name.clone();
			self.push(
				app,
				Direction::Download,
				name,
				destination.clone(),
				Work::Download {
					entry,
					local_dir: local_dir.clone(),
				},
			);
		}
	}

	pub async fn snapshot(&self) -> Vec<Job> {
		self.slots().iter().map(|s| s.job.clone()).collect()
	}

	pub async fn cancel(&self, app: &AppHandle, id: u64) {
		if let Some(slot) = self.slots().iter_mut().find(|s| s.job.id == id) {
			slot.cancel.cancel();
			slot.pausing = false;
			if matches!(slot.job.state, JobState::Queued | JobState::Paused) {
				slot.job.state = JobState::Cancelled;
			}
		}
		self.emit(app, true);
	}

	// Stops a job so it can be resumed later. Files that finished stay finished; a download picks up
	// inside the file it was on, an upload sends that file again.
	pub async fn pause(&self, app: &AppHandle, id: u64) {
		if let Some(slot) = self.slots().iter_mut().find(|s| s.job.id == id) {
			match slot.job.state {
				JobState::Queued => slot.job.state = JobState::Paused,
				JobState::Preparing | JobState::Running => {
					slot.pausing = true;
					slot.cancel.cancel();
				}
				_ => {}
			}
		}
		self.emit(app, true);
	}

	// Runs a failed or cancelled job again from the start; what already arrived is skipped.
	pub async fn retry(&self, app: &AppHandle, id: u64) {
		let work = {
			let mut slots = self.slots();
			let Some(i) = slots.iter().position(|s| s.job.id == id) else {
				return;
			};
			if slots[i].orphan
				|| !matches!(
					slots[i].job.state,
					JobState::Failed | JobState::Cancelled | JobState::Paused
				) {
				return;
			}
			slots.remove(i)
		};
		let (direction, name, destination) = (work.job.direction, work.job.name, work.job.destination);
		self.push(app, direction, name, destination, work.work);
	}

	// Signing out stops everything and forgets it all. A transfer still running is hidden now
	// and dropped the moment it stops, so nothing of the old account can run again.
	pub async fn cancel_all(&self, app: &AppHandle) {
		{
			let mut slots = self.slots();
			for slot in slots.iter_mut() {
				slot.cancel.cancel();
				slot.orphan = true;
			}
			slots.retain(|s| matches!(s.job.state, JobState::Preparing | JobState::Running));
		}
		self.emit(app, true);
	}

	pub async fn clear_finished(&self, app: &AppHandle) {
		self.slots()
			.retain(|s| matches!(s.job.state, JobState::Queued | JobState::Preparing | JobState::Running));
		self.emit(app, true);
	}

	fn push(&self, app: &AppHandle, direction: Direction, name: String, destination: String, work: Work) {
		let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst) + 1;
		let job = Job {
			id,
			direction,
			name,
			destination,
			state: JobState::Queued,
			done: 0,
			total: 0,
			files_done: 0,
			files_total: 0,
			skipped: 0,
			skipped_bytes: 0,
			failed: 0,
			error: None,
			retrying: false,
		};
		self.slots().push(Slot {
			job,
			cancel: Cancel::default(),
			work,
			orphan: false,
			pausing: false,
		});
		// Uploads and downloads have their own lane, so one never waits for the other.
		let lane = match direction {
			Direction::Upload => &self.inner.uploads,
			Direction::Download => &self.inner.downloads,
		};
		let sender = lane.get_or_init(|| self.start_worker(app.clone()));
		if sender.send(id).is_err() {
			self.update(id, |j| {
				j.state = JobState::Failed;
				j.error = Some("The transfer queue stopped. Restart Tern.".into());
			});
		}
		self.emit(app, true);
	}

	fn start_worker(&self, app: AppHandle) -> mpsc::UnboundedSender<u64> {
		let (tx, mut rx) = mpsc::unbounded_channel::<u64>();
		let this = self.clone();
		tauri::async_runtime::spawn(async move {
			while let Some(id) = rx.recv().await {
				this.run(&app, id).await;
			}
		});
		tx
	}

	async fn run(&self, app: &AppHandle, id: u64) {
		let (work, cancel) = {
			let mut slots = self.slots();
			let Some(slot) = slots.iter_mut().find(|s| s.job.id == id) else {
				return;
			};
			if slot.job.state != JobState::Queued {
				return;
			}
			slot.job.state = JobState::Preparing;
			(slot.work.clone(), slot.cancel.clone())
		};
		self.emit(app, true);

		let Some(state) = app.try_state::<crate::AppState>() else {
			return;
		};
		let Some(mut client) = state.session.client().await else {
			self.finish(app, id, Err(Error::SignedOut));
			return;
		};

		// A signed-out answer mid-job reconnects and runs the job again; what already arrived is skipped.
		let mut reconnects = 0;
		let result = loop {
			let ctx = Ctx {
				transfers: self,
				app,
				id,
				client: &client,
				cancel: &cancel,
				done: AtomicI64::new(0),
			};
			let result = match &work {
				Work::Upload { local, remote_dir } => ctx.upload(local, remote_dir).await,
				Work::Download { entry, local_dir } => ctx.download(entry, local_dir).await,
			};
			let Err(e) = &result else { break result };
			if !crate::session::is_session_error(e) || reconnects == MAX_RECONNECTS {
				break result;
			}
			let Some(fresh) = state.session.recover(&client, e).await else {
				break result;
			};
			reconnects += 1;
			client = fresh;
			self.update(id, |j| {
				j.done = 0;
				j.files_done = 0;
				j.skipped = 0;
				j.skipped_bytes = 0;
				j.failed = 0;
				j.error = None;
				j.state = JobState::Preparing;
			});
			self.emit(app, true);
		};
		self.finish(app, id, result);
		self.slots().retain(|s| !(s.job.id == id && s.orphan));
		let done = self
			.slots()
			.iter()
			.any(|s| s.job.id == id && s.job.state == JobState::Done);
		if done {
			let (this, app) = (self.clone(), app.clone());
			tauri::async_runtime::spawn(async move {
				tokio::time::sleep(KEEP_DONE).await;
				this.slots().retain(|s| s.job.id != id || s.job.state != JobState::Done);
				this.emit(&app, true);
			});
		}
	}

	fn finish(&self, app: &AppHandle, id: u64, result: Result<(), Error>) {
		let pausing = self.slots().iter().any(|s| s.job.id == id && s.pausing);
		self.update(id, |j| {
			j.retrying = false;
			match result {
				Ok(()) if j.failed > 0 => {
					j.state = JobState::Failed;
					if j.failed > 1 {
						let verb = if matches!(j.direction, Direction::Upload) {
							"uploaded"
						} else {
							"downloaded"
						};
						j.error = Some(format!(
							"{} files could not be {verb}. {}",
							j.failed,
							j.error.take().unwrap_or_default()
						));
					}
				}
				Ok(()) => {
					j.state = JobState::Done;
					j.done = j.total;
					j.error = None;
				}
				Err(Error::Cancelled) if pausing => j.state = JobState::Paused,
				Err(Error::Cancelled) => j.state = JobState::Cancelled,
				Err(e) => {
					j.state = JobState::Failed;
					j.error = Some(friendly(&e));
				}
			}
		});
		self.emit(app, true);
	}

	fn update(&self, id: u64, f: impl FnOnce(&mut Job)) {
		if let Some(slot) = self.slots().iter_mut().find(|s| s.job.id == id) {
			f(&mut slot.job);
		}
	}

	fn slots(&self) -> MutexGuard<'_, Vec<Slot>> {
		// A panic while holding the lock leaves plain data behind; keep using it.
		self.inner.slots.lock().unwrap_or_else(|p| p.into_inner())
	}

	fn emit(&self, app: &AppHandle, force: bool) {
		{
			let mut last = self.inner.last_emit.lock().unwrap_or_else(|p| p.into_inner());
			let now = Instant::now();
			if !force && last.is_some_and(|t| now.duration_since(t) < Duration::from_millis(100)) {
				return;
			}
			*last = Some(now);
		}
		let jobs: Vec<Job> = self
			.slots()
			.iter()
			.filter(|s| !s.orphan)
			.map(|s| s.job.clone())
			.collect();
		if let Err(e) = app.emit("transfers", jobs) {
			eprintln!("could not send transfer update: {e}");
		}
	}
}

// Reconnects one job may do before it gives up and reports the sign-out.
const MAX_RECONNECTS: u32 = 3;

// What a person can act on, instead of the raw protocol error.
fn friendly(e: &Error) -> String {
	match e {
		Error::Http(_) => "The connection to TeraBox dropped. Check your internet, then press Retry.".into(),
		Error::BadResponse { detail, .. } if detail.contains("stalled") => {
			"The connection stopped moving. Check your internet, then press Retry.".into()
		}
		Error::BadResponse { detail, .. } if detail.contains("checksum") => {
			"Part of the file arrived damaged. Press Retry to send it again.".into()
		}
		other => crate::errors::plain(other),
	}
}

// Errors worth one more try later; anything about the file itself or the session is not.
fn retryable(e: &Error) -> bool {
	matches!(
		e,
		Error::Http(_)
			| Error::BadResponse { .. }
			| Error::Api {
				errno: 2 | 31023 | 31024 | 31064 | 31208,
				..
			}
	)
}

fn fatal(e: &Error) -> bool {
	matches!(e, Error::Cancelled | Error::SignedOut | Error::TokenMissing(_))
}

struct Ctx<'a> {
	transfers: &'a Transfers,
	app: &'a AppHandle,
	id: u64,
	client: &'a Client,
	cancel: &'a Cancel,
	// Bytes counted for the whole job; files report their own progress into it.
	done: AtomicI64,
}

// One file's progress, turned into steps of the job's total. A block that fails reports less than
// before, which takes its bytes back off the total.
struct Reporter<'a> {
	ctx: &'a Ctx<'a>,
	last: AtomicI64,
}

impl Progress for Reporter<'_> {
	fn advanced(&self, done: u64, _total: u64) {
		let done = i64::try_from(done).unwrap_or(i64::MAX);
		let delta = done - self.last.swap(done, Ordering::SeqCst);
		let at = (self.ctx.done.fetch_add(delta, Ordering::SeqCst) + delta).max(0) as u64;
		self.ctx.transfers.update(self.ctx.id, |j| j.done = at.min(j.total));
		self.ctx.transfers.emit(self.ctx.app, false);
	}
}

impl Reporter<'_> {
	// Settles a file at its full size (sent or skipped) or back at zero (failed).
	fn settle(&self, to: u64) {
		self.advanced(to, to);
	}
}

impl Ctx<'_> {
	fn set(&self, f: impl FnOnce(&mut Job)) {
		self.transfers.update(self.id, f);
		self.transfers.emit(self.app, false);
	}

	fn pausing(&self) -> bool {
		self.transfers.slots().iter().any(|s| s.job.id == self.id && s.pausing)
	}

	fn check_cancel(&self) -> Result<(), Error> {
		if self.cancel.is_cancelled() {
			Err(Error::Cancelled)
		} else {
			Ok(())
		}
	}

	async fn upload(&self, local: &Path, remote_dir: &str) -> Result<(), Error> {
		let root = local.to_path_buf();
		let plan = tokio::task::spawn_blocking(move || plan_upload(&root))
			.await
			.map_err(|e| Error::Io(std::io::Error::other(e)))??;
		self.set(|j| {
			j.total = plan.bytes;
			j.files_total = plan.files.len() as u32;
			j.state = JobState::Running;
		});

		let mut listings: HashMap<String, Vec<Entry>> = HashMap::new();
		for dir in &plan.dirs {
			self.check_cancel()?;
			let path = join_remote(remote_dir, dir);
			let (parent, name) = split_remote(&path);
			let siblings = self.listing(&mut listings, &parent).await?;
			if !siblings.iter().any(|e| e.is_dir && e.name == name) {
				let created = self.client.create_folder(&path).await?;
				// TeraBox renames a new folder when a file already has its name; files must not go elsewhere.
				if created.path != path {
					return Err(Error::Api {
						call: "create folder",
						errno: -8,
						message: format!("a file named {name} is already in that folder"),
					});
				}
				listings.entry(parent).or_default().push(created);
				listings.insert(path, Vec::new());
			}
		}

		// Skip what is already there (same name and size), then send the rest.
		let mut todo = Vec::new();
		for file in &plan.files {
			let remote_path = join_remote(remote_dir, &file.relative);
			let (parent, name) = split_remote(&remote_path);
			let already = self
				.listing(&mut listings, &parent)
				.await?
				.iter()
				.any(|e| !e.is_dir && e.name == name && e.size == file.size);
			if already {
				self.done.fetch_add(file.size as i64, Ordering::SeqCst);
				self.set(|j| {
					j.skipped += 1;
					j.skipped_bytes += file.size;
					j.files_done += 1;
					j.done = self.done.load(Ordering::SeqCst).max(0) as u64;
				});
			} else {
				todo.push((file, remote_path, parent));
			}
		}

		let mut failed = self.send_files(&todo).await?;
		if !failed.is_empty() {
			self.set(|j| j.retrying = true);
			tokio::select! {
				() = tokio::time::sleep(RETRY_PAUSE) => {}
				() = wait_cancel(self.cancel) => return Err(Error::Cancelled),
			}
			let again: Vec<_> = todo
				.iter()
				.filter(|(f, _, _)| failed.iter().any(|(p, _)| p == &f.path))
				.cloned()
				.collect();
			failed = self.send_files(&again).await?;
			self.set(|j| j.retrying = false);
		}
		if let Some((path, e)) = failed.first() {
			let name = file_name(path);
			let msg = format!("{name}: {}", friendly(e));
			self.set(|j| {
				j.failed += failed.len() as u32;
				j.files_done += failed.len() as u32;
				j.error.get_or_insert(msg);
			});
		}
		Ok(())
	}

	async fn send_one<'f>(
		&self,
		item: &'f (&'f PlannedFile, String, String),
	) -> (&'f PlannedFile, &'f String, Result<tern_core::Uploaded, Error>) {
		let (file, remote_path, parent) = item;
		if self.cancel.is_cancelled() {
			return (file, parent, Err(Error::Cancelled));
		}
		let reporter = Reporter {
			ctx: self,
			last: AtomicI64::new(0),
		};
		let result = self
			.client
			.upload(&file.path, remote_path, &reporter, self.cancel)
			.await;
		reporter.settle(if result.is_ok() { file.size } else { 0 });
		(file, parent, result)
	}

	// Sends files a few at a time; returns the ones that failed for a reason worth retrying later.
	async fn send_files(&self, files: &[(&PlannedFile, String, String)]) -> Result<Vec<(PathBuf, Error)>, Error> {
		let mut queue = files.iter();
		let mut results = FuturesUnordered::new();
		for item in queue.by_ref().take(PARALLEL_FILES) {
			results.push(self.send_one(item));
		}
		let mut failed = Vec::new();
		while let Some((file, parent, result)) = results.next().await {
			if let Some(item) = queue.next() {
				results.push(self.send_one(item));
			}
			match result {
				Ok(_) => {
					self.set(|j| j.files_done += 1);
					// Lets an open folder show the new file right away.
					if let Err(e) = self.app.emit("landed", Landed { dir: parent.clone() }) {
						eprintln!("could not send landed event: {e}");
					}
				}
				Err(e) if fatal(&e) => return Err(e),
				// Counted as failed only once the retry pass has had its go.
				Err(e) if retryable(&e) => failed.push((file.path.clone(), e)),
				Err(e) => {
					let msg = format!("{}: {}", file_name(&file.path), friendly(&e));
					self.set(|j| {
						j.failed += 1;
						j.error.get_or_insert(msg);
						j.files_done += 1;
					});
				}
			}
		}
		Ok(failed)
	}

	async fn listing<'m>(
		&self,
		cache: &'m mut HashMap<String, Vec<Entry>>,
		dir: &str,
	) -> Result<&'m Vec<Entry>, Error> {
		if !cache.contains_key(dir) {
			let entries = self.client.list(dir).await?;
			cache.insert(dir.to_string(), entries);
		}
		Ok(&cache[dir])
	}

	async fn download(&self, entry: &Entry, local_dir: &Path) -> Result<(), Error> {
		let mut files: Vec<(Entry, PathBuf)> = Vec::new();
		if entry.is_dir {
			let mut stack = vec![(entry.path.clone(), local_dir.join(safe_name(&entry.name)))];
			while let Some((remote, local)) = stack.pop() {
				self.check_cancel()?;
				tokio::fs::create_dir_all(&local).await?;
				for child in self.client.list(&remote).await? {
					let dest = local.join(safe_name(&child.name));
					if child.is_dir {
						stack.push((child.path.clone(), dest));
					} else {
						files.push((child, dest));
					}
				}
			}
		} else {
			files.push((entry.clone(), local_dir.join(safe_name(&entry.name))));
		}

		let total = files.iter().map(|(e, _)| e.size).sum();
		let count = files.len() as u32;
		self.set(|j| {
			j.total = total;
			j.files_total = count;
			j.state = JobState::Running;
		});

		let mut claimed = HashSet::new();
		for (file, dest) in &files {
			self.check_cancel()?;
			let reporter = Reporter {
				ctx: self,
				last: AtomicI64::new(0),
			};
			let outcome = match free_dest(dest, file.size, &mut claimed) {
				None => Err(Error::Exists(dest.clone())),
				Some(dest) => {
					let result = self.client.download(file, &dest, &reporter, self.cancel).await;
					// Cancel throws the half-done file away; Pause keeps it so Resume continues inside it.
					if matches!(result, Err(Error::Cancelled)) && !self.pausing() {
						remove_part(&dest, file.fs_id).await;
					}
					result
				}
			};
			match outcome {
				Ok(()) => reporter.settle(file.size),
				Err(Error::Exists(_)) => {
					reporter.settle(file.size);
					self.set(|j| {
						j.skipped += 1;
						j.skipped_bytes += file.size;
					});
				}
				Err(e) if fatal(&e) => return Err(e),
				Err(e) => {
					reporter.settle(0);
					let msg = format!("{}: {}", file.name, friendly(&e));
					self.set(|j| {
						j.failed += 1;
						j.error.get_or_insert(msg);
					});
				}
			}
			self.set(|j| j.files_done += 1);
		}
		Ok(())
	}
}

async fn remove_part(dest: &Path, fs_id: u64) {
	let part = tern_core::part_path(dest, fs_id);
	match tokio::fs::remove_file(&part).await {
		Ok(()) => {}
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
		Err(e) => eprintln!("Tern: could not remove {}: {e}", part.display()),
	}
}

async fn wait_cancel(cancel: &Cancel) {
	while !cancel.is_cancelled() {
		tokio::time::sleep(Duration::from_millis(200)).await;
	}
}

#[derive(Clone)]
struct PlannedFile {
	path: PathBuf,
	relative: String,
	size: u64,
}

struct Plan {
	dirs: Vec<String>,
	files: Vec<PlannedFile>,
	bytes: u64,
}

// Folders come out parents first, so each one can be created before its children.
fn plan_upload(root: &Path) -> Result<Plan, Error> {
	let meta = std::fs::metadata(root)?;
	let name = file_name(root);
	let mut plan = Plan {
		dirs: Vec::new(),
		files: Vec::new(),
		bytes: 0,
	};
	if meta.is_file() {
		plan.bytes = meta.len();
		plan.files.push(PlannedFile {
			path: root.to_path_buf(),
			relative: name,
			size: meta.len(),
		});
		return Ok(plan);
	}
	let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), name)]);
	while let Some((dir, relative)) = queue.pop_front() {
		plan.dirs.push(relative.clone());
		let mut children: Vec<_> = std::fs::read_dir(&dir)?.collect::<Result<_, _>>()?;
		children.sort_by_key(|c| c.file_name());
		for child in children {
			let child_name = child.file_name().to_string_lossy().into_owned();
			if is_junk(&child_name) {
				continue;
			}
			let child_rel = format!("{relative}/{child_name}");
			let kind = child.file_type()?;
			if kind.is_dir() {
				queue.push_back((child.path(), child_rel));
			} else if kind.is_file() {
				let size = child.metadata()?.len();
				plan.bytes += size;
				plan.files.push(PlannedFile {
					path: child.path(),
					relative: child_rel,
					size,
				});
			}
		}
	}
	Ok(plan)
}

fn is_junk(name: &str) -> bool {
	name.starts_with("~$") || name.eq_ignore_ascii_case("thumbs.db") || name.eq_ignore_ascii_case("desktop.ini")
}

fn file_name(path: &Path) -> String {
	path.file_name()
		.map(|n| n.to_string_lossy().into_owned())
		.unwrap_or_else(|| path.display().to_string())
}

fn join_remote(dir: &str, relative: &str) -> String {
	format!("{}/{}", dir.trim_end_matches('/'), relative)
}

fn split_remote(path: &str) -> (String, String) {
	match path.rsplit_once('/') {
		Some(("", name)) => ("/".to_string(), name.to_string()),
		Some((parent, name)) => (parent.to_string(), name.to_string()),
		None => ("/".to_string(), path.to_string()),
	}
}

// TeraBox allows names Windows does not.
fn safe_name(name: &str) -> String {
	let cleaned: String = name
		.chars()
		.map(|c| {
			if r#"<>:"/\|?*"#.contains(c) || c.is_control() {
				'_'
			} else {
				c
			}
		})
		.collect();
	let trimmed = cleaned.trim_end_matches(['.', ' ']);
	// Windows refuses these names with any extension (CON, NUL.txt, COM1.log).
	let base = trimmed.split('.').next().unwrap_or_default().to_ascii_uppercase();
	let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
		|| (base.len() == 4
			&& (base.starts_with("COM") || base.starts_with("LPT"))
			&& base.as_bytes()[3].is_ascii_digit()
			&& base.as_bytes()[3] != b'0');
	if trimmed.is_empty() {
		"_".to_string()
	} else if reserved {
		format!("_{trimmed}")
	} else {
		trimmed.to_string()
	}
}

// Where a downloaded file goes. A file already there with the same size is taken as this one
// and skipped (None); a different file with the name is never touched, so this one becomes
// "name (1).ext". Names already given out in this job count as taken.
// Picks where a download goes. A file of the same size under the name, or under a numbered copy an
// earlier run made, counts as already downloaded (None). Otherwise the first free name is used, so an
// existing different file is never touched. Windows ignores case in names, so `claimed` does too.
fn free_dest(dest: &Path, size: u64, claimed: &mut HashSet<String>) -> Option<PathBuf> {
	let key = |p: &Path| p.to_string_lossy().to_lowercase();
	let same = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == size);
	let stem = dest
		.file_stem()
		.map(|s| s.to_string_lossy().into_owned())
		.unwrap_or_default();
	let ext = dest
		.extension()
		.map(|e| format!(".{}", e.to_string_lossy()))
		.unwrap_or_default();
	let mut n = 0;
	loop {
		let candidate = if n == 0 {
			dest.to_path_buf()
		} else {
			dest.with_file_name(format!("{stem} ({n}){ext}"))
		};
		if claimed.insert(key(&candidate)) {
			if same(&candidate) {
				return None;
			}
			if !candidate.exists() {
				return Some(candidate);
			}
			// A different file holds this name; try the next one.
		}
		n += 1;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn remote_paths_join_and_split_at_the_root() {
		assert_eq!(join_remote("/", "a/b.pdf"), "/a/b.pdf");
		assert_eq!(join_remote("/Lectures/", "x"), "/Lectures/x");
		assert_eq!(split_remote("/a.pdf"), ("/".to_string(), "a.pdf".to_string()));
		assert_eq!(split_remote("/a/b/c.pdf"), ("/a/b".to_string(), "c.pdf".to_string()));
	}

	#[test]
	fn names_windows_cannot_store_are_made_safe() {
		assert_eq!(safe_name("Lecture: 1?.pdf"), "Lecture_ 1_.pdf");
		assert_eq!(safe_name("notes. "), "notes");
		assert_eq!(safe_name("..."), "_");
		assert_eq!(safe_name("a/b"), "a_b");
	}

	#[test]
	fn a_folder_plan_lists_parents_before_children_and_skips_office_lock_files() {
		let tmp = std::env::temp_dir().join(format!("tern-plan-{}", std::process::id()));
		std::fs::create_dir_all(tmp.join("Term/Sub")).unwrap();
		std::fs::write(tmp.join("Term/a.pdf"), b"12345").unwrap();
		std::fs::write(tmp.join("Term/~$a.pptx"), b"lock").unwrap();
		std::fs::write(tmp.join("Term/Sub/b.m4a"), b"123").unwrap();
		let plan = plan_upload(&tmp.join("Term")).unwrap();
		std::fs::remove_dir_all(&tmp).unwrap();
		assert_eq!(plan.dirs, vec!["Term", "Term/Sub"]);
		let names: Vec<_> = plan.files.iter().map(|f| f.relative.as_str()).collect();
		assert_eq!(names, vec!["Term/a.pdf", "Term/Sub/b.m4a"]);
		assert_eq!(plan.bytes, 8);
	}

	#[test]
	fn windows_reserved_names_are_renamed() {
		assert_eq!(safe_name("CON"), "_CON");
		assert_eq!(safe_name("nul.txt"), "_nul.txt");
		assert_eq!(safe_name("COM1.log"), "_COM1.log");
		assert_eq!(safe_name("COM0.log"), "COM0.log");
		assert_eq!(safe_name("Console.txt"), "Console.txt");
	}

	#[test]
	fn download_names_never_clobber() {
		let dir = std::env::temp_dir().join(format!("tern-free-dest-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let file = dir.join("notes.pdf");
		std::fs::write(&file, b"12345").unwrap();
		let mut claimed = HashSet::new();
		// Same size: taken as already downloaded.
		assert_eq!(free_dest(&file, 5, &mut claimed), None);
		// Different size: a new name, never the existing file.
		assert_eq!(free_dest(&file, 9, &mut claimed), Some(dir.join("notes (1).pdf")));
		// A second file with the same name in one job gets its own name too, whatever its case.
		assert_eq!(
			free_dest(&dir.join("NOTES.pdf"), 9, &mut claimed),
			Some(dir.join("NOTES (2).pdf"))
		);
		// Running the job again finds the copy it made earlier instead of making another one.
		std::fs::write(dir.join("notes (1).pdf"), b"123456789").unwrap();
		assert_eq!(free_dest(&file, 9, &mut HashSet::new()), None);
		std::fs::remove_dir_all(&dir).unwrap();
	}
}
