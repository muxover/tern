use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tern_core::{Cancel, Client, Entry, Error, Progress, Uploaded};
use tokio::sync::mpsc;

pub const FILE: &str = "queue.json";
// A job that ran this long is worth a notification when it ends.
const BIG_JOB: Duration = Duration::from_secs(30);
// How long quitting waits for transfers to write down where they stopped.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(4);
const SAVE_DELAY: Duration = Duration::from_millis(300);
// Finished transfers leave the list on their own after this; failed ones stay until dealt with.
const KEEP_DONE: Duration = Duration::from_secs(60);
// Failed files get one more pass at the end of a job, after the line has had a moment.
const RETRY_PAUSE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
	Upload,
	Download,
}

// What to do with files whose name is taken by a different file on TeraBox.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Clash {
	Skip,
	Keep,
	Replace,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
	Queued,
	Preparing,
	Running,
	Done,
	Failed,
	Cancelled,
	Paused,
	// Waiting for the person to choose what happens to names already taken.
	Asking,
}

impl JobState {
	fn busy(self) -> bool {
		matches!(self, JobState::Preparing | JobState::Running | JobState::Asking)
	}
}

#[derive(Clone, Serialize, Deserialize)]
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
	clashes: u32,
	clash_name: Option<String>,
}

impl Job {
	fn new(direction: Direction, name: String, destination: String) -> Self {
		Job {
			id: 0,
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
			clashes: 0,
			clash_name: None,
		}
	}
}

#[derive(Clone, Serialize, Deserialize)]
enum Work {
	Upload { local: PathBuf, remote_dir: String },
	Download { entry: Box<Entry>, local_dir: PathBuf },
}

// What a job has to remember between runs, and between one start of Tern and the next.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Memory {
	// The answer about taken names, so it is asked once per job.
	clash: Option<Clash>,
	// Files sent under a new name. Their own name still looks taken, so without this they would go twice.
	landed: Vec<String>,
	// Downloads begun and not finished, so Cancel can clear their part files.
	parts: Vec<(PathBuf, u64)>,
	// Replacements whose new copy has arrived under a spare name (target path, id of the new copy), so
	// one that was cut short is finished later instead of sent again.
	#[serde(default)]
	swaps: Vec<(String, u64)>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
	job: Job,
	work: Work,
	memory: Memory,
}

struct Slot {
	job: Job,
	memory: Memory,
	// Loaded from the last run and waiting for the session.
	held: bool,
	cancel: Cancel,
	// Kept so a failed job can run again; finished files are skipped on the second run.
	work: Work,
	// Set on sign-out: the job belongs to the old account and leaves as soon as it stops.
	orphan: bool,
	// Set by Pause: the job stops like a cancel but waits to be resumed.
	pausing: bool,
	// Set while quitting: the job stops and goes back to the queue.
	resting: bool,
}

