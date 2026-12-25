use std::sync::Mutex;

use md5::{Digest, Md5};
use tern_core::{Cancel, Client, Credentials, Endpoints, Entry, Error, Progress, Uploaded};
use url::Url;
use wiremock::matchers::{body_string_contains, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const COOKIE: &str = "ndus=SECRETCOOKIEVALUE123; lang=en";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Edg/131.0";
const JS: &str = "A1B2C3D4E5F60718293A4B5C6D7E8F90A1B2C3D4E5F60718293A4B5C6D7E8F90";
const BDS: &str = "0123456789abcdef0123456789abcdef";
const BLOCK: usize = 4 * 1024 * 1024;

fn creds() -> Credentials {
	Credentials {
		cookie_header: COOKIE.into(),
		user_agent: UA.into(),
	}
}

fn endpoints(server: &MockServer) -> Endpoints {
	let url = Url::parse(&server.uri()).expect("mock uri");
	Endpoints {
		web: url.clone(),
		locate_upload: url,
	}
}

fn shape1(extra: &str) -> String {
	format!(
		r#"<!doctype html><html><head><script>var templateData = {{"bdstoken":"{BDS}","jsToken":"{JS}"{extra}}};</script></head><body></body></html>"#
	)
}

async fn serve_main(server: &MockServer, html: String) {
	Mock::given(method("GET"))
		.and(path("/main"))
		.respond_with(ResponseTemplate::new(200).set_body_raw(html, "text/html"))
		.mount(server)
		.await;
}

async fn connected() -> (MockServer, Client) {
	let server = MockServer::start().await;
	serve_main(&server, shape1("")).await;
	let client = Client::connect_with(creds(), endpoints(&server))
		.await
		.expect("connect");
	(server, client)
}

fn form(req: &Request) -> Vec<(String, String)> {
	url::form_urlencoded::parse(&req.body).into_owned().collect()
}

fn form_value(req: &Request, key: &str) -> Option<String> {
	form(req).into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

async fn requests_to(server: &MockServer, p: &str) -> Vec<Request> {
	server
		.received_requests()
		.await
		.unwrap_or_default()
		.into_iter()
		.filter(|r| r.url.path() == p)
		.collect()
}

struct NoProgress;
impl Progress for NoProgress {
	fn advanced(&self, _: u64, _: u64) {}
}

struct Recorder(Mutex<Vec<(u64, u64)>>);
impl Progress for Recorder {
	fn advanced(&self, done: u64, total: u64) {
		self.0.lock().expect("lock").push((done, total));
	}
}

struct CancelAfterFirst(Cancel);
impl Progress for CancelAfterFirst {
	fn advanced(&self, done: u64, _: u64) {
		if done > 0 {
			self.0.cancel();
		}
	}
}

fn md5_hex(data: &[u8]) -> String {
	format!("{:x}", Md5::digest(data))
}

fn test_bytes(len: usize) -> Vec<u8> {
	(0..len).map(|i| (i % 251) as u8).collect()
}

// ---- sign-in ----

#[tokio::test]
async fn tokens_from_template_data_and_new_domain() {
	let server = MockServer::start().await;
	serve_main(
		&server,
		shape1(r#","newDomain":{"origin":"https://www.1024terabox.com"}"#),
	)
	.await;
	let client = Client::connect_with(creds(), endpoints(&server))
		.await
		.expect("connect");
	assert_eq!(client.api_host(), "https://www.1024terabox.com");
}

#[tokio::test]
async fn api_host_is_final_origin_without_new_domain() {
	let (server, client) = connected().await;
	assert_eq!(client.api_host(), server.uri());
}

#[tokio::test]
async fn token_from_encoded_script() {
	let server = MockServer::start().await;
	let script: String = format!("fn(\"{JS}\")").bytes().map(|b| format!("%{b:02X}")).collect();
	let html = format!(
		r#"<html><script>var templateData = {{"bdstoken":"{BDS}","jsToken":""}};</script><script>function fn(a){{window.jsToken=a}};eval(decodeURIComponent("{script}"))</script></html>"#
	);
	serve_main(&server, html).await;
	Mock::given(method("GET"))
		.and(path("/api/quota"))
		.and(query_param("jsToken", JS))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"total":10,"used":3}"#))
		.mount(&server)
		.await;
	let client = Client::connect_with(creds(), endpoints(&server))
		.await
		.expect("connect");
	let q = client.quota().await.expect("quota");
	assert_eq!((q.total, q.used), (10, 3));
}

// The live page (2026-12) runs the encoded script through backticks and also stores it, still encoded,
// as __INITIAL_STATE__.jsToken. Taking that text as the token made every protected write fail with 4000023.
#[tokio::test]
async fn token_from_live_page_shape() {
	let server = MockServer::start().await;
	let script: String = format!("function fn(a){{window.jsToken = a}};fn(\"{JS}\")")
		.bytes()
		.map(|b| {
			if b.is_ascii_alphanumeric() {
				(b as char).to_string()
			} else {
				format!("%{b:02X}")
			}
		})
		.collect();
	let html = format!(
		r#"<html><script>try {{eval(decodeURIComponent(`{script}`)) }} catch(ex) {{}}</script><script>window.__INITIAL_STATE__={{"lang":"en","jsToken":"{script}","bdstoken":"{BDS}"}}</script></html>"#
	);
	serve_main(&server, html).await;
	Mock::given(method("GET"))
		.and(path("/api/quota"))
		.and(query_param("jsToken", JS))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"total":10,"used":3}"#))
		.mount(&server)
		.await;
	let client = Client::connect_with(creds(), endpoints(&server))
		.await
		.expect("connect");
	let q = client.quota().await.expect("quota");
	assert_eq!((q.total, q.used), (10, 3));
}

#[tokio::test]
async fn token_from_plain_assignment_and_initial_state() {
	let server = MockServer::start().await;
	let token = "QmFzZTY0VG9rZW5WYWx1ZUZvclRlc3RpbmdQdXJwb3Nlcw==";
	let html = format!(
		r#"<html><script>window.__INITIAL_STATE__ = {{"user":{{"name":"x","bdstoken":"{BDS}"}}}};</script><script>window.jsToken = "{token}";</script></html>"#
	);
	serve_main(&server, html).await;
	Mock::given(method("POST"))
		.and(path("/api/create"))
		.and(query_param("jsToken", token))
		.and(query_param("bdstoken", BDS))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"fs_id":"77","path":"/new"}"#))
		.mount(&server)
		.await;
	let client = Client::connect_with(creds(), endpoints(&server))
		.await
		.expect("connect");
	let e = client.create_folder("/new").await.expect("create");
	assert_eq!(e.fs_id, 77);
}

