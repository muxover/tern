// New versions come from Tern's GitHub releases. The updater checks the installer against the public
// key in tauri.conf.json before running it.
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

#[derive(Serialize)]
pub struct Update {
	version: String,
}

async fn find(app: &AppHandle) -> Result<Option<tauri_plugin_updater::Update>, String> {
	app.updater()
		.map_err(|e| e.to_string())?
		.check()
		.await
		.map_err(|e| match e {
			tauri_plugin_updater::Error::Reqwest(_) => {
				"Couldn't reach GitHub to check for updates. Check your internet, then try again.".into()
			}
			// GitHub answered, but the latest release has no update file or an unreadable one.
			tauri_plugin_updater::Error::ReleaseNotFound => {
				"GitHub has no update information for Tern right now. Try again later.".into()
			}
			e => format!("Couldn't check for updates: {e}"),
		})
}

pub async fn check(app: &AppHandle) -> Result<Option<Update>, String> {
	Ok(find(app).await?.map(|u| Update { version: u.version }))
}

// Downloads first, then puts the transfers to rest and hands over to the installer, which closes Tern
// and opens the new one.
pub async fn install(app: &AppHandle) -> Result<(), String> {
	let Some(update) = find(app).await? else {
		return Err("Tern is already up to date.".into());
	};
	let (mut got, mut said) = (0u64, 101u64);
	let installer = update
		.download(
			|n, total| {
				got += n as u64;
				let percent = total.filter(|t| *t > 0).map_or(0, |t| got * 100 / t);
				if percent != said {
					said = percent;
					if let Err(e) = app.emit("update-progress", percent) {
						eprintln!("could not send update progress: {e}");
					}
				}
			},
			|| {},
		)
		.await
		.map_err(|e| format!("The update could not be downloaded: {e}"))?;
	let transfers = &app.state::<crate::AppState>().transfers;
	transfers.shut_down(app).await;
	update.install(installer).map_err(|e| {
		transfers.wake(app);
		format!("The update could not be installed: {e}")
	})
}
