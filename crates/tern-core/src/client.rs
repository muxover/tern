use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::{COOKIE, HeaderMap, HeaderValue, LOCATION, RANGE, USER_AGENT};
use serde_json::Value;
use url::Url;

use crate::api::{self, Method, Request, TaskState};
use crate::{CheckStep, Credentials, Endpoints, Entry, Error, Quota, TrashItem};

const MAX_REDIRECTS: usize = 10;
// Longest an API call may take, answer included.
const API_TIMEOUT: Duration = Duration::from_secs(60);
// Moving a big folder can take a while; this waits up to two minutes.
// Links last hours; quick look asks for a new one well before that.
const LINK_LIFE: Duration = Duration::from_secs(20 * 60);
const TASK_POLLS: usize = 240;
const TASK_POLL_DELAY: Duration = Duration::from_millis(500);

#[derive(Clone)]
pub struct Client {
	pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
	pub http: reqwest::Client,
	pub endpoints: Endpoints,
	pub api_host: String,
	cookie: HeaderValue,
	user_agent: HeaderValue,
	js_token: String,
	bdstoken: String,
	pub upload_host: tokio::sync::Mutex<Option<Url>>,
	// Download links for quick look, which reads one file in many small steps.
	links: tokio::sync::Mutex<HashMap<u64, (Url, Instant)>>,
}

impl Client {
	pub async fn connect(cred: Credentials) -> Result<Client, Error> {
		Self::connect_with(cred, Endpoints::default()).await
	}

	pub async fn connect_with(cred: Credentials, ep: Endpoints) -> Result<Client, Error> {
		let mut cookie = HeaderValue::from_str(&cred.cookie_header)
			.map_err(|_| Error::bad("sign-in", "the cookie has invalid characters"))?;
		cookie.set_sensitive(true);
		let user_agent = HeaderValue::from_str(&cred.user_agent)
			.map_err(|_| Error::bad("sign-in", "the user agent has invalid characters"))?;
		// Redirects are followed by hand so the cookie can be re-sent to TeraBox's regional hosts.
		// Stalls are caught per transfer (no data moving for a while), not with a fixed request timeout,
		// which would cut off blocks that are simply slow on a slow line.
		let http = reqwest::Client::builder()
			.redirect(reqwest::redirect::Policy::none())
			.connect_timeout(Duration::from_secs(20))
			.tcp_keepalive(Duration::from_secs(30))
			.build()?;

		let main = ep
			.web
			.join(api::MAIN_PAGE)
			.map_err(|_| Error::bad("sign-in", "the web host is not a valid URL"))?;
		let page = async {
			let resp = follow(&http, &cookie, &user_agent, main, HeaderMap::new()).await?;
			let final_url = resp.url().clone();
			let html = resp.error_for_status()?.text().await?;
			Ok::<_, Error>((final_url, html))
		};
		let (final_url, html) = tokio::time::timeout(API_TIMEOUT, page)
			.await
			.map_err(|_| Error::bad("sign-in", "TeraBox did not answer in time"))??;

		if api::is_login_url(&final_url) {
			return Err(Error::SignedOut);
		}
		let tokens = api::extract_tokens(&html);
		let (js_token, bdstoken) = match (tokens.js_token, tokens.bdstoken) {
			(None, None) => return Err(Error::SignedOut),
			(None, Some(_)) => return Err(Error::TokenMissing("jsToken")),
			(Some(_), None) => return Err(Error::TokenMissing("bdstoken")),
			(Some(j), Some(b)) => (j, b),
		};
		let api_host = match tokens.origin {
			Some(origin) => origin,
			None => final_url.origin().ascii_serialization(),
		};

		Ok(Client {
			inner: Arc::new(Inner {
				http,
				endpoints: ep,
				api_host,
				cookie,
				user_agent,
				js_token,
				bdstoken,
				upload_host: tokio::sync::Mutex::new(None),
				links: tokio::sync::Mutex::new(HashMap::new()),
			}),
		})
	}

	// True when both handles share one connection, so a reconnect is not done twice.
	pub fn is_same(&self, other: &Client) -> bool {
		Arc::ptr_eq(&self.inner, &other.inner)
	}

	pub fn api_host(&self) -> &str {
		&self.inner.api_host
	}

	pub async fn quota(&self) -> Result<Quota, Error> {
		let v = self.call(api::quota()).await?;
		api::parse_quota(&v)
	}

	pub async fn list(&self, dir: &str) -> Result<Vec<Entry>, Error> {
		let mut all = Vec::new();
		let mut start = 0;
		loop {
			let v = self.call(api::list(dir, start)).await?;
			let page = api::parse_list(&v)?;
			let count = page.len();
			all.extend(page);
			if count < api::LIST_LIMIT {
				return Ok(all);
			}
			start += count;
		}
	}