#[tokio::test]
async fn signed_out_page() {
	let server = MockServer::start().await;
	serve_main(
		&server,
		r#"<html><title>Log in</title><script>var templateData = {"bdstoken":"","jsToken":""};</script></html>"#.into(),
	)
	.await;
	let err = Client::connect_with(creds(), endpoints(&server))
		.await
		.err()
		.expect("must fail");
	assert!(matches!(err, Error::SignedOut), "{err:?}");
}

#[tokio::test]
async fn redirect_to_login_is_signed_out() {
	let server = MockServer::start().await;
	Mock::given(method("GET"))
		.and(path("/main"))
		.respond_with(ResponseTemplate::new(302).insert_header("location", "/login?redirect=main"))
		.mount(&server)
		.await;
	Mock::given(method("GET"))
		.and(path("/login"))
		.respond_with(ResponseTemplate::new(200).set_body_string("<html>sign in</html>"))
		.mount(&server)
		.await;
	let err = Client::connect_with(creds(), endpoints(&server))
		.await
		.err()
		.expect("must fail");
	assert!(matches!(err, Error::SignedOut), "{err:?}");
}

#[tokio::test]
async fn missing_js_token_is_reported() {
	let server = MockServer::start().await;
	serve_main(
		&server,
		format!(r#"<script>var templateData = {{"bdstoken":"{BDS}"}};</script>"#),
	)
	.await;
	let err = Client::connect_with(creds(), endpoints(&server))
		.await
		.err()
		.expect("must fail");
	assert!(matches!(err, Error::TokenMissing("jsToken")), "{err:?}");
}

#[test]
fn credentials_debug_hides_cookie() {
	let shown = format!("{:?}", creds());
	assert!(!shown.contains("SECRETCOOKIEVALUE123"));
}

// ---- calls ----

#[tokio::test]
async fn quota_sends_session_and_common_params() {
	let (server, client) = connected().await;
	Mock::given(method("GET"))
		.and(path("/api/quota"))
		.and(query_param("app_id", "250528"))
		.and(query_param("web", "1"))
		.and(query_param("channel", "dubox"))
		.and(query_param("clienttype", "0"))
		.and(query_param("jsToken", JS))
		.and(header("cookie", COOKIE))
		.and(header("user-agent", UA))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"total":"1024","used":512,"free":512}"#))
		.mount(&server)
		.await;
	let q = client.quota().await.expect("quota");
	assert_eq!((q.total, q.used), (1024, 512));
}

