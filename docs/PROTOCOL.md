# TeraBox web protocol

How Tern talks to TeraBox. TeraBox publishes no API, so this page describes the HTTP calls its own web interface makes, written from observed behaviour. It holds no TeraBox code.

Everything here can change without notice. When something breaks, the fix usually belongs on this page first and in `crates/tern-core/src/api.rs` second.

Status marks:

- **seen**: the call and its fields appear in the official client's network layer.
- **unconfirmed**: inferred, or the response shape has not been checked against a live account yet.

## Session

A session is three values plus the host they belong to.

| Value | Where it comes from | Used for |
|-------|---------------------|----------|
| `ndus` cookie | set by TeraBox when you sign in on the web page | every request (sent with the other `*.terabox.com` cookies) |
| `jsToken` | written into the main web page by a script; the page sets `window.jsToken` | query parameter on almost every request |
| `bdstoken` | the page's `templateData` (or `__INITIAL_STATE__`) object | query parameter on writes: create, delete, move |

Tern gets the cookies by letting you sign in on the real TeraBox page inside its own window, then reads them from that window's cookie store. It never sees your password.

To get the two tokens it downloads the signed-in main page (`https://www.terabox.com/main`) with those cookies and reads them out of the HTML (unconfirmed: the exact encoding of the `jsToken` script). Known shapes to try, in order:

1. `templateData` JSON containing `"jsToken"` and `"bdstoken"` fields.
2. A URL-encoded script, decoded with `decodeURIComponent`, that calls a function with the token: `fn("<hex>")`.
3. Any `jsToken` assignment followed by a long hex or base64 string.

The page may redirect to a regional host (for example `www.1024terabox.com`). The final host after redirects is the API host for the session. `templateData.newDomain.origin`, when present, is the authoritative value.

The `User-Agent` must be the same one the sign-in window used. Tern sets one fixed desktop Edge string on both.

## Common query parameters (seen)

Sent on every API call:

```text
app_id=250528&web=1&channel=dubox&clienttype=0&jsToken=<jsToken>
```

Responses are JSON with `errno`. `0` means success. Anything else is an error; `-6` and `errno` values in the 9000 range generally mean the session is gone (unconfirmed). `4000023` ("need verify") means a stale `jsToken` or a captcha waiting on the website; fresh tokens fix the first (seen). A response that is HTML instead of JSON means the session or `jsToken` was rejected.

## Calls

### Quota (seen, unconfirmed shape)

`GET /api/quota?checkexpire=1&checkfree=1` returns `total`, `used`, `free` in bytes.

### List a folder (seen)

`GET /api/list?dir=<path>&order=name&desc=0&start=<n>&limit=<n>&showempty=1`

- `list[]`: `fs_id`, `path`, `server_filename`, `size`, `isdir` (0 or 1), `server_mtime`, `category`.
- `thumbs`: for images and some videos, the same picture in growing sizes as `icon`, `url1`, `url2`, `url3`. Signed links, no cookies needed (unconfirmed).
- Page with `start` and `limit` (the web client uses `limit=500`). A page shorter than `limit` is the last one.

### Create a folder (seen)

`POST /api/create?bdstoken=<bdstoken>` with a form body:

```text
path=<full path>&isdir=1&size=0&block_list=[]
```

Returns the new folder's `fs_id` and `path`.

### Delete (seen)

`POST /api/filemanager?opera=delete&async=1&bdstoken=<bdstoken>` with a form body:

```text
filelist=["/a/b.pdf","/a/c"]
```

The web client URL-encodes each path inside the JSON array before it serializes it (seen). `async=1` may return a `taskid` to poll with `/api/taskquery?taskid=<id>`; small deletes finish at once (unconfirmed).

### Upload (seen)

Files are cut into 4 MiB blocks (4,194,304 bytes; the last one may be shorter). Each block has an MD5, lowercase hex.

1. **Find an upload host.** `GET https://d.terabox.com/rest/2.0/pcs/file?method=locateupload&app_id=250528` returns upload hosts (unconfirmed shape: `host` or a `servers[]` list of `{server}` URLs). If it fails, retry on the API host itself.
2. **Precreate.** `POST /api/precreate` with a form body:

   ```text
   path=<full remote path>&size=<bytes>&autoinit=1&target_path=<parent dir>
   &block_list=["md5 of block 0","md5 of block 1",...]&local_mtime=<unix seconds>
   ```

   Returns `uploadid`, `return_type` and `block_list` (indexes of the blocks the server still needs). `return_type` other than `1` means the server already has this content and the file is complete (rapid upload): skip to step 4, or stop if the response already holds the file's `fs_id`.
3. **Send blocks.** For each needed index `i`, `POST https://<upload host>/rest/2.0/pcs/superfile2?method=upload&app_id=250528&channel=dubox&clienttype=0&web=1&path=<path>&uploadid=<id>&uploadsign=0&partseq=<i>` as `multipart/form-data` with one field `file` holding the block bytes. Returns `{"md5": "..."}`; it must match the block's MD5.
4. **Create.** `POST /api/create?bdstoken=<bdstoken>` with a form body:

   ```text
   path=<path>&size=<bytes>&uploadid=<id>&block_list=[...all md5s in order...]
   &isdir=0&rtype=<n>&target_path=<parent dir>&local_mtime=<unix seconds>
   ```

   `rtype` decides what happens when the name exists: `1` keeps both by renaming the new file (the web client's default), `3` overwrites (unconfirmed). Tern checks the folder listing first and skips files that already exist with the same size, so it sends `rtype=1`. To replace a file it uploads the new one this way too, then deletes the old one and renames.

Error `31233` on some uploads has no known cause; sending the file again works (seen).

### Download (seen)

1. **Get a download link.** `GET /api/filemetas?dlink=1&fsids=["<fs_id>"]` returns `info[]` with `dlink` for each file.
2. **Fetch the link** with the same cookies and `User-Agent`. It answers byte ranges (`Range: bytes=<from>-`), so an interrupted download continues from its partial file, and a big one can be fetched in several ranges at once. Links expire after a few hours (unconfirmed); get a fresh one for each attempt.

The web client also has `/api/download`, which needs a signature computed by code the server sends (`/api/home/info` returns `sign1`, `sign2` as JavaScript source, `sign3`, `timestamp`). Tern does not run server-sent code and does not use it.

## Limits

- Free accounts: 4 GB per file, slower transfers. Tern does not try to get around either.
- Heavy use (hundreds of GB in a day) can trigger a captcha on the web page, after which `jsToken` stops working until you sign in again in the window and solve it.