	pub async fn create_folder(&self, path: &str) -> Result<Entry, Error> {
		let v = self.call(api::create_folder(path)).await?;
		api::parse_created("create folder", &v, path, true, 0, now_secs())
	}

	// Moves items to TeraBox's Recycle Bin, where they can be restored.
	pub async fn delete(&self, paths: &[String]) -> Result<(), Error> {
		if paths.is_empty() {
			return Ok(());
		}
		self.manage(api::delete(paths)).await
	}

	pub async fn rename(&self, path: &str, new_name: &str) -> Result<(), Error> {
		self.manage(api::rename(path, new_name)).await
	}

	pub async fn move_to(&self, paths: &[String], dest_dir: &str) -> Result<(), Error> {
		if paths.is_empty() {
			return Ok(());
		}
		self.manage(api::move_or_copy("move", paths, dest_dir)).await
	}

	pub async fn copy_to(&self, paths: &[String], dest_dir: &str) -> Result<(), Error> {
		if paths.is_empty() {
			return Ok(());
		}
		self.manage(api::move_or_copy("copy", paths, dest_dir)).await
	}

	// Searches the whole drive by name, up to `limit` results.
	pub async fn search(&self, key: &str, limit: usize) -> Result<Vec<Entry>, Error> {
		let mut all = Vec::new();
		let mut page = 1;
		while all.len() < limit {
			let v = self.call(api::search(key, page)).await?;
			let found = api::parse_list(&v)?;
			let count = found.len();
			all.extend(found);
			if count < api::SEARCH_PAGE {
				break;
			}
			page += 1;
		}
		all.truncate(limit);
		Ok(all)
	}

	pub async fn trash(&self) -> Result<Vec<TrashItem>, Error> {
		let mut all = Vec::new();
		let mut page = 1;
		loop {
			let v = self.call(api::trash_list(page)).await?;
			let found = api::parse_trash(&v)?;
			let count = found.len();
			all.extend(found);
			if count < api::TRASH_PAGE {
				return Ok(all);
			}
			page += 1;
		}
	}

	pub async fn restore(&self, fs_ids: &[u64]) -> Result<(), Error> {
		if fs_ids.is_empty() {
			return Ok(());
		}
		let v = self
			.call(api::trash_action("restore", "/api/recycle/restore", fs_ids))
			.await?;
		self.wait_task("restore", "/share/taskquery", &v).await
	}

	// Removes items from the Recycle Bin for good.
	pub async fn delete_forever(&self, fs_ids: &[u64]) -> Result<(), Error> {
		if fs_ids.is_empty() {
			return Ok(());
		}
		let v = self
			.call(api::trash_action("delete forever", "/api/recycle/delete", fs_ids))
			.await?;
		self.wait_task("delete forever", "/share/taskquery", &v).await
	}

	async fn manage(&self, req: Request) -> Result<(), Error> {
		let call = req.call;
		let v = self.call(req).await?;
		self.wait_task(call, "/api/taskquery", &v).await
	}

	// Long operations answer with a task id; this waits for the task to finish.
	async fn wait_task(&self, call: &'static str, path: &'static str, answer: &Value) -> Result<(), Error> {
		let Some(task) = api::delete_task(answer) else {
			return Ok(());
		};
		for _ in 0..TASK_POLLS {
			let status = self.call(api::task_query(call, path, &task)).await?;
			match api::parse_task(&status) {
				TaskState::Done => return Ok(()),
				TaskState::Failed => {
					return Err(Error::Api {
						call,
						errno: status
							.get("task_errno")
							.or_else(|| status.get("errno"))
							.and_then(api::as_i64)
							.unwrap_or(-1),
						message: format!("the {call} did not finish"),
					});
				}
				// An answer Tern can't read is not taken as success; keep asking until it says done or failed.
				TaskState::Running | TaskState::Unknown => tokio::time::sleep(TASK_POLL_DELAY).await,
			}
		}
		Err(Error::bad(call, "TeraBox did not finish in time"))
	}

