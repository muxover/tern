// Which bytes of a part file are really there. A file fetched in several ranges has holes until it is
// done, so its length says nothing; this map sits beside it and only ever claims bytes already on disk.
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::fs;

use crate::Error;

pub(crate) const RANGE_SIZE: u64 = 8 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct RangeMap {
	total: u64,
	range: u64,
	// Bytes present from the start of each range.
	have: Vec<u64>,
}

impl RangeMap {
	// `prefix` is how much of the file is already there in one piece, as v0.1.0 left it.
	pub fn new(total: u64, prefix: u64) -> Self {
		let count = total.div_ceil(RANGE_SIZE);
		let have = (0..count)
			.map(|i| {
				prefix
					.saturating_sub(i * RANGE_SIZE)
					.min(RANGE_SIZE)
					.min(total - i * RANGE_SIZE)
			})
			.collect();
		RangeMap {
			total,
			range: RANGE_SIZE,
			have,
		}
	}

	// The next byte wanted and the end (exclusive) of range `i`.
	pub fn span(&self, i: usize) -> (u64, u64) {
		let start = i as u64 * self.range;
		(start + self.have[i], (start + self.range).min(self.total))
	}

	pub fn missing(&self) -> Vec<usize> {
		(0..self.have.len())
			.filter(|&i| {
				let (from, to) = self.span(i);
				from < to
			})
			.collect()
	}

	pub fn done(&self) -> u64 {
		self.have.iter().sum()
	}

	pub fn set_next(&mut self, i: usize, next: u64) {
		self.have[i] = next - i as u64 * self.range;
	}

	fn valid(&self, total: u64) -> bool {
		self.total == total
			&& self.range == RANGE_SIZE
			&& self.have.len() as u64 == total.div_ceil(RANGE_SIZE)
			&& (0..self.have.len()).all(|i| {
				let (from, to) = self.span(i);
				from <= to
			})
	}

	// None when there is no map; a map that can't be trusted is an Err(()) so the caller starts over.
	pub async fn load(part: &Path, total: u64) -> Result<Option<Result<RangeMap, ()>>, Error> {
		let raw = match fs::read(map_path(part)).await {
			Ok(raw) => raw,
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
			Err(e) => return Err(e.into()),
		};
		Ok(Some(
			serde_json::from_slice::<RangeMap>(&raw)
				.ok()
				.filter(|m| m.valid(total))
				.ok_or(()),
		))
	}

	pub async fn save(&self, part: &Path) -> Result<(), Error> {
		let path = map_path(part);
		let mut tmp: OsString = path.clone().into_os_string();
		tmp.push("~");
		let raw = serde_json::to_vec(self).map_err(std::io::Error::other)?;
		fs::write(&tmp, raw).await?;
		fs::rename(&tmp, &path).await?;
		Ok(())
	}
}

pub(crate) fn map_path(part: &Path) -> PathBuf {
	let mut s: OsString = part.as_os_str().to_owned();
	s.push("-map");
	PathBuf::from(s)
}

pub(crate) async fn remove_if_there(path: &Path) -> Result<(), Error> {
	match fs::remove_file(path).await {
		Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
		_ => Ok(()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_old_part_file_counts_as_a_prefix() {
		let map = RangeMap::new(RANGE_SIZE * 2 + 10, RANGE_SIZE + 5);
		assert_eq!(map.done(), RANGE_SIZE + 5);
		assert_eq!(map.missing(), vec![1, 2]);
		assert_eq!(map.span(1), (RANGE_SIZE + 5, RANGE_SIZE * 2));
		assert_eq!(map.span(2), (RANGE_SIZE * 2, RANGE_SIZE * 2 + 10));
	}

	#[test]
	fn a_map_of_another_size_is_refused() {
		let map = RangeMap::new(RANGE_SIZE * 2, 0);
		assert!(map.valid(RANGE_SIZE * 2));
		assert!(!map.valid(RANGE_SIZE * 2 + 1));
	}
}
