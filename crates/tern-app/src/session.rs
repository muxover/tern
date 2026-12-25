use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use serde::Serialize;
use tauri::webview::{NewWindowResponse, PageLoadEvent, PageLoadPayload};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tern_core::{Client, Credentials, Endpoints, Error};
use tokio::sync::Mutex;

// The sign-in window and every API call must present the same browser, or TeraBox drops the session.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
	Chrome/142.0.0.0 Safari/537.36 Edg/142.0.0.0";
const SIGN_IN_URL: &str = "https://www.terabox.com/login";
// TeraBox moves accounts between these; the cookies live on whichever one signed you in.
const COOKIE_ORIGINS: [&str; 6] = [
	"https://www.terabox.com",
	"https://www.1024terabox.com",
	"https://www.1024tera.com",
	"https://www.terabox.app",
	"https://www.teraboxapp.com",
	"https://dm.terabox.com",
];
const HOST_MARKS: [&str; 3] = ["terabox", "1024tera", "teraboxapp"];
const SIGN_IN_LABEL: &str = "signin";
static POPUPS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionEvent {
	signed_in: bool,
	error: Option<String>,
}

pub struct Session {
	app: AppHandle,
	client: Mutex<Option<Client>>,
	restored: AtomicBool,
	capturing: AtomicBool,
	last_error: Mutex<Option<String>>,
	// One reconnect at a time; jobs that hit the same lost session wait for it and share the result.
	reconnecting: Mutex<()>,
	// Goes up on every sign-out, so a connect that was already under way cannot bring the old account back.
	epoch: AtomicU64,
	// The saved session could not be checked because TeraBox was out of reach (offline at start).
	unreachable: AtomicBool,
}

impl Session {
	pub fn new(app: AppHandle) -> Self {
		Self {
			app,
			client: Mutex::new(None),
			restored: AtomicBool::new(false),
			capturing: AtomicBool::new(false),
			last_error: Mutex::new(None),
			reconnecting: Mutex::new(()),
			epoch: AtomicU64::new(0),
			unreachable: AtomicBool::new(false),
		}
	}

	pub async fn client(&self) -> Option<Client> {
		self.client.lock().await.clone()
	}

	pub async fn last_error(&self) -> Option<String> {
		self.last_error.lock().await.clone()
	}

	// The WebView2 profile keeps TeraBox's cookies between runs (encrypted by Windows, like Edge's),
	// so a returning user is signed in without Tern storing anything itself.
	pub async fn client_or_restore(&self) -> Option<Client> {
		if let Some(c) = self.client().await {
			return Some(c);
		}
		if self.restored.swap(true, Ordering::SeqCst) {
			return None;
		}
		let window = self.app.get_webview_window("main")?;
		let cookies = read_cookies(&window);
		if !cookies.contains("ndus=") {
			return None;
		}
		match self.connect(cookies).await {
			Ok(c) => {
				self.app.state::<crate::AppState>().transfers.release(&self.app, true);
				Some(c)
			}
			Err(e) => {
				eprintln!("Tern: the saved session could not connect: {e}");
				// Offline at startup is not signed out: try again on the next status check.
				if !is_session_error(&e) {
					self.restored.store(false, Ordering::SeqCst);
					self.unreachable.store(true, Ordering::SeqCst);
				}
				None
			}
		}
	}

	// Runs one TeraBox call. If TeraBox says the session is gone, Tern reconnects with the cookies it
	// already has and tries once more, so a stale token or one odd answer does not sign anyone out.
	pub async fn call<T, F, Fut>(&self, f: F) -> Result<T, String>
	where
		F: Fn(Client) -> Fut,
		Fut: std::future::Future<Output = Result<T, Error>>,
	{
		let client = self.require().await?;
		match f(client.clone()).await {
			Ok(v) => Ok(v),
			Err(e) if is_session_error(&e) || matches!(e, Error::Verify) => match self.recover(&client, &e).await {
				Some(fresh) => f(fresh).await.map_err(|e| crate::errors::plain(&e)),
				None => Err(crate::errors::plain(&e)),
			},
			Err(e) => Err(crate::errors::plain(&e)),
		}
	}

