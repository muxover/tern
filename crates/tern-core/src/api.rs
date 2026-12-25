//! Every TeraBox-specific detail: hosts, paths, parameters, field names and token shapes.
//! When TeraBox changes something, this is the file to fix (see docs/PROTOCOL.md).

use std::sync::LazyLock;

use percent_encoding::percent_decode_str;
use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::{Entry, Error, Quota, Thumbs, TrashItem};

pub(crate) const DEFAULT_WEB: &str = "https://www.terabox.com";
pub(crate) const DEFAULT_LOCATE_UPLOAD: &str = "https://d.terabox.com";
pub(crate) const MAIN_PAGE: &str = "/main";

const APP_ID: &str = "250528";
pub(crate) const BLOCK_SIZE: u64 = 4 * 1024 * 1024;
pub(crate) const LIST_LIMIT: usize = 500;
pub(crate) const UPLOAD_FIELD: &str = "file";

pub(crate) enum Method {
	Get,
	Post,
}

pub(crate) struct Request {
	pub call: &'static str,
	pub method: Method,
	pub path: &'static str,
	pub query: Vec<(&'static str, String)>,
	pub form: Option<Vec<(&'static str, String)>>,
	pub needs_bdstoken: bool,
}

pub(crate) fn common_query(js_token: &str) -> Vec<(&'static str, String)> {
	vec![
		("app_id", APP_ID.to_string()),
		("web", "1".to_string()),
		("channel", "dubox".to_string()),
		("clienttype", "0".to_string()),
		("jsToken", js_token.to_string()),
	]
}

pub(crate) const BDSTOKEN_PARAM: &str = "bdstoken";

fn json_list(items: &[String]) -> String {
	Value::Array(items.iter().map(|s| Value::String(s.clone())).collect()).to_string()
}

fn base_name(path: &str) -> String {
	path.rsplit('/').next().unwrap_or(path).to_string()
}

// ---- response checking ----

pub(crate) fn looks_like_html(body: &str) -> bool {
	let t = body.trim_start();
	t.starts_with('<')
}

const NEED_VERIFY: i64 = 4000023;

fn is_session_errno(errno: i64) -> bool {
	errno == -6 || (9000..10000).contains(&errno)
}

pub(crate) fn check_errno(call: &'static str, v: &Value) -> Result<(), Error> {
	let errno = match v.get("errno") {
		Some(e) => as_i64(e).ok_or_else(|| Error::bad(call, "errno is not a number"))?,
		None => return Err(Error::bad(call, "no errno in the answer")),
	};
	if errno == 0 {
		return Ok(());
	}
	if is_session_errno(errno) {
		return Err(Error::SignedOut);
	}
	if errno == NEED_VERIFY {
		return Err(Error::Verify);
	}
	Err(Error::Api {
		call,
		errno,
		message: error_message(v),
	})
}

fn error_message(v: &Value) -> String {
	["errmsg", "show_msg", "error_msg"]
		.iter()
		.find_map(|k| v.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
		.unwrap_or_default()
		.to_string()
}

// Upload-host answers use `error_code` instead of `errno` (unconfirmed).
fn check_pcs_error(call: &'static str, v: &Value) -> Result<(), Error> {
	for key in ["error_code", "errno"] {
		if let Some(code) = v.get(key).and_then(as_i64)
			&& code != 0
		{
			if is_session_errno(code) {
				return Err(Error::SignedOut);
			}
			return Err(Error::Api {
				call,
				errno: code,
				message: error_message(v),
			});
		}
	}
	Ok(())
}

pub(crate) fn as_u64(v: &Value) -> Option<u64> {
	match v {
		Value::Number(n) => n
			.as_u64()
			.or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
		Value::String(s) => s.trim().parse().ok(),
		Value::Bool(b) => Some(u64::from(*b)),
		_ => None,
	}
}

pub(crate) fn as_i64(v: &Value) -> Option<i64> {
	match v {
		Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
		Value::String(s) => s.trim().parse().ok(),
		Value::Bool(b) => Some(i64::from(*b)),
		_ => None,
	}
}

fn field_u64(v: &Value, key: &str) -> Option<u64> {
	v.get(key).and_then(as_u64)
}

fn field_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
	v.get(key).and_then(Value::as_str)
}

// ---- quota ----

pub(crate) fn quota() -> Request {
	Request {
		call: "quota",
		method: Method::Get,
		path: "/api/quota",
		query: vec![("checkexpire", "1".into()), ("checkfree", "1".into())],
		form: None,
		needs_bdstoken: false,
	}
}

pub(crate) fn parse_quota(v: &Value) -> Result<Quota, Error> {
	let total = field_u64(v, "total").ok_or_else(|| Error::bad("quota", "no total"))?;
	let used = field_u64(v, "used").ok_or_else(|| Error::bad("quota", "no used"))?;
	Ok(Quota { total, used })
}

// ---- list ----

pub(crate) fn list(dir: &str, start: usize) -> Request {
	Request {
		call: "list",
		method: Method::Get,
		path: "/api/list",
		query: vec![
			("dir", dir.to_string()),
			("order", "name".into()),
			("desc", "0".into()),
			("start", start.to_string()),
			("limit", LIST_LIMIT.to_string()),
			("showempty", "1".into()),
		],
		form: None,
		needs_bdstoken: false,
	}
}

pub(crate) fn parse_list(v: &Value) -> Result<Vec<Entry>, Error> {
	let items = v
		.get("list")
		.and_then(Value::as_array)
		.ok_or_else(|| Error::bad("list", "no list array"))?;
	items.iter().map(|item| parse_entry("list", item)).collect()
}

fn parse_entry(call: &'static str, item: &Value) -> Result<Entry, Error> {
	let fs_id = field_u64(item, "fs_id").ok_or_else(|| Error::bad(call, "an item has no fs_id"))?;
	let path = field_str(item, "path")
		.ok_or_else(|| Error::bad(call, "an item has no path"))?
		.to_string();
	let thumbs = parse_thumbs(item);
	let name = field_str(item, "server_filename")
		.map(str::to_string)
		.unwrap_or_else(|| base_name(&path));
	Ok(Entry {
		fs_id,
		name,
		is_dir: field_u64(item, "isdir").unwrap_or(0) == 1,
		size: field_u64(item, "size").unwrap_or(0),
		modified: item.get("server_mtime").and_then(as_i64).unwrap_or(0),
		path,
		has_thumb: thumbs.is_some(),
		thumbs,
	})
}

// `thumbs` holds the same picture in growing sizes: icon, url1, url2, url3.
fn parse_thumbs(item: &Value) -> Option<Thumbs> {
	let thumbs = item.get("thumbs")?;
	let pick = |keys: [&str; 4]| {
		keys.iter()
			.filter_map(|k| Url::parse(field_str(thumbs, k)?).ok())
			.find(|u| matches!(u.scheme(), "http" | "https"))
	};
	Some(Thumbs {
		small: pick(["url1", "icon", "url2", "url3"])?,
		large: pick(["url3", "url2", "url1", "icon"])?,
	})
}

// ---- create folder / file ----

pub(crate) fn create_folder(path: &str) -> Request {
	Request {
		call: "create folder",
		method: Method::Post,
		path: "/api/create",
		query: Vec::new(),
		form: Some(vec![
			("path", path.to_string()),
			("isdir", "1".into()),
			("size", "0".into()),
			("block_list", "[]".into()),
		]),
		needs_bdstoken: true,
	}
}

pub(crate) fn create_file(path: &str, size: u64, pre: &Precreated, md5s: &[String], mtime: i64) -> Request {
	Request {
		call: "create",
		method: Method::Post,
		path: "/api/create",
		// 1 keeps both files by renaming the new one; callers skip same-size duplicates beforehand.
		query: vec![("isdir", "0".into()), ("rtype", "1".into())],
		form: Some(vec![
			("path", path.to_string()),
			("size", size.to_string()),
			("uploadid", pre.upload_id.clone()),
			("uploadsign", pre.upload_sign.clone()),
			// The web uploader leaves this empty; it only names a server-side source path.
			("target_path", String::new()),
			("block_list", json_list(md5s)),
			("local_mtime", mtime.to_string()),
		]),
		needs_bdstoken: true,
	}
}

// The create answer's shape is only partly known, so missing fields fall back to what was asked for.
pub(crate) fn parse_created(
	call: &'static str,
	v: &Value,
	requested_path: &str,
	is_dir: bool,
	size: u64,
	fallback_mtime: i64,
) -> Result<Entry, Error> {
	let fs_id = field_u64(v, "fs_id").ok_or_else(|| Error::bad(call, "no fs_id"))?;
	let path = field_str(v, "path").unwrap_or(requested_path).to_string();
	let name = field_str(v, "server_filename")
		.map(str::to_string)
		.unwrap_or_else(|| base_name(&path));
	let modified = ["server_mtime", "mtime", "ctime"]
		.iter()
		.find_map(|k| v.get(*k).and_then(as_i64))
		.unwrap_or(fallback_mtime);
	Ok(Entry {
		fs_id,
		name,
		is_dir: field_u64(v, "isdir").map(|d| d == 1).unwrap_or(is_dir),
		size: field_u64(v, "size").unwrap_or(size),
		modified,
		path,
		..Entry::default()
	})
}

// ---- delete ----

// Delete, rename, move and copy all go through the file manager with a JSON file list; the web client
// sends async=2 and onnest=fail (seen 2026-12). Deleted items go to TeraBox's Recycle Bin.
pub(crate) fn manage(call: &'static str, opera: &str, filelist: String) -> Request {
	Request {
		call,
		method: Method::Post,
		path: "/api/filemanager",
		query: vec![
			("opera", opera.to_string()),
			("async", "2".into()),
			("onnest", "fail".into()),
		],
		form: Some(vec![("filelist", filelist)]),
		needs_bdstoken: true,
	}
}

pub(crate) fn delete(paths: &[String]) -> Request {
	manage("delete", "delete", json_list(paths))
}

pub(crate) fn rename(path: &str, new_name: &str) -> Request {
	manage(
		"rename",
		"rename",
		serde_json::json!([{ "path": path, "newname": new_name }]).to_string(),
	)
}

// The web client sends an empty dest for the root folder.
pub(crate) fn move_or_copy(opera: &'static str, paths: &[String], dest_dir: &str) -> Request {
	let dest = if dest_dir == "/" { "" } else { dest_dir };
	let list: Vec<Value> = paths
		.iter()
		.map(|p| serde_json::json!({ "path": p, "dest": dest, "newname": base_name(p) }))
		.collect();
	manage(opera, opera, Value::Array(list).to_string())
}

pub(crate) fn search(key: &str, page: usize) -> Request {
	Request {
		call: "search",
		method: Method::Get,
		path: "/api/search",
		query: vec![
			("key", key.to_string()),
			("recursion", "1".into()),
			("order", "name".into()),
			("desc", "0".into()),
			("num", SEARCH_PAGE.to_string()),
			("page", page.to_string()),
		],
		form: None,
		needs_bdstoken: false,
	}
}

pub(crate) const SEARCH_PAGE: usize = 100;

// ---- recycle bin ----

pub(crate) const TRASH_PAGE: usize = 100;

pub(crate) fn trash_list(page: usize) -> Request {
	Request {
		call: "trash",
		method: Method::Get,
		path: "/api/recycle/list",
		query: vec![("page", page.to_string()), ("num", TRASH_PAGE.to_string())],
		form: None,
		needs_bdstoken: true,
	}
}

pub(crate) fn parse_trash(v: &Value) -> Result<Vec<TrashItem>, Error> {
	let items = v
		.get("list")
		.and_then(Value::as_array)
		.ok_or_else(|| Error::bad("trash", "no list array"))?;
	items
		.iter()
		.map(|item| {
			let entry = parse_entry("trash", item)?;
			Ok(TrashItem {
				// Days until TeraBox removes it for good; the field name varies, so a few are tried.
				days_left: ["leftTime", "left_time", "leftDays"]
					.iter()
					.find_map(|k| item.get(*k).and_then(as_i64)),
				entry,
			})
		})
		.collect()
}

pub(crate) fn trash_action(call: &'static str, path: &'static str, fs_ids: &[u64]) -> Request {
	let ids = Value::Array(fs_ids.iter().map(|id| Value::from(*id)).collect()).to_string();
	Request {
		call,
		method: Method::Post,
		path,
		query: vec![("async", "1".into())],
		form: Some(vec![("fidlist", ids)]),
		needs_bdstoken: true,
	}
}

pub(crate) fn delete_task(v: &Value) -> Option<String> {
	match v.get("taskid") {
		Some(Value::String(s)) if !s.is_empty() && s != "0" => Some(s.clone()),
		Some(Value::Number(n)) if n.as_u64() != Some(0) => Some(n.to_string()),
		_ => None,
	}
}

// File manager tasks are polled at /api/taskquery, recycle bin tasks at /share/taskquery.
pub(crate) fn task_query(call: &'static str, path: &'static str, task_id: &str) -> Request {
	Request {
		call,
		method: Method::Get,
		path,
		query: vec![("taskid", task_id.to_string())],
		form: None,
		needs_bdstoken: false,
	}
}

pub(crate) enum TaskState {
	Done,
	Running,
	Failed,
	Unknown,
}

pub(crate) fn parse_task(v: &Value) -> TaskState {
	match field_str(v, "status") {
		Some("success") => TaskState::Done,
		Some("failed") | Some("error") => TaskState::Failed,
		Some("running") | Some("pending") => TaskState::Running,
		_ => TaskState::Unknown,
	}
}

// ---- upload ----

pub(crate) fn locate_upload_url(base: &Url) -> Result<Url, url::ParseError> {
	let mut url = base.join("/rest/2.0/pcs/file")?;
	url.query_pairs_mut()
		.append_pair("method", "locateupload")
		.append_pair("app_id", APP_ID);
	Ok(url)
}

pub(crate) fn parse_upload_host(v: &Value) -> Option<Url> {
	if check_pcs_error("locate upload", v).is_err() {
		return None;
	}
	let from_host = field_str(v, "host").map(str::to_string);
	let from_servers = || {
		v.get("servers")?
			.as_array()?
			.iter()
			.find_map(|s| field_str(s, "server").map(str::to_string))
	};
	let raw = from_host.or_else(from_servers)?;
	let raw = raw.trim();
	if raw.is_empty() {
		return None;
	}
	let with_scheme = if raw.contains("://") {
		raw.to_string()
	} else {
		format!("https://{raw}")
	};
	let url = Url::parse(&with_scheme).ok()?;
	matches!(url.scheme(), "http" | "https").then_some(url)
}

pub(crate) fn precreate(path: &str, size: u64, md5s: &[String], mtime: i64) -> Request {
	Request {
		call: "precreate",
		method: Method::Post,
		path: "/api/precreate",
		query: Vec::new(),
		form: Some(vec![
			("path", path.to_string()),
			("size", size.to_string()),
			("autoinit", "1".into()),
			// Same as create: a name clash keeps both files instead of replacing one.
			("rtype", "1".into()),
			("target_path", String::new()),
			("block_list", json_list(md5s)),
			("local_mtime", mtime.to_string()),
			// The official uploader always sends this; without it newer servers answer errno 4000023.
			("file_limit_switch_v34", "true".into()),
		]),
		needs_bdstoken: true,
	}
}

pub(crate) struct Precreated {
	pub upload_id: String,
	// Sent back with every block and with create; older servers do not return it.
	pub upload_sign: String,
	pub rapid: bool,
	pub complete: bool,
	pub needed: Vec<usize>,
}

pub(crate) fn parse_precreate(v: &Value, block_count: usize) -> Result<Precreated, Error> {
	let return_type = v.get("return_type").and_then(as_i64).unwrap_or(1);
	let rapid = return_type != 1;
	let upload_id = field_str(v, "uploadid").unwrap_or_default().to_string();
	let upload_sign = field_str(v, "uploadsign").unwrap_or_default().to_string();
	let complete = rapid && (v.get("fs_id").is_some() || v.get("info").and_then(|i| i.get("fs_id")).is_some());
	let mut needed = Vec::new();
	if !rapid {
		if upload_id.is_empty() {
			return Err(Error::bad("precreate", "no uploadid"));
		}
		let list = v
			.get("block_list")
			.and_then(Value::as_array)
			.ok_or_else(|| Error::bad("precreate", "no block_list"))?;
		for item in list {
			let i = as_u64(item).ok_or_else(|| Error::bad("precreate", "block index is not a number"))?;
			let i = usize::try_from(i).map_err(|_| Error::bad("precreate", "block index out of range"))?;
			if i >= block_count {
				return Err(Error::bad("precreate", "block index out of range"));
			}
			needed.push(i);
		}
	}
	Ok(Precreated {
		upload_id,
		upload_sign,
		rapid,
		complete,
		needed,
	})
}

pub(crate) fn superfile2_url(host: &Url, path: &str, pre: &Precreated, partseq: usize) -> Result<Url, url::ParseError> {
	let mut url = host.join("/rest/2.0/pcs/superfile2")?;
	url.query_pairs_mut()
		.append_pair("method", "upload")
		.append_pair("app_id", APP_ID)
		.append_pair("channel", "dubox")
		.append_pair("clienttype", "0")
		.append_pair("web", "1")
		.append_pair("path", path)
		.append_pair("uploadid", &pre.upload_id)
		.append_pair(
			"uploadsign",
			if pre.upload_sign.is_empty() {
				"0"
			} else {
				&pre.upload_sign
			},
		)
		.append_pair("partseq", &partseq.to_string());
	Ok(url)
}

pub(crate) fn parse_block_md5(v: &Value) -> Result<String, Error> {
	check_pcs_error("upload", v)?;
	field_str(v, "md5")
		.map(str::to_ascii_lowercase)
		.ok_or_else(|| Error::bad("upload", "no md5 for a block"))
}

// ---- download ----

pub(crate) fn filemetas(fs_id: u64) -> Request {
	Request {
		call: "download link",
		method: Method::Get,
		path: "/api/filemetas",
		query: vec![("dlink", "1".into()), ("fsids", format!("[\"{fs_id}\"]"))],
		form: None,
		needs_bdstoken: false,
	}
}

pub(crate) fn parse_dlink(v: &Value) -> Result<Url, Error> {
	let call = "download link";
	let info = v
		.get("info")
		.and_then(Value::as_array)
		.ok_or_else(|| Error::bad(call, "no info array"))?;
	let link = info
		.iter()
		.find_map(|i| field_str(i, "dlink").filter(|s| !s.is_empty()))
		.ok_or_else(|| Error::bad(call, "no dlink"))?;
	let url = Url::parse(link).map_err(|_| Error::bad(call, "dlink is not a URL"))?;
	if !matches!(url.scheme(), "http" | "https") {
		return Err(Error::bad(call, "dlink is not an http link"));
	}
	Ok(url)
}

// ---- session tokens ----

#[derive(Default)]
pub(crate) struct PageTokens {
	pub js_token: Option<String>,
	pub bdstoken: Option<String>,
	pub origin: Option<String>,
}

static DECODE_CALL: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r#"decodeURIComponent\(\s*(?:"([^"]*)"|'([^']*)'|`([^`]*)`)\s*\)"#).expect("constant regex")
});
static HEX_CALL: LazyLock<Regex> =
	LazyLock::new(|| Regex::new(r#"[A-Za-z_$][\w$]*\(\s*["']([0-9A-Fa-f]{32,})["']\s*\)"#).expect("constant regex"));
static JS_TOKEN_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r#"jsToken["']?\s*[=:]\s*["']?([A-Za-z0-9+/_\-]{32,}={0,2})"#).expect("constant regex")
});
static BDSTOKEN_ASSIGN: LazyLock<Regex> =
	LazyLock::new(|| Regex::new(r#"bdstoken["']?\s*[=:]\s*["']([0-9A-Za-z]{16,})["']"#).expect("constant regex"));

pub(crate) fn extract_tokens(html: &str) -> PageTokens {
	let mut tokens = PageTokens::default();

	// Shape 1: templateData JSON. __INITIAL_STATE__ may also carry bdstoken.
	if let Some(data) = find_json_object(html, "templateData") {
		tokens.js_token = non_empty(data.get("jsToken")).and_then(|t| unwrap_js_token(&t));
		tokens.bdstoken = non_empty(data.get("bdstoken"));
		tokens.origin = data
			.get("newDomain")
			.and_then(|d| d.get("origin"))
			.and_then(Value::as_str)
			.and_then(normalize_origin);
	}
	if tokens.bdstoken.is_none()
		&& let Some(state) = find_json_object(html, "__INITIAL_STATE__")
	{
		tokens.bdstoken = find_key(&state, "bdstoken");
	}
	if tokens.bdstoken.is_none() {
		tokens.bdstoken = capture(&BDSTOKEN_ASSIGN, html);
	}

	// Shape 2: a URL-encoded script calling a function with the hex token, either run with
	// decodeURIComponent or stored as text under __INITIAL_STATE__.jsToken (seen 2026-12).
	if tokens.js_token.is_none() {
		tokens.js_token = from_encoded_script(html);
	}
	if tokens.js_token.is_none()
		&& let Some(state) = find_json_object(html, "__INITIAL_STATE__")
	{
		tokens.js_token = find_key(&state, "jsToken").and_then(|t| unwrap_js_token(&t));
	}
	// Shape 3: any jsToken assignment followed by a long hex or base64 string.
	if tokens.js_token.is_none() {
		tokens.js_token = capture(&JS_TOKEN_ASSIGN, html);
	}
	tokens
}

pub(crate) fn is_login_url(url: &Url) -> bool {
	url.path().to_ascii_lowercase().contains("login")
}

pub(crate) fn normalize_origin(raw: &str) -> Option<String> {
	let url = Url::parse(raw.trim()).ok()?;
	if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
		return None;
	}
	Some(url.origin().ascii_serialization())
}

pub(crate) fn is_terabox(url: &Url) -> bool {
	url.host_str().is_some_and(|h| {
		let h = h.to_ascii_lowercase();
		[
			"terabox.com",
			"1024terabox.com",
			"1024tera.com",
			"terabox.app",
			"teraboxapp.com",
		]
		.iter()
		.any(|d| h == *d || h.ends_with(&format!(".{d}")))
	})
}

// Cookies go to the host the user signed in on and to TeraBox's own regional domains, never elsewhere.
pub(crate) fn may_send_cookie(start: &Url, target: &Url) -> bool {
	let (Some(a), Some(b)) = (start.host_str(), target.host_str()) else {
		return false;
	};
	if a.eq_ignore_ascii_case(b) {
		return true;
	}
	let labels: Vec<&str> = b.rsplit('.').take(2).collect();
	labels.len() == 2 && labels[1].to_ascii_lowercase().contains("terabox")
}

fn non_empty(v: Option<&Value>) -> Option<String> {
	v.and_then(Value::as_str)
		.map(str::trim)
		.filter(|s| !s.is_empty())
		.map(str::to_string)
}

fn capture(re: &Regex, text: &str) -> Option<String> {
	re.captures(text)?.get(1).map(|m| m.as_str().to_string())
}

// The page may hand over the token itself or the encoded script that sets it; only the bare value is usable.
fn unwrap_js_token(raw: &str) -> Option<String> {
	let decoded = percent_decode_str(raw).decode_utf8().ok()?;
	if let Some(inner) = capture(&HEX_CALL, &decoded) {
		return Some(inner);
	}
	let bare = decoded.trim();
	let plain = bare.len() >= 16 && bare.chars().all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c));
	plain.then(|| bare.to_string())
}