#[tokio::test]
async fn errno_minus_6_is_signed_out() {
	let (server, client) = connected().await;
	Mock::given(path("/api/quota"))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":-6}"#))
		.mount(&server)
		.await;
	assert!(matches!(client.quota().await, Err(Error::SignedOut)));
}

#[tokio::test]
async fn html_answer_is_signed_out() {
	let (server, client) = connected().await;
	Mock::given(path("/api/quota"))
		.respond_with(ResponseTemplate::new(200).set_body_string("<!doctype html><html></html>"))
		.mount(&server)
		.await;
	assert!(matches!(client.quota().await, Err(Error::SignedOut)));
}

// A busy server's 502 page once signed a user out in the middle of an overnight upload.
#[tokio::test]
async fn error_page_is_not_signed_out() {
	let (server, client) = connected().await;
	Mock::given(path("/api/quota"))
		.respond_with(ResponseTemplate::new(502).set_body_string("<html><body>502 Bad Gateway</body></html>"))
		.mount(&server)
		.await;
	assert!(matches!(client.quota().await, Err(Error::BadResponse { .. })));
}

#[tokio::test]
async fn other_errno_is_api_error() {
	let (server, client) = connected().await;
	Mock::given(path("/api/quota"))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":31066,"errmsg":"not found"}"#))
		.mount(&server)
		.await;
	match client.quota().await {
		Err(e @ Error::Api { errno: 31066, .. }) => assert_eq!(e.to_string(), "TeraBox refused quota (error 31066)"),
		other => panic!("unexpected {other:?}"),
	}
}

fn list_page(start: usize, count: usize) -> String {
	let items: Vec<String> = (start..start + count)
		.map(|i| {
			format!(
				r#"{{"fs_id":{i},"path":"/d/f{i}","server_filename":"f{i}","size":"{i}","isdir":{},"server_mtime":1700000000,"category":6}}"#,
				u8::from(i % 2 == 0)
			)
		})
		.collect();
	format!(r#"{{"errno":0,"list":[{}]}}"#, items.join(","))
}

#[tokio::test]
async fn list_reads_all_pages() {
	let (server, client) = connected().await;
	Mock::given(path("/api/list"))
		.and(query_param("start", "0"))
		.and(query_param("limit", "500"))
		.and(query_param("dir", "/d"))
		.respond_with(ResponseTemplate::new(200).set_body_string(list_page(0, 500)))
		.expect(1)
		.mount(&server)
		.await;
	Mock::given(path("/api/list"))
		.and(query_param("start", "500"))
		.respond_with(ResponseTemplate::new(200).set_body_string(list_page(500, 3)))
		.expect(1)
		.mount(&server)
		.await;
	let entries = client.list("/d").await.expect("list");
	assert_eq!(entries.len(), 503);
	assert_eq!(entries[502].name, "f502");
	assert_eq!(entries[502].size, 502);
	assert!(entries[502].is_dir);
	assert!(!entries[501].is_dir);
	assert_eq!(entries[1].modified, 1_700_000_000);
}

#[tokio::test]
async fn create_folder_posts_form() {
	let (server, client) = connected().await;
	Mock::given(method("POST"))
		.and(path("/api/create"))
		.and(query_param("bdstoken", BDS))
		.respond_with(
			ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"fs_id":123,"path":"/a/New","ctime":1700000001}"#),
		)
		.mount(&server)
		.await;
	let e = client.create_folder("/a/New").await.expect("create");
	assert_eq!(e.fs_id, 123);
	assert_eq!(e.name, "New");
	assert!(e.is_dir);
	assert_eq!(e.modified, 1_700_000_001);
	let reqs = requests_to(&server, "/api/create").await;
	assert_eq!(form_value(&reqs[0], "path").as_deref(), Some("/a/New"));
	assert_eq!(form_value(&reqs[0], "isdir").as_deref(), Some("1"));
	assert_eq!(form_value(&reqs[0], "size").as_deref(), Some("0"));
	assert_eq!(form_value(&reqs[0], "block_list").as_deref(), Some("[]"));
}