	// Called when `stale` got a signed-out answer. Returns a working client if the account is still
	// signed in; signs out only when TeraBox confirms it.
	pub async fn recover(&self, stale: &Client, cause: &Error) -> Option<Client> {
		let _turn = self.reconnecting.lock().await;
		match self.client().await {
			// Another call already reconnected while this one waited.
			Some(current) if !current.is_same(stale) => return Some(current),
			// Signed out in the meantime (or by the user).
			None => return None,
			Some(_) => {}
		}
		let window = self.app.get_webview_window("main")?;
		let cookies = read_cookies(&window);
		if !cookies.contains("ndus=") {
			self.drop_session(cause).await;
			return None;
		}
		match self.connect(cookies).await {
			Ok(fresh) => {
				eprintln!("Tern: reconnected after: {cause}");
				Some(fresh)
			}
			Err(e) if is_session_error(&e) => {
				self.drop_session(&e).await;
				None
			}
			// Could not reach TeraBox to check: keep the session, the caller reports the failure.
			Err(e) => {
				eprintln!("Tern: could not check the session: {e}");
				None
			}
		}
	}

	async fn drop_session(&self, e: &Error) {
		*self.client.lock().await = None;
		let said = crate::errors::plain(e);
		*self.last_error.lock().await = Some(said.clone());
		self.notify(false, Some(said));
	}

	// True while the saved session is waiting for TeraBox to be reachable again.
	pub fn unreachable(&self) -> bool {
		self.unreachable.load(Ordering::SeqCst)
	}

	pub async fn require(&self) -> Result<Client, String> {
		self.client().await.ok_or_else(|| Error::SignedOut.to_string())
	}

	pub async fn sign_out(&self, app: &AppHandle) -> tauri::Result<()> {
		self.epoch.fetch_add(1, Ordering::SeqCst);
		self.unreachable.store(false, Ordering::SeqCst);
		*self.client.lock().await = None;
		*self.last_error.lock().await = None;
		for (label, w) in app.webview_windows() {
			if label.starts_with(SIGN_IN_LABEL) {
				// Closing can fail if the user already closed it; nothing to do then.
				let _ = w.close();
			}
		}
		if let Some(window) = app.get_webview_window("main") {
			window.clear_all_browsing_data()?;
		}
		self.notify(false, None);
		Ok(())
	}

	async fn connect(&self, cookie_header: String) -> Result<Client, Error> {
		let cred = Credentials {
			cookie_header,
			user_agent: USER_AGENT.to_string(),
		};
		let epoch = self.epoch.load(Ordering::SeqCst);
		match Client::connect_with(cred, endpoints()).await {
			Ok(client) => {
				let mut slot = self.client.lock().await;
				if self.epoch.load(Ordering::SeqCst) != epoch {
					return Err(Error::SignedOut);
				}
				*slot = Some(client.clone());
				drop(slot);
				self.unreachable.store(false, Ordering::SeqCst);
				*self.last_error.lock().await = None;
				Ok(client)
			}
			Err(e) => {
				*self.last_error.lock().await = Some(crate::errors::plain(&e));
				Err(e)
			}
		}
	}

	// Polling calls this quietly: a page that is still mid sign-in is not an error to show.
	async fn capture(&self, window: WebviewWindow, quiet: bool) {
		let cookies = read_cookies(&window);
		if !cookies.contains("ndus=") {
			return;
		}
		if self.capturing.swap(true, Ordering::SeqCst) {
			return;
		}
		let result = self.connect(cookies).await;
		self.capturing.store(false, Ordering::SeqCst);
		match result {
			Ok(_) => {
				for (label, w) in self.app.webview_windows() {
					if label.starts_with(SIGN_IN_LABEL) {
						// Closing can fail if the user already closed it; nothing to do then.
						let _ = w.close();
					}
				}
				self.app.state::<crate::AppState>().transfers.release(&self.app, false);
				self.notify(true, None);
			}
			Err(e) => {
				eprintln!("Tern: sign-in could not connect: {e}");
				if !quiet {
					self.notify(false, Some(e.to_string()));
				}
			}
		}
	}

	fn notify(&self, signed_in: bool, error: Option<String>) {
		if let Err(e) = self.app.emit("session", SessionEvent { signed_in, error }) {
			eprintln!("could not send session event: {e}");
		}
	}
}