fn from_encoded_script(html: &str) -> Option<String> {
	for caps in DECODE_CALL.captures_iter(html) {
		let Some(raw) = caps.get(1).or_else(|| caps.get(2)).or_else(|| caps.get(3)) else {
			continue;
		};
		let Ok(decoded) = percent_decode_str(raw.as_str()).decode_utf8() else {
			continue;
		};
		if let Some(token) = capture(&HEX_CALL, &decoded) {
			return Some(token);
		}
	}
	None
}

fn find_key(v: &Value, key: &str) -> Option<String> {
	match v {
		Value::Object(map) => {
			if let Some(found) = non_empty(map.get(key)) {
				return Some(found);
			}
			map.values().find_map(|child| find_key(child, key))
		}
		Value::Array(items) => items.iter().find_map(|child| find_key(child, key)),
		_ => None,
	}
}

// Finds `marker`, then parses the balanced `{...}` that follows it as JSON.
fn find_json_object(html: &str, marker: &str) -> Option<Value> {
	let mut from = 0;
	while let Some(pos) = html[from..].find(marker) {
		let after = from + pos + marker.len();
		from = after;
		let rest = &html[after..];
		let brace = rest.find('{')?;
		// The object must follow the marker closely (`templateData = {`), not be some later block.
		if rest[..brace].len() > 16 || rest[..brace].contains(';') {
			continue;
		}
		let candidate = &rest[brace..];
		if let Some(end) = balanced_end(candidate)
			&& let Ok(v) = serde_json::from_str::<Value>(&candidate[..end])
			&& v.is_object()
		{
			return Some(v);
		}
	}
	None
}

fn balanced_end(s: &str) -> Option<usize> {
	let mut depth = 0usize;
	let mut in_string = false;
	let mut escaped = false;
	for (i, c) in s.char_indices() {
		if in_string {
			match c {
				_ if escaped => escaped = false,
				'\\' => escaped = true,
				'"' => in_string = false,
				_ => {}
			}
			continue;
		}
		match c {
			'"' => in_string = true,
			'{' => depth += 1,
			'}' => {
				depth = depth.checked_sub(1)?;
				if depth == 0 {
					return Some(i + 1);
				}
			}
			_ => {}
		}
	}
	None
}
