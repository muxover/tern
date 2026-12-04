// One upload speed limit for the whole app, shared by every block in flight, so a big upload can be
// told to leave room on a slow line for everything else.
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

// Bytes per second; 0 means no limit.
static RATE: AtomicU64 = AtomicU64::new(0);
static BUCKET: Mutex<Option<Bucket>> = Mutex::new(None);

struct Bucket {
	tokens: f64,
	at: Instant,
}

pub fn set_upload_limit(bytes_per_sec: u64) {
	RATE.store(bytes_per_sec, Ordering::SeqCst);
	// A new limit starts from an empty bucket, so it takes hold at once.
	*BUCKET.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

pub fn upload_limit() -> u64 {
	RATE.load(Ordering::SeqCst)
}

// Waits until `n` bytes may be sent under the current limit.
pub(crate) async fn take(n: usize) {
	loop {
		let rate = RATE.load(Ordering::SeqCst);
		if rate == 0 {
			return;
		}
		let wait = reserve(rate as f64, n as f64, Instant::now());
		if wait.is_zero() {
			return;
		}
		tokio::time::sleep(wait).await;
	}
}

// Takes `n` bytes from the bucket if they are there (returns zero), or says how long until they are.
fn reserve(rate: f64, n: f64, now: Instant) -> Duration {
	let mut guard = BUCKET.lock().unwrap_or_else(|p| p.into_inner());
	// Half a second of burst, but never less than one piece, or a piece could wait forever.
	let cap = (rate / 2.0).max(n);
	let bucket = guard.get_or_insert(Bucket { tokens: 0.0, at: now });
	bucket.tokens = (bucket.tokens + now.duration_since(bucket.at).as_secs_f64() * rate).min(cap);
	bucket.at = now;
	if bucket.tokens >= n {
		bucket.tokens -= n;
		Duration::ZERO
	} else {
		Duration::from_secs_f64((n - bucket.tokens) / rate)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_bucket_paces_to_the_rate() {
		set_upload_limit(1000);
		let start = Instant::now();
		// Empty at first: 500 bytes at 1000 B/s means half a second.
		assert_eq!(reserve(1000.0, 500.0, start), Duration::from_millis(500));
		// Half a second later they are there.
		assert_eq!(
			reserve(1000.0, 500.0, start + Duration::from_millis(500)),
			Duration::ZERO
		);
		set_upload_limit(0);
	}
}