pub fn is_session_error(e: &Error) -> bool {
	matches!(e, Error::SignedOut | Error::TokenMissing(_))
}

// Debug builds can talk to a stand-in server instead of TeraBox, so the whole app can be tested without
// an account.
fn endpoints() -> Endpoints {
	#[cfg(debug_assertions)]
	if let Some(url) = std::env::var("TERN_MOCK").ok().and_then(|u| u.parse::<url::Url>().ok()) {
		return Endpoints {
			web: url.clone(),
			locate_upload: url,
		};
	}
	Endpoints::default()
}

fn read_cookies(window: &WebviewWindow) -> String {
	#[cfg(debug_assertions)]
	if std::env::var_os("TERN_MOCK").is_some() {
		return "ndus=mock".into();
	}
	let mut seen = Vec::<String>::new();
	let mut parts = Vec::new();
	for origin in COOKIE_ORIGINS {
		let Ok(url) = origin.parse() else { continue };
		let cookies = match window.cookies_for_url(url) {
			Ok(c) => c,
			Err(e) => {
				eprintln!("Tern: could not read cookies for {origin}: {e}");
				continue;
			}
		};
		for c in cookies {
			if seen.iter().any(|n| n == c.name()) {
				continue;
			}
			seen.push(c.name().to_string());
			parts.push(format!("{}={}", c.name(), c.value()));
		}
	}
	parts.join("; ")
}

pub fn open_sign_in(app: &AppHandle) -> tauri::Result<()> {
	if let Some(window) = app.get_webview_window(SIGN_IN_LABEL) {
		return window.set_focus();
	}
	let url = SIGN_IN_URL
		.parse()
		.map_err(|e: url::ParseError| tauri::Error::Anyhow(e.into()))?;
	sign_in_window(app, SIGN_IN_LABEL, WebviewUrl::External(url))
		.title("Sign in to TeraBox")
		.inner_size(480.0, 720.0)
		.center()
		.build()?;
	watch_sign_in(app.clone());
	Ok(())
}

// Google and the other providers finish in a popup and TeraBox updates the page without loading a new one,
// so no page-load event fires. Check once a second while a sign-in window is open.
fn watch_sign_in(app: AppHandle) {
	tauri::async_runtime::spawn(async move {
		loop {
			tokio::time::sleep(std::time::Duration::from_secs(1)).await;
			let Some(window) = app.get_webview_window(SIGN_IN_LABEL) else {
				return;
			};
			let Some(state) = app.try_state::<crate::AppState>() else {
				return;
			};
			if state.session.client().await.is_some() {
				return;
			}
			state.session.capture(window, true).await;
		}
	});
}

// "Continue with Google" and the other providers open a popup that reports back to the page that opened it,
// so popups get a real window with the same browser and the same handlers.
fn sign_in_window<'a>(
	app: &'a AppHandle,
	label: &str,
	url: WebviewUrl,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
	let on_load = app.clone();
	let on_popup = app.clone();
	WebviewWindowBuilder::new(app, label, url)
		.user_agent(USER_AGENT)
		.on_page_load(move |window, payload| capture_on_load(&on_load, window, &payload))
		.on_new_window(move |_url, features| {
			let label = format!("{SIGN_IN_LABEL}-popup-{}", POPUPS.fetch_add(1, Ordering::SeqCst));
			let popup = sign_in_window(
				&on_popup,
				&label,
				WebviewUrl::External("about:blank".parse().expect("valid url")),
			)
			.title("Sign in to TeraBox")
			.window_features(features)
			.build();
			match popup {
				Ok(window) => NewWindowResponse::Create { window },
				Err(e) => {
					eprintln!("could not open sign-in popup: {e}");
					NewWindowResponse::Deny
				}
			}
		})
}

fn capture_on_load(app: &AppHandle, window: WebviewWindow, payload: &PageLoadPayload<'_>) {
	if payload.event() != PageLoadEvent::Finished {
		return;
	}
	let host = payload.url().host_str().unwrap_or_default().to_string();
	let on_terabox = HOST_MARKS.iter().any(|m| host.contains(m));
	if !on_terabox {
		return;
	}
	let app = app.clone();
	tauri::async_runtime::spawn(async move {
		if let Some(state) = app.try_state::<crate::AppState>() {
			state.session.capture(window, false).await;
		}
	});
}