	pub async fn check(&self) -> Vec<CheckStep> {
		let mut steps = vec![CheckStep {
			name: "Session".into(),
			ok: true,
			detail: format!("Signed in, using {}", self.api_host()),
		}];

		steps.push(match self.quota().await {
			Ok(q) => step(
				"Storage Quota",
				true,
				format!("{} of {} used", human_bytes(q.used), human_bytes(q.total)),
			),
			Err(e) => step("Storage Quota", false, e.to_string()),
		});

		let root = self.list("/").await;
		let first_file = match &root {
			Ok(entries) => {
				steps.push(step("List Root Folder", true, format!("{} items", entries.len())));
				entries.iter().find(|e| !e.is_dir).cloned()
			}
			Err(e) => {
				steps.push(step("List Root Folder", false, e.to_string()));
				None
			}
		};

		steps.push(match (&root, first_file) {
			(Err(_), _) => step(
				"Download Link",
				false,
				"Skipped because the root folder could not be listed".into(),
			),
			(Ok(_), None) => step("Download Link", true, "No file in the root folder to test with".into()),
			(Ok(_), Some(file)) => match self.download_link(file.fs_id).await {
				// The link itself carries signatures, so only its host is shown.
				Ok(url) => step(
					"Download Link",
					true,
					format!(
						"Got a link for \"{}\" on {}",
						file.name,
						url.host_str().unwrap_or("an unknown host")
					),
				),
				Err(e) => step("Download Link", false, e.to_string()),
			},
		});

		steps.push(match self.locate_upload().await {
			Some(host) => step("Upload Server", true, host.host_str().unwrap_or("unknown").to_string()),
			None => step(
				"Upload Server",
				false,
				format!("TeraBox did not name one; uploads go to {}", self.api_host()),
			),
		});

		let secrets = [&self.inner.js_token, &self.inner.bdstoken];
		let cookie = self.inner.cookie.to_str().unwrap_or_default().to_string();
		for s in &mut steps {
			for secret in secrets.iter().map(|s| s.as_str()).chain([cookie.as_str()]) {
				if !secret.is_empty() && s.detail.contains(secret) {
					s.detail = s.detail.replace(secret, "<redacted>");
				}
			}
		}
		steps
	}

	pub(crate) async fn download_link(&self, fs_id: u64) -> Result<Url, Error> {
		let v = self.call(api::filemetas(fs_id)).await?;
		api::parse_dlink(&v)
	}

	// A preview picture from TeraBox's image servers.
	pub async fn thumbnail(&self, url: &Url) -> Result<bytes::Bytes, Error> {
		let mut req = self
			.inner
			.http
			.get(url.clone())
			.header(USER_AGENT, self.inner.user_agent.clone());
		// The cookie is the account; it never goes over plain http.
		if url.scheme() == "https" && api::is_terabox(url) {
			req = req.header(COOKIE, self.inner.cookie.clone());
		}
		Ok(req
			.timeout(API_TIMEOUT)
			.send()
			.await?
			.error_for_status()?
			.bytes()
			.await?)
	}

	// Bytes `from..to` of a file (to the end without `to`), and the file's full size.
	pub async fn read(&self, fs_id: u64, from: u64, to: Option<u64>) -> Result<(bytes::Bytes, u64), Error> {
		match self.read_once(fs_id, from, to).await {
			Err(Error::Http(_)) => {
				self.inner.links.lock().await.remove(&fs_id);
				self.read_once(fs_id, from, to).await
			}
			other => other,
		}
	}

	async fn read_once(&self, fs_id: u64, from: u64, to: Option<u64>) -> Result<(bytes::Bytes, u64), Error> {
		let known = {
			let links = self.inner.links.lock().await;
			links
				.get(&fs_id)
				.filter(|(_, at)| at.elapsed() < LINK_LIFE)
				.map(|(url, _)| url.clone())
		};
		let link = match known {
			Some(url) => url,
			None => {
				let url = self.download_link(fs_id).await?;
				let mut links = self.inner.links.lock().await;
				links.retain(|_, (_, at)| at.elapsed() < LINK_LIFE);
				links.insert(fs_id, (url.clone(), Instant::now()));
				url
			}
		};
		let work = async {
			let resp = self.fetch(link, from, to).await?.error_for_status()?;
			let ranged = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
			let total = resp
				.headers()
				.get(reqwest::header::CONTENT_RANGE)
				.and_then(|v| v.to_str().ok()?.rsplit('/').next()?.parse().ok());
			if (from > 0 || to.is_some()) && !ranged {
				return Err(Error::bad("preview", "the server ignored the range"));
			}
			let body = resp.bytes().await?;
			let total = total.unwrap_or(from + body.len() as u64);
			Ok((body, total))
		};
		tokio::time::timeout(API_TIMEOUT * 3, work)
			.await
			.map_err(|_| Error::bad("preview", "the connection stalled"))?
	}