#[tokio::test]
async fn delete_sends_plain_filelist() {
	let (server, client) = connected().await;
	Mock::given(method("POST"))
		.and(path("/api/filemanager"))
		.and(query_param("opera", "delete"))
		.and(query_param("async", "2"))
		.and(query_param("onnest", "fail"))
		.and(query_param("bdstoken", BDS))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"taskid":0}"#))
		.expect(1)
		.mount(&server)
		.await;
	client
		.delete(&["/a/b c.pdf".to_string(), "/a/c".to_string()])
		.await
		.expect("delete");
	let reqs = requests_to(&server, "/api/filemanager").await;
	assert_eq!(
		form_value(&reqs[0], "filelist").as_deref(),
		Some(r#"["/a/b c.pdf","/a/c"]"#)
	);
}

#[tokio::test]
async fn delete_polls_async_task() {
	let (server, client) = connected().await;
	Mock::given(path("/api/filemanager"))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"taskid":"9876"}"#))
		.mount(&server)
		.await;
	Mock::given(path("/api/taskquery"))
		.and(query_param("taskid", "9876"))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"status":"success"}"#))
		.expect(1)
		.mount(&server)
		.await;
	client.delete(&["/x".to_string()]).await.expect("delete");
}

// ---- upload ----

struct BlockMd5s(Vec<String>);
impl Respond for BlockMd5s {
	fn respond(&self, req: &Request) -> ResponseTemplate {
		let seq = req
			.url
			.query_pairs()
			.find(|(k, _)| k == "partseq")
			.and_then(|(_, v)| v.parse::<usize>().ok())
			.and_then(|i| self.0.get(i).cloned());
		match seq {
			Some(md5) => ResponseTemplate::new(200).set_body_string(format!(r#"{{"md5":"{md5}"}}"#)),
			None => ResponseTemplate::new(400),
		}
	}
}

async fn mount_upload_host(server: &MockServer) {
	Mock::given(method("GET"))
		.and(path("/rest/2.0/pcs/file"))
		.and(query_param("method", "locateupload"))
		.respond_with(ResponseTemplate::new(200).set_body_string(format!(r#"{{"host":"{}"}}"#, server.uri())))
		.mount(server)
		.await;
}

fn temp_file(len: usize) -> (tempfile::TempDir, std::path::PathBuf, Vec<u8>) {
	let dir = tempfile::tempdir().expect("tempdir");
	let p = dir.path().join("big.bin");
	let data = test_bytes(len);
	std::fs::write(&p, &data).expect("write");
	(dir, p, data)
}

#[tokio::test]
async fn upload_sends_only_needed_blocks() {
	let (server, client) = connected().await;
	let (_dir, local, data) = temp_file(2 * BLOCK + BLOCK / 4);
	let md5s: Vec<String> = data.chunks(BLOCK).map(md5_hex).collect();
	assert_eq!(md5s.len(), 3);
	let md5_json = serde_json::to_string(&md5s).expect("json");

	mount_upload_host(&server).await;
	Mock::given(method("POST"))
		.and(path("/api/precreate"))
		.respond_with(
			ResponseTemplate::new(200)
				.set_body_string(r#"{"errno":0,"uploadid":"UP1","return_type":1,"block_list":[0,"2"]}"#),
		)
		.mount(&server)
		.await;
	Mock::given(method("POST"))
		.and(path("/rest/2.0/pcs/superfile2"))
		.and(query_param("uploadid", "UP1"))
		.and(query_param("path", "/dst/big.bin"))
		.and(header("cookie", COOKIE))
		.respond_with(BlockMd5s(md5s.clone()))
		.mount(&server)
		.await;
	Mock::given(method("POST"))
		.and(path("/api/create"))
		.and(body_string_contains("uploadid=UP1"))
		.respond_with(ResponseTemplate::new(200).set_body_string(
			r#"{"errno":0,"fs_id":555,"path":"/dst/big.bin","server_filename":"big.bin","size":9437184,"mtime":1700000002}"#,
		))
		.mount(&server)
		.await;

	let rec = Recorder(Mutex::new(Vec::new()));
	let result = client
		.upload(&local, "/dst/big.bin", &rec, &Cancel::default())
		.await
		.expect("upload");
	match result {
		Uploaded::Sent(e) => assert_eq!((e.fs_id, e.name.as_str()), (555, "big.bin")),
		other => panic!("unexpected {other:?}"),
	}

	let pre = requests_to(&server, "/api/precreate").await;
	assert_eq!(form_value(&pre[0], "block_list"), Some(md5_json.clone()));
	assert_eq!(form_value(&pre[0], "size"), Some(data.len().to_string()));
	assert_eq!(form_value(&pre[0], "target_path").as_deref(), Some(""));
	assert_eq!(form_value(&pre[0], "autoinit").as_deref(), Some("1"));

	let blocks = requests_to(&server, "/rest/2.0/pcs/superfile2").await;
	let seqs: Vec<String> = blocks
		.iter()
		.filter_map(|r| {
			r.url
				.query_pairs()
				.find(|(k, _)| k == "partseq")
				.map(|(_, v)| v.into_owned())
		})
		.collect();
	// Blocks go out in parallel, so they may arrive in either order.
	let mut sorted = seqs.clone();
	sorted.sort();
	assert_eq!(sorted, ["0", "2"]);
	let size_of = |seq: &str| {
		blocks[seqs.iter().position(|s| s == seq).expect("block sent")]
			.body
			.len()
	};
	assert!(size_of("0") > BLOCK);
	assert!(size_of("2") > BLOCK / 4 && size_of("2") < BLOCK);

	let create = requests_to(&server, "/api/create").await;
	assert_eq!(form_value(&create[0], "block_list"), Some(md5_json));
	let query: Vec<(String, String)> = create[0]
		.url
		.query_pairs()
		.map(|(k, v)| (k.into_owned(), v.into_owned()))
		.collect();
	assert!(query.contains(&("rtype".into(), "1".into())));
	assert!(query.contains(&("isdir".into(), "0".into())));
	assert_eq!(form_value(&create[0], "target_path").as_deref(), Some(""));

	let progress = rec.0.lock().expect("lock").clone();
	let total = data.len() as u64;
	// Progress is reported in 64 KiB pieces as bytes leave, and only ever grows here.
	let first = progress.first().expect("progress reported").0;
	assert_eq!(first, 64 * 1024);
	assert!(progress.windows(2).all(|w| w[0].0 <= w[1].0));
	assert_eq!(progress.last(), Some(&(total, total)));
}

#[tokio::test]
async fn rapid_upload_sends_no_blocks() {
	let (server, client) = connected().await;
	let (_dir, local, _) = temp_file(BLOCK + 10);
	mount_upload_host(&server).await;
	Mock::given(path("/api/precreate"))
		.respond_with(
			ResponseTemplate::new(200)
				.set_body_string(r#"{"errno":0,"uploadid":"UP2","return_type":2,"block_list":[]}"#),
		)
		.mount(&server)
		.await;
	Mock::given(path("/rest/2.0/pcs/superfile2"))
		.respond_with(ResponseTemplate::new(500))
		.expect(0)
		.mount(&server)
		.await;
	Mock::given(path("/api/create"))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"fs_id":9,"path":"/r.bin"}"#))
		.expect(1)
		.mount(&server)
		.await;
	let rec = Recorder(Mutex::new(Vec::new()));
	let result = client
		.upload(&local, "/r.bin", &rec, &Cancel::default())
		.await
		.expect("upload");
	assert!(matches!(result, Uploaded::AlreadyOnServer(_)));
	let total = (BLOCK + 10) as u64;
	assert_eq!(rec.0.lock().expect("lock").as_slice(), &[(total, total)]);
}

#[tokio::test]
async fn upload_cancel_stops_between_blocks() {
	let (server, client) = connected().await;
	// Six blocks: four go out at once, and none may start after the cancel.
	let (_dir, local, data) = temp_file(5 * BLOCK + 100);
	let md5s: Vec<String> = data.chunks(BLOCK).map(md5_hex).collect();
	mount_upload_host(&server).await;
	Mock::given(path("/api/precreate"))
		.respond_with(
			ResponseTemplate::new(200)
				.set_body_string(r#"{"errno":0,"uploadid":"UP3","return_type":1,"block_list":[0,1,2,3,4,5]}"#),
		)
		.mount(&server)
		.await;
	Mock::given(path("/rest/2.0/pcs/superfile2"))
		.respond_with(BlockMd5s(md5s))
		.mount(&server)
		.await;
	Mock::given(path("/api/create"))
		.respond_with(ResponseTemplate::new(500))
		.expect(0)
		.mount(&server)
		.await;
	let cancel = Cancel::default();
	let progress = CancelAfterFirst(cancel.clone());
	let err = client
		.upload(&local, "/c.bin", &progress, &cancel)
		.await
		.expect_err("must fail");
	assert!(matches!(err, Error::Cancelled), "{err:?}");
	assert!(requests_to(&server, "/rest/2.0/pcs/superfile2").await.len() <= 4);
}

// ---- download ----

async fn mount_dlink(server: &MockServer, fs_id: u64) {
	Mock::given(path("/api/filemetas"))
		.and(query_param("dlink", "1"))
		.and(query_param("fsids", format!("[\"{fs_id}\"]")))
		.respond_with(ResponseTemplate::new(200).set_body_string(format!(
			r#"{{"errno":0,"info":[{{"fs_id":{fs_id},"dlink":"{}/file/blob?sign=abc"}}]}}"#,
			server.uri()
		)))
		.mount(server)
		.await;
}

fn entry(fs_id: u64, size: u64) -> Entry {
	Entry {
		fs_id,
		path: "/blob.bin".into(),
		name: "blob.bin".into(),
		is_dir: false,
		size,
		modified: 0,
		..Entry::default()
	}
}

#[tokio::test]
async fn download_resumes_from_part_file() {
	let (server, client) = connected().await;
	let data = test_bytes(10_000);
	mount_dlink(&server, 42).await;
	Mock::given(method("GET"))
		.and(path("/file/blob"))
		.and(header("range", "bytes=4000-"))
		.and(header("cookie", COOKIE))
		.respond_with(
			ResponseTemplate::new(206)
				.insert_header("content-range", "bytes 4000-9999/10000")
				.set_body_bytes(data[4000..].to_vec()),
		)
		.expect(1)
		.mount(&server)
		.await;
	let dir = tempfile::tempdir().expect("tempdir");
	let local = dir.path().join("blob.bin");
	let part = tern_core::part_path(&local, 42);
	std::fs::write(&part, &data[..4000]).expect("write part");

	client
		.download(&entry(42, data.len() as u64), &local, &NoProgress, &Cancel::default())
		.await
		.expect("download");
	assert_eq!(std::fs::read(&local).expect("read"), data);
	assert!(!part.exists());
}

#[tokio::test]
async fn download_from_scratch() {
	let (server, client) = connected().await;
	let data = test_bytes(3000);
	mount_dlink(&server, 7).await;
	Mock::given(method("GET"))
		.and(path("/file/blob"))
		.respond_with(ResponseTemplate::new(200).set_body_bytes(data.clone()))
		.mount(&server)
		.await;
	let dir = tempfile::tempdir().expect("tempdir");
	let local = dir.path().join("blob.bin");
	let rec = Recorder(Mutex::new(Vec::new()));
	client
		.download(&entry(7, 3000), &local, &rec, &Cancel::default())
		.await
		.expect("download");
	assert_eq!(std::fs::read(&local).expect("read"), data);
	assert_eq!(rec.0.lock().expect("lock").last(), Some(&(3000, 3000)));
	let fetches = requests_to(&server, "/file/blob").await;
	assert!(fetches[0].headers.get("range").is_none());
}

#[tokio::test]
async fn download_never_overwrites() {
	let (server, client) = connected().await;
	mount_dlink(&server, 1).await;
	let dir = tempfile::tempdir().expect("tempdir");
	let local = dir.path().join("blob.bin");
	std::fs::write(&local, b"mine").expect("write");
	let err = client
		.download(&entry(1, 10), &local, &NoProgress, &Cancel::default())
		.await
		.expect_err("must fail");
	assert!(matches!(err, Error::Exists(_)), "{err:?}");
	assert_eq!(std::fs::read(&local).expect("read"), b"mine");
	assert!(requests_to(&server, "/api/filemetas").await.is_empty());
}

// ---- diagnostics ----

#[tokio::test]
async fn check_never_leaks_secrets() {
	let (server, client) = connected().await;
	Mock::given(path("/api/quota"))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":0,"total":100,"used":1}"#))
		.mount(&server)
		.await;
	Mock::given(path("/api/list"))
		.respond_with(ResponseTemplate::new(200).set_body_string(
			r#"{"errno":0,"list":[{"fs_id":5,"path":"/d","server_filename":"d","isdir":1},{"fs_id":6,"path":"/f","server_filename":"f","isdir":0,"size":3}]}"#,
		))
		.mount(&server)
		.await;
	Mock::given(path("/api/filemetas"))
		.respond_with(ResponseTemplate::new(500).set_body_string("oops"))
		.mount(&server)
		.await;
	let steps = client.check().await;
	assert_eq!(steps.len(), 5);
	assert!(steps[1].ok && steps[2].ok);
	assert!(!steps[3].ok);
	let all = serde_json::to_string(&steps).expect("json");
	for secret in ["SECRETCOOKIEVALUE123", JS, BDS] {
		assert!(!all.contains(secret), "check output leaked a secret: {all}");
	}
}

// A part left by a different file with the same name must not be joined onto this one.
#[tokio::test]
async fn part_of_another_file_is_not_resumed() {
	let (server, client) = connected().await;
	let data = test_bytes(3000);
	mount_dlink(&server, 7).await;
	Mock::given(method("GET"))
		.and(path("/file/blob"))
		.respond_with(ResponseTemplate::new(200).set_body_bytes(data.clone()))
		.mount(&server)
		.await;
	let dir = tempfile::tempdir().expect("tempdir");
	let local = dir.path().join("blob.bin");
	std::fs::write(tern_core::part_path(&local, 99), vec![0xAA; 3000]).expect("write other part");
	client
		.download(&entry(7, 3000), &local, &NoProgress, &Cancel::default())
		.await
		.expect("download");
	assert_eq!(std::fs::read(&local).expect("read"), data);
}

// ---- ranged downloads ----

const BIG: usize = 40 * 1024 * 1024 + 123;

struct Ranged {
	data: Vec<u8>,
	// Requests answered so far; the first `fail` of them get a 503.
	seen: std::sync::atomic::AtomicUsize,
	fail: usize,
	ignore_range: bool,
}

impl Respond for Ranged {
	fn respond(&self, req: &Request) -> ResponseTemplate {
		let n = self.seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
		if n < self.fail {
			return ResponseTemplate::new(503);
		}
		let range = req
			.headers
			.get("range")
			.and_then(|v| v.to_str().ok())
			.unwrap_or_default();
		let Some((from, to)) = range.strip_prefix("bytes=").and_then(|r| r.split_once('-')) else {
			return ResponseTemplate::new(200).set_body_bytes(self.data.clone());
		};
		if self.ignore_range {
			return ResponseTemplate::new(200).set_body_bytes(self.data.clone());
		}
		let from: usize = from.parse().expect("from");
		let to: usize = to.parse().unwrap_or(self.data.len() - 1);
		ResponseTemplate::new(206)
			.insert_header("Content-Range", format!("bytes {from}-{to}/{}", self.data.len()))
			.set_body_bytes(self.data[from..=to].to_vec())
	}
}

async fn serve_ranged(server: &MockServer, data: &[u8], fail: usize, ignore_range: bool) {
	mount_dlink(server, 77).await;
	Mock::given(method("GET"))
		.and(path("/file/blob"))
		.respond_with(Ranged {
			data: data.to_vec(),
			seen: Default::default(),
			fail,
			ignore_range,
		})
		.mount(server)
		.await;
}

fn names_in(dir: &std::path::Path) -> Vec<String> {
	std::fs::read_dir(dir)
		.expect("dir")
		.map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
		.collect()
}

#[tokio::test]
async fn big_file_comes_in_ranges_and_survives_errors() {
	let (server, client) = connected().await;
	let data = test_bytes(BIG);
	serve_ranged(&server, &data, 2, false).await;
	let dir = tempfile::tempdir().expect("tempdir");
	let dest = dir.path().join("big.bin");
	client
		.download(&entry(77, BIG as u64), &dest, &NoProgress, &Cancel::default())
		.await
		.expect("download");
	assert!(std::fs::read(&dest).expect("read") == data);
	assert_eq!(names_in(dir.path()), vec!["big.bin"]);
}

#[tokio::test]
async fn big_file_continues_a_plain_part() {
	let (server, client) = connected().await;
	let data = test_bytes(BIG);
	serve_ranged(&server, &data, 0, false).await;
	let dir = tempfile::tempdir().expect("tempdir");
	let dest = dir.path().join("big.bin");
	let have = 20 * 1024 * 1024;
	std::fs::write(tern_core::part_path(&dest, 77), &data[..have]).expect("part");
	client
		.download(&entry(77, BIG as u64), &dest, &NoProgress, &Cancel::default())
		.await
		.expect("download");
	assert!(std::fs::read(&dest).expect("read") == data);
	for req in requests_to(&server, "/file/blob").await {
		let range = req.headers["range"].to_str().expect("range").to_string();
		let from: usize = range[6..].split('-').next().expect("from").parse().expect("number");
		assert!(from >= have, "{range} was already there");
	}
}

#[tokio::test]
async fn cancelled_ranges_resume_and_can_be_removed() {
	let (server, client) = connected().await;
	let data = test_bytes(BIG);
	serve_ranged(&server, &data, 0, false).await;
	let dir = tempfile::tempdir().expect("tempdir");
	let dest = dir.path().join("big.bin");
	let cancel = Cancel::default();
	let stopped = client
		.download(
			&entry(77, BIG as u64),
			&dest,
			&CancelAfterFirst(cancel.clone()),
			&cancel,
		)
		.await;
	assert!(matches!(stopped, Err(Error::Cancelled)));
	assert_eq!(names_in(dir.path()).len(), 2);
	client
		.download(&entry(77, BIG as u64), &dest, &NoProgress, &Cancel::default())
		.await
		.expect("resume");
	assert!(std::fs::read(&dest).expect("read") == data);

	std::fs::remove_file(&dest).expect("remove");
	let cancel = Cancel::default();
	let again = client
		.download(
			&entry(77, BIG as u64),
			&dest,
			&CancelAfterFirst(cancel.clone()),
			&cancel,
		)
		.await;
	assert!(matches!(again, Err(Error::Cancelled)));
	tern_core::remove_part(&dest, 77).await.expect("remove part");
	assert!(names_in(dir.path()).is_empty());
}

#[tokio::test]
async fn server_without_ranges_still_works() {
	let (server, client) = connected().await;
	let data = test_bytes(BIG);
	serve_ranged(&server, &data, 0, true).await;
	let dir = tempfile::tempdir().expect("tempdir");
	let dest = dir.path().join("big.bin");
	client
		.download(&entry(77, BIG as u64), &dest, &NoProgress, &Cancel::default())
		.await
		.expect("download");
	assert!(std::fs::read(&dest).expect("read") == data);
}

#[tokio::test]
async fn need_verify_is_its_own_error() {
	let (server, client) = connected().await;
	Mock::given(path("/api/quota"))
		.respond_with(ResponseTemplate::new(200).set_body_string(r#"{"errno":4000023,"errmsg":"need verify"}"#))
		.mount(&server)
		.await;
	assert!(matches!(client.quota().await, Err(Error::Verify)));
}

#[tokio::test]
async fn thumbnails_and_reads_for_quick_look() {
	let (server, client) = connected().await;
	let data = test_bytes(5000);
	serve_ranged(&server, &data, 0, false).await;
	let thumb = format!("{}/thumb?size=c140", server.uri());
	Mock::given(path("/api/list"))
		.respond_with(ResponseTemplate::new(200).set_body_string(format!(
			r#"{{"errno":0,"list":[{{"fs_id":77,"path":"/a.png","size":5000,"thumbs":{{"url1":"{thumb}","url3":"{thumb}"}}}},{{"fs_id":78,"path":"/b.txt"}}]}}"#
		)))
		.mount(&server)
		.await;
	Mock::given(path("/thumb"))
		.respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1, 2, 3]))
		.mount(&server)
		.await;
	let list = client.list("/").await.expect("list");
	assert_eq!((list[0].has_thumb, list[1].has_thumb), (true, false));
	assert!(!serde_json::to_string(&list[0]).expect("json").contains("size=c140"));
	let small = &list[0].thumbs.as_ref().expect("thumbs").small;
	assert_eq!(client.thumbnail(small).await.expect("thumb").as_ref(), [1, 2, 3]);
	// The image host is not TeraBox's here, so it must not get the cookie.
	assert!(!requests_to(&server, "/thumb").await[0].headers.contains_key("cookie"));

	let (part, total) = client.read(77, 100, Some(200)).await.expect("read");
	assert_eq!((part.as_ref(), total), (&data[100..200], 5000));
	client.read(77, 200, Some(300)).await.expect("read");
	assert_eq!(
		requests_to(&server, "/api/filemetas").await.len(),
		1,
		"the link is reused"
	);
}
