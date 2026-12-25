// Debug builds only: TERN_SELFTEST=1 runs one round trip against the signed-in account and logs
// timings and errors (never tokens) to %TEMP%\tern-selftest.log. It works inside /Tern self-test and removes it.
use std::time::Instant;

use tauri::{AppHandle, Manager};
use tern_core::{Cancel, Progress, Uploaded};

struct Quiet;
impl Progress for Quiet {
	fn advanced(&self, _done: u64, _total: u64) {}
}

const DIR: &str = "/Tern self-test";

pub fn spawn(app: AppHandle) {
	if std::env::var_os("TERN_SELFTEST").is_none() {
		return;
	}
	tauri::async_runtime::spawn(async move {
		let Some(state) = app.try_state::<crate::AppState>() else {
			return;
		};
		let t = Instant::now();
		let Some(client) = state.session.client_or_restore().await else {
			diag("selftest: not signed in");
			return;
		};
		diag(&format!("selftest: connect {} ms", t.elapsed().as_millis()));
		// Leftovers from earlier runs, matched by this test's own folder name only.
		if let Ok(root) = client.list("/").await {
			let stale: Vec<String> = root
				.into_iter()
				.filter(|e| e.is_dir && e.name.starts_with("Tern self-test"))
				.map(|e| e.path)
				.collect();
			diag(&format!("selftest: removing {} leftover test folders", stale.len()));
			if !stale.is_empty()
				&& let Err(e) = client.delete(&stale).await
			{
				diag(&format!("selftest: leftover delete failed: {e}"));
			}
		}
		for dir in ["/", "/", DIR] {
			let t = Instant::now();
			match client.list(dir).await {
				Ok(e) => diag(&format!(
					"selftest: list {dir} -> {} items in {} ms",
					e.len(),
					t.elapsed().as_millis()
				)),
				Err(e) => diag(&format!("selftest: list {dir} failed: {e}")),
			}
		}
		let t = Instant::now();
		match client.quota().await {
			Ok(_) => diag(&format!("selftest: quota {} ms", t.elapsed().as_millis())),
			Err(e) => diag(&format!("selftest: quota failed: {e}")),
		}
		match client.create_folder(DIR).await {
			Ok(_) => diag("selftest: create folder ok"),
			Err(e) => diag(&format!("selftest: create folder: {e}")),
		}
		let tmp = std::env::temp_dir().join("tern-selftest");
		let _ = std::fs::remove_dir_all(&tmp);
		if let Err(e) = std::fs::create_dir_all(&tmp) {
			diag(&format!("selftest: temp dir: {e}"));
			return;
		}
		let t = Instant::now();
		let host = client.upload_host().await;
		diag(&format!(
			"selftest: upload host {} found in {} ms",
			host,
			t.elapsed().as_millis()
		));
		// 24 MiB of varied bytes: six 4 MiB blocks, and unique so rapid upload cannot shortcut it.
		let seed = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.map(|d| d.as_nanos())
			.unwrap_or(1);
		let mut x = seed as u64 | 1;
		let data: Vec<u8> = (0..5 * 1024 * 1024)
			.map(|_| {
				x ^= x << 13;
				x ^= x >> 7;
				x ^= x << 17;
				x as u8
			})
			.collect();
		let local = tmp.join("sample.bin");
		if let Err(e) = std::fs::write(&local, &data) {
			diag(&format!("selftest: write sample: {e}"));
			return;
		}
		let remote = format!("{DIR}/sample.bin");
		let t = Instant::now();
		match client.upload(&local, &remote, &Quiet, &Cancel::default()).await {
			Ok(Uploaded::Sent(_)) => diag(&format!(
				"selftest: upload 5 MiB sent in {} ms",
				t.elapsed().as_millis()
			)),
			Ok(Uploaded::AlreadyOnServer(_)) => diag("selftest: upload answered already on server"),
			Err(e) => diag(&format!("selftest: upload failed: {e}")),
		}
		let entry = match client.list(DIR).await {
			Ok(list) => {
				diag(&format!(
					"selftest: listed {:?}",
					list.iter().map(|e| (&e.name, e.size)).collect::<Vec<_>>()
				));
				list.into_iter().find(|e| e.name == "sample.bin")
			}
			Err(e) => {
				diag(&format!("selftest: list after upload failed: {e}"));
				None
			}
		};
		if let Some(entry) = entry {
			let back = tmp.join("back.bin");
			let t = Instant::now();
			match client.download(&entry, &back, &Quiet, &Cancel::default()).await {
				Ok(()) => {
					let same = std::fs::read(&back).map(|b| b == data).unwrap_or(false);
					diag(&format!(
						"selftest: download {} ms, identical: {same}",
						t.elapsed().as_millis()
					));
				}
				Err(e) => diag(&format!("selftest: download failed: {e}")),
			}
		}
		look_and_ranges(&client, &tmp, &mut x).await;
		replace(&app, &state, &client, &tmp).await;

		// The real transfer path: a folder of small files and one larger, as a person would upload them.
		let folder = tmp.join("Batch");
		if let Err(e) = std::fs::create_dir_all(&folder) {
			diag(&format!("selftest: batch dir: {e}"));
		}
		for i in 0..12usize {
			let len = 150_000 + i * 70_000;
			let bytes: Vec<u8> = (0..len)
				.map(|_| {
					x ^= x << 13;
					x ^= x >> 7;
					x ^= x << 17;
					x as u8
				})
				.collect();
			let _ = std::fs::write(folder.join(format!("Lecture {}.pdf", i + 1)), bytes);
		}
		let t = Instant::now();
		state.transfers.upload(&app, vec![folder], DIR.to_string()).await;
		let mut last = String::new();
		loop {
			tokio::time::sleep(std::time::Duration::from_secs(2)).await;
			let jobs = state.transfers.snapshot().await;
			let Some(job) = jobs.last() else { break };
			let line = serde_json::to_string(job).unwrap_or_default();
			if line != last {
				diag(&format!("selftest:   {:>6} ms {line}", t.elapsed().as_millis()));
				last = line.clone();
			}
			if !line.contains(r#""state":"running""#)
				&& !line.contains(r#""state":"queued""#)
				&& !line.contains(r#""state":"preparing""#)
			{
				break;
			}
			if t.elapsed().as_secs() > 600 {
				diag("selftest: batch timed out");
				break;
			}
		}
		match client.list(&format!("{DIR}/Batch")).await {
			Ok(list) => diag(&format!("selftest: batch on server: {} files", list.len())),
			Err(e) => diag(&format!("selftest: batch list failed: {e}")),
		}

		// File management, on this test's own files only.
		let tag = format!("ternselftest{}", seed % 1_000_000);
		let note = tmp.join(format!("{tag}.txt"));
		let _ = std::fs::write(&note, format!("Tern self-test {seed}"));
		for d in ["A", "B"] {
			if let Err(e) = client.create_folder(&format!("{DIR}/{d}")).await {
				diag(&format!("selftest: create {d}: {e}"));
			}
		}
		let first = format!("{DIR}/A/{tag}.txt");
		if let Err(e) = client.upload(&note, &first, &Quiet, &Cancel::default()).await {
			diag(&format!("selftest: note upload: {e}"));
		}
		let names = |list: &[tern_core::Entry]| list.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
		let renamed = format!("{tag}-renamed.txt");
		match client.rename(&first, &renamed).await {
			Ok(()) => diag(&format!(
				"selftest: rename ok, A has {:?}",
				client.list(&format!("{DIR}/A")).await.map(|l| names(&l))
			)),
			Err(e) => diag(&format!("selftest: rename failed: {e}")),
		}
		let at_a = format!("{DIR}/A/{renamed}");
		match client.copy_to(std::slice::from_ref(&at_a), &format!("{DIR}/B")).await {
			Ok(()) => diag(&format!(
				"selftest: copy ok, B has {:?}",
				client.list(&format!("{DIR}/B")).await.map(|l| names(&l))
			)),
			Err(e) => diag(&format!("selftest: copy failed: {e}")),
		}
		match client.move_to(&[format!("{DIR}/B/{renamed}")], DIR).await {
			Ok(()) => diag(&format!(
				"selftest: move ok, root has {:?}",
				client.list(DIR).await.map(|l| names(&l))
			)),
			Err(e) => diag(&format!("selftest: move failed: {e}")),
		}
		let t = Instant::now();
		match client.search(&tag, 50).await {
			Ok(found) => diag(&format!(
				"selftest: search {} ms -> {:?}",
				t.elapsed().as_millis(),
				found.iter().map(|e| &e.path).collect::<Vec<_>>()
			)),
			Err(e) => diag(&format!("selftest: search failed: {e}")),
		}
		let at_root = format!("{DIR}/{renamed}");
		match client.delete(std::slice::from_ref(&at_root)).await {
			Ok(()) => diag("selftest: delete to trash ok"),
			Err(e) => diag(&format!("selftest: delete to trash failed: {e}")),
		}
		let in_trash = match client.trash().await {
			Ok(items) => {
				let mine: Vec<_> = items.iter().filter(|i| i.entry.name == renamed).cloned().collect();
				diag(&format!(
					"selftest: trash has {} items, ours: {:?}",
					items.len(),
					mine.iter().map(|i| (&i.entry.path, i.days_left)).collect::<Vec<_>>()
				));
				mine.first().map(|i| i.entry.fs_id)
			}
			Err(e) => {
				diag(&format!("selftest: trash list failed: {e}"));
				None
			}
		};
		if let Some(id) = in_trash {
			match client.restore(&[id]).await {
				Ok(()) => diag(&format!(
					"selftest: restore ok, root has {:?}",
					client.list(DIR).await.map(|l| names(&l))
				)),
				Err(e) => diag(&format!("selftest: restore failed: {e}")),
			}
		}

		match client.delete(&[DIR.to_string()]).await {
			Ok(()) => diag("selftest: delete ok"),
			Err(e) => diag(&format!("selftest: delete failed: {e}")),
		}
		// Leave nothing of this test in the Recycle Bin either: only this test's own folder, by its path.
		match client.trash().await {
			Ok(items) => {
				let ours: Vec<u64> = items
					.iter()
					.filter(|i| i.entry.path == DIR || i.entry.path.starts_with(&format!("{DIR}/")))
					.map(|i| i.entry.fs_id)
					.collect();
				match client.delete_forever(&ours).await {
					Ok(()) => diag(&format!(
						"selftest: removed {} test items from trash for good",
						ours.len()
					)),
					Err(e) => diag(&format!("selftest: delete forever failed: {e}")),
				}
			}
			Err(e) => diag(&format!("selftest: trash list failed: {e}")),
		}
		let _ = std::fs::remove_dir_all(&tmp);
		diag("selftest: done");
	});
}

fn noise(x: &mut u64, len: usize) -> Vec<u8> {
	(0..len)
		.map(|_| {
			*x ^= *x << 13;
			*x ^= *x >> 7;
			*x ^= *x << 17;
			*x as u8
		})
		.collect()
}

// v0.2.0: parallel ranges, reads for quick look, and TeraBox's thumbnails.
async fn look_and_ranges(client: &tern_core::Client, tmp: &std::path::Path, x: &mut u64) {
	let data = noise(x, 20 * 1024 * 1024 + 5);
	let local = tmp.join("ranges.bin");
	let _ = std::fs::write(&local, &data);
	let icon = include_bytes!("../icons/128x128@2x.png");
	let picture = tmp.join("picture.png");
	let _ = std::fs::write(&picture, icon);
	for file in [&local, &picture] {
		let name = file.file_name().unwrap_or_default().to_string_lossy();
		if let Err(e) = client
			.upload(file, &format!("{DIR}/{name}"), &Quiet, &Cancel::default())
			.await
		{
			diag(&format!("FAIL {name} upload: {e}"));
			return;
		}
	}
	let list = match client.list(DIR).await {
		Ok(list) => list,
		Err(e) => return diag(&format!("FAIL list: {e}")),
	};
	if let Some(entry) = list.iter().find(|e| e.name == "ranges.bin") {
		let back = tmp.join("ranges-back.bin");
		let t = Instant::now();
		match client.download(entry, &back, &Quiet, &Cancel::default()).await {
			Ok(()) => {
				let same = std::fs::read(&back).is_ok_and(|b| b == data);
				let word = if same { "ok  " } else { "FAIL" };
				diag(&format!(
					"{word} ranged download, 20 MB in {} ms, identical: {same}",
					t.elapsed().as_millis()
				));
			}
			Err(e) => diag(&format!("FAIL ranged download: {e}")),
		}
		match client.read(entry.fs_id, 1000, Some(3000)).await {
			Ok((part, total)) if part[..] == data[1000..3000] && total == data.len() as u64 => {
				diag("ok   quick look read");
			}
			Ok((part, total)) => diag(&format!("FAIL quick look read: {} bytes of {total}", part.len())),
			Err(e) => diag(&format!("FAIL quick look read: {e}")),
		}
	} else {
		diag("FAIL ranges.bin is not in the folder");
	}
	match list
		.iter()
		.find(|e| e.name == "picture.png")
		.and_then(|e| e.thumbs.as_ref())
	{
		Some(thumbs) => match client.thumbnail(&thumbs.small).await {
			Ok(b) => diag(&format!("ok   thumbnail, {} bytes", b.len())),
			Err(e) => diag(&format!("FAIL thumbnail: {e}")),
		},
		None => diag("FAIL thumbnail: the listing has none for a new picture"),
	}
}

async fn replace(app: &AppHandle, state: &crate::AppState, client: &tern_core::Client, tmp: &std::path::Path) {
	let file = tmp.join("replace.txt");
	for text in ["old", "the new text"] {
		let _ = std::fs::write(&file, text);
		state.transfers.upload(app, vec![file.clone()], DIR.to_string()).await;
		let start = Instant::now();
		while start.elapsed().as_secs() < 90 {
			tokio::time::sleep(std::time::Duration::from_millis(300)).await;
			let line = match state.transfers.snapshot().await.last() {
				Some(job) => serde_json::to_value(job).unwrap_or_default(),
				None => break,
			};
			match line["state"].as_str() {
				Some("asking") => {
					let id = line["id"].as_u64().unwrap_or_default();
					state.transfers.resolve(app, id, crate::transfers::Clash::Replace);
				}
				Some("failed") => {
					diag(&format!("FAIL replace: {}", line["error"]));
					break;
				}
				Some("done") => break,
				_ => {}
			}
		}
	}
	match client.list(DIR).await {
		Ok(list) => {
			let found: Vec<_> = list
				.iter()
				.filter(|e| e.name.starts_with("replace"))
				.map(|e| (e.name.as_str(), e.size))
				.collect();
			let word = if found == [("replace.txt", 12)] { "ok  " } else { "FAIL" };
			diag(&format!("{word} replace, folder has {found:?}"));
		}
		Err(e) => diag(&format!("FAIL replace: {e}")),
	}
}

// Debug builds only: the self-test writes its findings to %TEMP%\tern-selftest.log.
fn diag(line: &str) {
	use std::io::Write;
	let path = std::env::temp_dir().join("tern-selftest.log");
	match std::fs::OpenOptions::new().create(true).append(true).open(path) {
		Ok(mut f) => {
			if let Err(e) = writeln!(f, "{line}") {
				eprintln!("selftest log: {e}");
			}
		}
		Err(e) => eprintln!("selftest log: {e}"),
	}
}