#[derive(Default)]
struct Inner {
	slots: Mutex<Vec<Slot>>,
	next_id: AtomicU64,
	uploads: OnceLock<mpsc::UnboundedSender<u64>>,
	downloads: OnceLock<mpsc::UnboundedSender<u64>>,
	last_emit: Mutex<Option<Instant>>,
	saving: AtomicBool,
	// Set while quitting: the queue on disk is final.
	frozen: AtomicBool,
	disk: Mutex<()>,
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
				Job::new(Direction::Upload, name, remote_dir.clone()),
				Work::Upload {
					local,
					remote_dir: remote_dir.clone(),
				},
				Memory::default(),
			);
		}
	}

	pub async fn download(&self, app: &AppHandle, entries: Vec<Entry>, local_dir: PathBuf) {
		let destination = local_dir.display().to_string();
		for entry in entries {
			let name = entry.name.clone();
			self.push(
				app,
				Job::new(Direction::Download, name, destination.clone()),
				Work::Download {
					entry: Box::new(entry),
					local_dir: local_dir.clone(),
				},
				Memory::default(),
			);
		}
	}

	pub async fn snapshot(&self) -> Vec<Job> {
		self.slots().iter().map(|s| s.job.clone()).collect()
	}

	// Jobs that are running or about to.
	pub fn active(&self) -> usize {
		self.slots()
			.iter()
			.filter(|s| s.job.state.busy() || (s.job.state == JobState::Queued && !s.held))
			.count()
	}

	// Brings back the queue of the last run. Nothing starts until `release`.
	pub fn load(&self, app: &AppHandle) {
		let saved = crate::store::file(app, FILE)
			.map_err(|e| e.to_string())
			.and_then(|p| crate::store::load::<Vec<Saved>>(&p).map_err(|e| e.to_string()));
		let saved = match saved {
			Ok(s) => s.unwrap_or_default(),
			Err(e) => {
				eprintln!("Tern: could not read the saved transfers: {e}");
				return;
			}
		};
		let mut slots = self.slots();
		for Saved { mut job, work, memory } in saved {
			// It runs again from the start, so the counts of the last run must not add up with the new ones.
			if job.state == JobState::Queued {
				job = Job::new(job.direction, job.name, job.destination);
			}
			job.id = self.inner.next_id.fetch_add(1, Ordering::SeqCst) + 1;
			slots.push(Slot {
				job,
				memory,
				held: true,
				cancel: Cancel::default(),
				work,
				orphan: false,
				pausing: false,
				resting: false,
			});
		}
	}

	// The session is up. After a fresh sign-in the account may be a different one, so saved jobs wait
	// for Resume instead of starting by themselves.
	pub fn release(&self, app: &AppHandle, same_account: bool) {
		let mut ready = Vec::new();
		for slot in self.slots().iter_mut().filter(|s| s.held) {
			slot.held = false;
			if slot.job.state == JobState::Queued {
				if same_account {
					ready.push((slot.job.id, slot.job.direction));
				} else {
					slot.job.state = JobState::Paused;
				}
			}
		}
		for (id, direction) in ready {
			self.send(app, id, direction);
		}
		self.emit(app, true);
	}

	pub fn resolve(&self, app: &AppHandle, id: u64, clash: Clash) {
		if let Some(slot) = self.slots().iter_mut().find(|s| s.job.id == id) {
			slot.memory.clash = Some(clash);
		}
		self.emit(app, true);
	}

	// Saves the queue, then stops everything in a way that can continue.
	pub async fn shut_down(&self, app: &AppHandle) {
		self.save_now(app);
		self.inner.frozen.store(true, Ordering::SeqCst);
		for slot in self.slots().iter_mut().filter(|s| s.job.state.busy()) {
			slot.resting = true;
			slot.cancel.cancel();
		}
		let start = Instant::now();
		while start.elapsed() < SHUTDOWN_WAIT && self.slots().iter().any(|s| s.job.state.busy()) {
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
		// What finished while stopping has to be known next time, or it would be sent again.
		self.write(app);
	}

	// Undoes `shut_down` when Tern stays open after all.
	pub fn wake(&self, app: &AppHandle) {
		self.inner.frozen.store(false, Ordering::SeqCst);
		let ready: Vec<_> = self
			.slots()
			.iter()
			.filter(|s| s.job.state == JobState::Queued && !s.held)
			.map(|s| (s.job.id, s.job.direction))
			.collect();
		for (id, direction) in ready {
			self.send(app, id, direction);
		}
		self.emit(app, true);
	}

	fn save_soon(&self, app: &AppHandle) {
		if self.inner.saving.swap(true, Ordering::SeqCst) {
			return;
		}
		let (this, app) = (self.clone(), app.clone());
		tauri::async_runtime::spawn(async move {
			tokio::time::sleep(SAVE_DELAY).await;
			this.inner.saving.store(false, Ordering::SeqCst);
			this.save_now(&app);
		});
	}

	fn save_now(&self, app: &AppHandle) {
		if !self.inner.frozen.load(Ordering::SeqCst) {
			self.write(app);
		}
	}

	fn write(&self, app: &AppHandle) {
		let _turn = self.inner.disk.lock().unwrap_or_else(|p| p.into_inner());
		let queue: Vec<Saved> = self.slots().iter().filter_map(to_save).collect();
		let result = crate::store::file(app, FILE)
			.map_err(|e| e.to_string())
			.and_then(|p| crate::store::save(&p, &queue).map_err(|e| e.to_string()));
		if let Err(e) = result {
			eprintln!("Tern: could not save the transfers: {e}");
		}
	}

	pub async fn cancel(&self, app: &AppHandle, id: u64) {
		let mut parts = Vec::new();
		if let Some(slot) = self.slots().iter_mut().find(|s| s.job.id == id) {
			slot.cancel.cancel();
			slot.pausing = false;
			if matches!(slot.job.state, JobState::Queued | JobState::Paused) {
				slot.job.state = JobState::Cancelled;
				parts = std::mem::take(&mut slot.memory.parts);
			}
		}
		self.remove_parts(parts).await;
		self.emit(app, true);
	}

	// Stops a job so it can be resumed later. Files that finished stay finished; a download picks up
	// inside the file it was on, an upload sends that file again.
	pub async fn pause(&self, app: &AppHandle, id: u64) {
		if let Some(slot) = self.slots().iter_mut().find(|s| s.job.id == id) {
			match slot.job.state {
				JobState::Queued => slot.job.state = JobState::Paused,
				JobState::Preparing | JobState::Running | JobState::Asking => {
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
		let old = {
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
		self.push(
			app,
			Job::new(old.job.direction, old.job.name, old.job.destination),
			old.work,
			old.memory,
		);
	}

	// Signing out stops everything and forgets it all. A transfer still running is hidden now
	// and dropped the moment it stops, so nothing of the old account can run again.
	pub async fn cancel_all(&self, app: &AppHandle) {
		let mut parts = Vec::new();
		{
			let mut slots = self.slots();
			for slot in slots.iter_mut() {
				slot.cancel.cancel();
				slot.orphan = true;
				slot.pausing = false;
				if !slot.job.state.busy() {
					parts.append(&mut slot.memory.parts);
				}
			}
			slots.retain(|s| s.job.state.busy());
		}
		self.remove_parts(parts).await;
		self.emit(app, true);
	}

	pub async fn clear_finished(&self, app: &AppHandle) {
		let mut parts = Vec::new();
		self.slots().retain_mut(|s| {
			let keep = !matches!(s.job.state, JobState::Done | JobState::Failed | JobState::Cancelled);
			if !keep {
				parts.append(&mut s.memory.parts);
			}
			keep
		});
		self.remove_parts(parts).await;
		self.emit(app, true);
	}

	// Another download of the same file to the same place goes on in the same part, so that one stays.
	async fn remove_parts(&self, mut parts: Vec<(PathBuf, u64)>) {
		parts.retain(|p| !self.slots().iter().any(|s| s.memory.parts.contains(p)));
		for (dest, fs_id) in parts {
			if let Err(e) = tern_core::remove_part(&dest, fs_id).await {
				eprintln!("Tern: could not remove the part of {}: {e}", dest.display());
			}
		}
	}

	fn push(&self, app: &AppHandle, mut job: Job, work: Work, memory: Memory) {
		let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst) + 1;
		job.id = id;
		let direction = job.direction;
		self.slots().push(Slot {
			job,
			memory,
			held: false,
			cancel: Cancel::default(),
			work,
			orphan: false,
			pausing: false,
			resting: false,
		});
		self.send(app, id, direction);
		self.emit(app, true);
	}

	// Uploads and downloads have their own lane, so one never waits for the other.
	fn send(&self, app: &AppHandle, id: u64, direction: Direction) {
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
	}

	fn start_worker(&self, app: AppHandle) -> mpsc::UnboundedSender<u64> {
		let (tx, mut rx) = mpsc::unbounded_channel::<u64>();
		let this = self.clone();
		tauri::async_runtime::spawn(async move {
			while let Some(id) = rx.recv().await {
				this.run(&app, id).await;
				crate::desktop::settled(&app);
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
			// While quitting, what waits stays waiting.
			if slot.job.state != JobState::Queued || self.inner.frozen.load(Ordering::SeqCst) {
				return;
			}
			slot.job.state = JobState::Preparing;
			(slot.work.clone(), slot.cancel.clone())
		};
		self.emit(app, true);
		let started = Instant::now();
		let result = self.work(app, id, &work, &cancel).await;
		self.finish(app, id, result);
		let (state, name, parts) = {
			let mut slots = self.slots();
			match slots.iter_mut().find(|s| s.job.id == id) {
				Some(s) => {
					let parts = if s.job.state == JobState::Cancelled || s.orphan {
						std::mem::take(&mut s.memory.parts)
					} else {
						Vec::new()
					};
					(s.job.state, s.job.name.clone(), parts)
				}
				None => return,
			}
		};
		self.remove_parts(parts).await;
		self.slots().retain(|s| !(s.job.id == id && s.orphan));
		self.save_soon(app);
		if state == JobState::Done {
			let (this, app) = (self.clone(), app.clone());
			tauri::async_runtime::spawn(async move {
				tokio::time::sleep(KEEP_DONE).await;
				this.slots().retain(|s| s.job.id != id || s.job.state != JobState::Done);
				this.emit(&app, true);
			});
		}
		let unseen = state == JobState::Failed && crate::desktop::hidden(app);
		if unseen || (started.elapsed() >= BIG_JOB && !crate::desktop::in_front(app)) {
			let title = match (state, &work) {
				(JobState::Done, Work::Upload { .. }) => Some("Upload finished"),
				(JobState::Done, Work::Download { .. }) => Some("Download finished"),
				(JobState::Failed, Work::Upload { .. }) => Some("Upload needs a look"),
				(JobState::Failed, Work::Download { .. }) => Some("Download needs a look"),
				_ => None,
			};
			if let Some(title) = title {
				crate::desktop::notify(app, title, &name);
			}
		}
	}

	// A signed-out answer mid-job reconnects and runs the job again; what already arrived is skipped.
	async fn work(&self, app: &AppHandle, id: u64, work: &Work, cancel: &Cancel) -> Result<(), Error> {
		let session = &app.state::<crate::AppState>().session;
		let mut client = session.client().await.ok_or(Error::SignedOut)?;
		let mut reconnects = 0;
		let mut verified = false;
		loop {
			let ctx = Ctx {
				transfers: self,
				app,
				id,
				client: &client,
				cancel,
				done: AtomicI64::new(0),
				swapping: AtomicUsize::new(0),
			};
			let result = match work {
				Work::Upload { local, remote_dir } => ctx.upload(local, remote_dir).await,
				Work::Download { entry, local_dir } => ctx.download(entry, local_dir).await,
			};
			let Err(e) = &result else { return result };
			// "Need verify" is usually a stale token. Fresh ones get one try; after that it is a captcha
			// only the person can solve, and more requests would not help.
			let again = match e {
				Error::Verify => !std::mem::replace(&mut verified, true),
				e => crate::session::is_session_error(e) && reconnects < MAX_RECONNECTS,
			};
			if !again {
				return result;
			}
			let Some(fresh) = session.recover(&client, e).await else {
				return result;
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
		}
	}

	fn finish(&self, app: &AppHandle, id: u64, result: Result<(), Error>) {
		if matches!(result, Err(Error::Cancelled)) && self.rest(id) {
			self.emit(app, true);
			return;
		}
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

	// Puts a job that was stopped by quitting back in the queue. False if it stopped for another reason.
	fn rest(&self, id: u64) -> bool {
		let mut slots = self.slots();
		let Some(slot) = slots
			.iter_mut()
			.find(|s| s.job.id == id && s.resting && !s.pausing && !s.orphan)
		else {
			return false;
		};
		let old = &slot.job;
		let mut job = Job::new(old.direction, old.name.clone(), old.destination.clone());
		job.id = id;
		slot.job = job;
		slot.resting = false;
		slot.cancel = Cancel::default();
		true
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
		if force {
			self.save_soon(app);
			let n = self.active();
			let tip = if n == 1 {
				"Tern: 1 transfer".to_string()
			} else {
				format!("Tern: {n} transfers")
			};
			crate::desktop::set_busy(app, n > 0, &tip);
		}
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
				errno: 2 | 31023 | 31024 | 31064 | 31208 | 31233,
				..
			}
	)
}

fn fatal(e: &Error) -> bool {
	matches!(
		e,
		Error::Cancelled | Error::SignedOut | Error::TokenMissing(_) | Error::Verify
	)
}

fn replace_failed(message: String) -> Error {
	Error::Api {
		call: "replace",
		errno: -1,
		message,
	}
}

struct Ctx<'a> {
	transfers: &'a Transfers,
	app: &'a AppHandle,
	id: u64,
	client: &'a Client,
	cancel: &'a Cancel,
	// Bytes counted for the whole job; files report their own progress into it.
	done: AtomicI64,
	// Replacements between "the new copy arrived" and "it has its name"; these are never cut off.
	swapping: AtomicUsize,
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

	fn memory<T>(&self, f: impl FnOnce(&mut Memory) -> T) -> Option<T> {
		let mut slots = self.transfers.slots();
		slots.iter_mut().find(|s| s.job.id == self.id).map(|s| f(&mut s.memory))
	}

	fn at_once(&self) -> usize {
		self.app.state::<crate::AppState>().settings().at_once()
	}

	// Holds the job until the person has chosen what to do with `count` taken names.
	async fn ask(&self, count: usize, name: &str) -> Result<Clash, Error> {
		if let Some(clash) = self.memory(|m| m.clash).flatten() {
			return Ok(clash);
		}
		self.transfers.update(self.id, |j| {
			j.state = JobState::Asking;
			j.clashes = count as u32;
			j.clash_name = Some(name.to_string());
		});
		self.transfers.emit(self.app, true);
		if crate::desktop::hidden(self.app) {
			crate::desktop::show(self.app);
		}
		loop {
			self.check_cancel()?;
			if let Some(clash) = self.memory(|m| m.clash).flatten() {
				self.transfers.update(self.id, |j| j.state = JobState::Running);
				self.transfers.emit(self.app, true);
				return Ok(clash);
			}
			tokio::time::sleep(Duration::from_millis(150)).await;
		}
	}

	fn count_failed(&self, path: &Path, e: &Error) {
		let msg = format!("{}: {}", file_name(path), friendly(e));
		self.set(|j| {
			j.failed += 1;
			j.error.get_or_insert(msg);
			j.files_done += 1;
		});
	}

	fn count_skipped(&self, size: u64) {
		self.done.fetch_add(size as i64, Ordering::SeqCst);
		self.set(|j| {
			j.skipped += 1;
			j.skipped_bytes += size;
			j.files_done += 1;
			j.done = self.done.load(Ordering::SeqCst).max(0) as u64;
		});
	}

	// The new copy is on TeraBox under a spare name. Only now does the old one go to the Trash and the
	// new one take its name, so there is never a moment without a good copy.
	async fn replace(&self, new_id: u64, target: &str, old: Option<&Entry>) -> Result<(), Error> {
		let swap = (target.to_string(), new_id);
		self.memory(|m| {
			if !m.swaps.contains(&swap) {
				m.swaps.push(swap.clone());
			}
		});
		self.transfers.save_soon(self.app);
		self.swapping.fetch_add(1, Ordering::SeqCst);
		let result = self.replace_with_retries(new_id, target, old).await;
		self.swapping.fetch_sub(1, Ordering::SeqCst);
		if result.is_ok() {
			self.memory(|m| m.swaps.retain(|s| s != &swap));
			self.transfers.save_soon(self.app);
		}
		result
	}

	async fn replace_with_retries(&self, new_id: u64, target: &str, old: Option<&Entry>) -> Result<(), Error> {
		let mut tries = 0;
		loop {
			// The spare name, once the old file is out of the way.
			let mut spare = None;
			match self.replace_once(new_id, target, old, &mut spare).await {
				Ok(()) => return Ok(()),
				Err(e) if fatal(&e) => return Err(e),
				Err(e) if tries == 2 => {
					return Err(replace_failed(match spare {
						Some(name) => {
							format!(
								"The old file is in Trash and the new one is called \"{name}\". Press Retry to finish. ({e})"
							)
						}
						None => format!("Both files were kept. Press Retry to try again. ({e})"),
					}));
				}
				Err(_) => {
					tries += 1;
					tokio::time::sleep(RETRY_PAUSE).await;
				}
			}
		}
	}

	async fn replace_once(
		&self,
		new_id: u64,
		target: &str,
		old: Option<&Entry>,
		spare: &mut Option<String>,
	) -> Result<(), Error> {
		let (parent, name) = split_remote(target);
		let now = self.client.list(&parent).await?;
		let Some(sent) = now.iter().find(|e| e.fs_id == new_id) else {
			return Err(replace_failed("The new copy is not in the folder yet.".into()));
		};
		if sent.name == name {
			return Ok(());
		}
		if let Some(old) = old
			&& now.iter().any(|e| e.fs_id == old.fs_id && e.path == old.path)
		{
			self.client.delete(std::slice::from_ref(&old.path)).await?;
		}
		*spare = Some(sent.name.clone());
		self.client.rename(&sent.path, &name).await
	}

	// Finishes a replacement that an earlier run left halfway. False when the file has to be sent.
	async fn finish_swap(&self, target: &str, size: u64, siblings: &[Entry]) -> Result<bool, Error> {
		let Some(new_id) = self
			.memory(|m| m.swaps.iter().find(|(t, _)| t == target).map(|(_, id)| *id))
			.flatten()
		else {
			return Ok(false);
		};
		if !siblings.iter().any(|e| e.fs_id == new_id && e.size == size) {
			self.memory(|m| m.swaps.retain(|(t, _)| t != target));
			return Ok(false);
		}
		let old = siblings
			.iter()
			.find(|e| !e.is_dir && e.path == target && e.fs_id != new_id);
		self.replace(new_id, target, old).await?;
		Ok(true)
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
			let siblings = self.listing(&mut listings, &parent).await?;
			match self.finish_swap(&remote_path, file.size, siblings).await {
				Ok(false) => {}
				Ok(true) => {
					self.count_skipped(file.size);
					continue;
				}
				Err(e) if fatal(&e) => return Err(e),
				Err(e) => {
					self.count_failed(&file.path, &e);
					continue;
				}
			}
			let there = siblings.iter().find(|e| !e.is_dir && e.name == name).cloned();
			let landed = self.memory(|m| m.landed.contains(&remote_path)).unwrap_or(false);
			if landed || there.as_ref().is_some_and(|e| e.size == file.size) {
				self.count_skipped(file.size);
			} else {
				todo.push(Send {
					file,
					remote_path,
					parent,
					old: there,
				});
			}
		}

		// A different file has the name: that is the person's call, asked once for the whole job.
		let taken: Vec<&Entry> = todo.iter().filter_map(|t| t.old.as_ref()).collect();
		let clash = match taken.first() {
			Some(first) => self.ask(taken.len(), &first.name).await?,
			None => Clash::Keep,
		};
		if clash == Clash::Skip {
			todo.retain(|t| {
				if t.old.is_some() {
					self.count_skipped(t.file.size);
				}
				t.old.is_none()
			});
		}

		let mut failed = self.send_files(&todo, clash).await?;
		if !failed.is_empty() {
			self.set(|j| j.retrying = true);
			tokio::select! {
				() = tokio::time::sleep(RETRY_PAUSE) => {}
				() = wait_cancel(self.cancel) => return Err(Error::Cancelled),
			}
			let again: Vec<_> = todo
				.iter()
				.filter(|t| failed.iter().any(|(p, _)| p == &t.file.path))
				.cloned()
				.collect();
			failed = self.send_files(&again, clash).await?;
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

	async fn send_one<'f>(&self, item: &'f Send<'f>, clash: Clash) -> (&'f PlannedFile, &'f String, Result<(), Error>) {
		let Send {
			file,
			remote_path,
			parent,
			old,
		} = item;
		if self.cancel.is_cancelled() {
			return (file, parent, Err(Error::Cancelled));
		}
		let reporter = Reporter {
			ctx: self,
			last: AtomicI64::new(0),
		};
		let sent = self
			.client
			.upload(&file.path, remote_path, &reporter, self.cancel)
			.await;
		let result = match (sent, old) {
			(Err(e), _) => Err(e),
			(Ok(Uploaded::Sent(new) | Uploaded::AlreadyOnServer(Some(new))), Some(old)) if clash == Clash::Replace => {
				self.replace(new.fs_id, remote_path, Some(old)).await
			}
			(Ok(Uploaded::AlreadyOnServer(None)), Some(_)) if clash == Clash::Replace => Err(replace_failed(
				"TeraBox did not say where the new copy is, so both files were kept.".into(),
			)),
			(Ok(_), Some(_)) => {
				self.memory(|m| m.landed.push(remote_path.clone()));
				self.transfers.save_soon(self.app);
				Ok(())
			}
			(Ok(_), None) => Ok(()),
		};
		reporter.settle(if result.is_ok() { file.size } else { 0 });
		(file, parent, result)
	}

	// Sends files a few at a time; returns the ones that failed for a reason worth retrying later.
	async fn send_files(&self, files: &[Send<'_>], clash: Clash) -> Result<Vec<(PathBuf, Error)>, Error> {
		let mut queue = files.iter();
		let mut results = FuturesUnordered::new();
		for item in queue.by_ref().take(self.at_once()) {
			results.push(self.send_one(item, clash));
		}
		let mut failed = Vec::new();
		while let Some((file, parent, result)) = results.next().await {
			match result {
				Ok(()) => {
					self.set(|j| j.files_done += 1);
					// Lets an open folder show the new file right away.
					if let Err(e) = self.app.emit("landed", Landed { dir: parent.clone() }) {
						eprintln!("could not send landed event: {e}");
					}
				}
				Err(e) if fatal(&e) => {
					// After a cancel the others stop by themselves; a replacement under way always gets to its end.
					loop {
						let wait = matches!(e, Error::Cancelled) || self.swapping.load(Ordering::SeqCst) > 0;
						if !wait || results.next().await.is_none() {
							break;
						}
					}
					return Err(e);
				}
				// Counted as failed only once the retry pass has had its go.
				Err(e) if retryable(&e) => failed.push((file.path.clone(), e)),
				Err(e) => self.count_failed(&file.path, &e),
			}
			if let Some(item) = queue.next() {
				results.push(self.send_one(item, clash));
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

		// Names are settled before anything is fetched, so files running side by side can't pick the same one.
		let mut claimed = HashSet::new();
		let files: Vec<(Entry, Option<PathBuf>)> = files
			.into_iter()
			.map(|(e, dest)| {
				let dest = free_dest(&dest, e.size, &mut claimed);
				(e, dest)
			})
			.collect();
		let mut queue = files.iter();
		let mut results = FuturesUnordered::new();
		for (file, dest) in queue.by_ref().take(self.at_once()) {
			results.push(self.fetch_one(file, dest.as_deref()));
		}
		while let Some((file, outcome)) = results.next().await {
			match outcome {
				Ok(true) => {}
				Ok(false) => self.set(|j| {
					j.skipped += 1;
					j.skipped_bytes += file.size;
				}),
				Err(e) if fatal(&e) => {
					// The others are stopping too; let them note how far they got.
					if matches!(e, Error::Cancelled) {
						while results.next().await.is_some() {}
					}
					return Err(e);
				}
				Err(e) => {
					let msg = format!("{}: {}", file.name, friendly(&e));
					self.set(|j| {
						j.failed += 1;
						j.error.get_or_insert(msg);
					});
				}
			}
			self.set(|j| j.files_done += 1);
			if let Some((file, dest)) = queue.next() {
				results.push(self.fetch_one(file, dest.as_deref()));
			}
		}
		Ok(())
	}

	// False when the file was already there.
	async fn fetch_one<'f>(&self, file: &'f Entry, dest: Option<&Path>) -> (&'f Entry, Result<bool, Error>) {
		let reporter = Reporter {
			ctx: self,
			last: AtomicI64::new(0),
		};
		let Some(dest) = dest else {
			reporter.settle(file.size);
			return (file, Ok(false));
		};
		let part = (dest.to_path_buf(), file.fs_id);
		self.memory(|m| {
			if !m.parts.contains(&part) {
				m.parts.push(part.clone());
			}
		});
		self.transfers.save_soon(self.app);
		let result = match self.client.download(file, dest, &reporter, self.cancel).await {
			Ok(()) => Ok(true),
			Err(Error::Exists(_)) => Ok(false),
			Err(e) => Err(e),
		};
		if result.is_ok() {
			self.memory(|m| m.parts.retain(|p| p != &part));
			reporter.settle(file.size);
		} else if !matches!(result, Err(Error::Cancelled)) {
			reporter.settle(0);
		}
		(file, result)
	}
}

#[derive(Clone)]
struct Send<'a> {
	file: &'a PlannedFile,
	remote_path: String,
	parent: String,
	// The different file already under this name.
	old: Option<Entry>,
}

// Finished and cancelled jobs are not kept; one that was running starts again next time.
fn to_save(slot: &Slot) -> Option<Saved> {
	if slot.orphan || matches!(slot.job.state, JobState::Done | JobState::Cancelled) {
		return None;
	}
	let mut job = slot.job.clone();
	if job.state.busy() {
		job.state = if slot.pausing {
			JobState::Paused
		} else {
			JobState::Queued
		};
	}
	Some(Saved {
		job,
		work: slot.work.clone(),
		memory: slot.memory.clone(),
	})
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