	pub(crate) async fn call(&self, req: Request) -> Result<Value, Error> {
		let call = req.call;
		let mut url = Url::parse(&self.inner.api_host)
			.and_then(|base| base.join(req.path))
			.map_err(|_| Error::bad(call, "the API host is not a valid URL"))?;
		{
			let mut q = url.query_pairs_mut();
			for (k, v) in req.query.iter().chain(api::common_query(&self.inner.js_token).iter()) {
				q.append_pair(k, v);
			}
			if req.needs_bdstoken {
				q.append_pair(api::BDSTOKEN_PARAM, &self.inner.bdstoken);
			}
		}
		let builder = match req.method {
			Method::Get => self.inner.http.get(url),
			Method::Post => self.inner.http.post(url),
		};
		let builder = match &req.form {
			Some(form) => builder.form(form),
			None => builder,
		};
		// API answers are small; one that takes longer than this is a hung connection, not a slow one.
		let resp = self.with_session(builder.timeout(API_TIMEOUT)).send().await?;
		read_json(call, resp).await
	}

	pub(crate) fn with_session(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
		builder
			.header(COOKIE, self.inner.cookie.clone())
			.header(USER_AGENT, self.inner.user_agent.clone())
	}

	pub(crate) async fn fetch(
		&self,
		url: Url,
		range_from: u64,
		range_to: Option<u64>,
	) -> Result<reqwest::Response, Error> {
		let mut headers = HeaderMap::new();
		if range_from > 0 || range_to.is_some() {
			// The end of an HTTP range is inclusive; ours is not.
			let to = range_to.map(|t| (t - 1).to_string()).unwrap_or_default();
			let value = HeaderValue::from_str(&format!("bytes={range_from}-{to}"))
				.map_err(|_| Error::bad("download", "invalid range"))?;
			headers.insert(RANGE, value);
		}
		follow(
			&self.inner.http,
			&self.inner.cookie,
			&self.inner.user_agent,
			url,
			headers,
		)
		.await
	}
}

fn human_bytes(n: u64) -> String {
	const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
	let mut v = n as f64;
	let mut i = 0;
	while v >= 1024.0 && i < UNITS.len() - 1 {
		v /= 1024.0;
		i += 1;
	}
	if i == 0 {
		format!("{n} B")
	} else {
		format!("{v:.1} {}", UNITS[i])
	}
}

fn step(name: &str, ok: bool, detail: String) -> CheckStep {
	CheckStep {
		name: name.into(),
		ok,
		detail,
	}
}

pub(crate) fn now_secs() -> i64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
		.unwrap_or(0)
}

async fn follow(
	http: &reqwest::Client,
	cookie: &HeaderValue,
	user_agent: &HeaderValue,
	start: Url,
	extra: HeaderMap,
) -> Result<reqwest::Response, Error> {
	let mut url = start.clone();
	for _ in 0..=MAX_REDIRECTS {
		let mut builder = http
			.get(url.clone())
			.headers(extra.clone())
			.header(USER_AGENT, user_agent.clone());
		if api::may_send_cookie(&start, &url) {
			builder = builder.header(COOKIE, cookie.clone());
		}
		let resp = builder.send().await?;
		if !resp.status().is_redirection() {
			return Ok(resp);
		}
		let Some(location) = resp.headers().get(LOCATION).and_then(|l| l.to_str().ok()) else {
			return Ok(resp);
		};
		url = url
			.join(location)
			.map_err(|_| Error::bad("redirect", "the redirect target is not a valid URL"))?;
		if !matches!(url.scheme(), "http" | "https") {
			return Err(Error::bad("redirect", "the redirect target is not an http link"));
		}
	}
	Err(Error::bad("redirect", "too many redirects"))
}

async fn read_json(call: &'static str, resp: reqwest::Response) -> Result<Value, Error> {
	let status = resp.status();
	if status.is_redirection() {
		// API calls only redirect when the session is gone (to the sign-in page).
		return Err(Error::SignedOut);
	}
	let body = resp.text().await?;
	// A web page with an error status is a busy or broken server (a 502 page), not a lost session.
	if api::looks_like_html(&body) && status.is_success() {
		return Err(Error::SignedOut);
	}
	let v: Value = serde_json::from_str(&body).map_err(|_| {
		if status.is_success() {
			Error::bad(call, "the answer is not JSON")
		} else {
			Error::bad(call, format!("HTTP {}", status.as_u16()))
		}
	})?;
	api::check_errno(call, &v)?;
	Ok(v)
}

pub(crate) async fn read_pcs_json(call: &'static str, resp: reqwest::Response) -> Result<Value, Error> {
	let status = resp.status();
	let body = resp.text().await?;
	// The upload host has no sign-in page of its own; a web page from it is a server problem, retried.
	if api::looks_like_html(&body) {
		return Err(Error::bad(
			call,
			format!("HTTP {}, a web page instead of an answer", status.as_u16()),
		));
	}
	serde_json::from_str(&body).map_err(|_| {
		if status.is_success() {
			Error::bad(call, "the answer is not JSON")
		} else {
			Error::bad(call, format!("HTTP {}", status.as_u16()))
		}
	})
}
