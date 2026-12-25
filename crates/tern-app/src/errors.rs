use tern_core::Error;

// What a person reads when something goes wrong: what happened and what to do, not the protocol.
pub fn plain(e: &Error) -> String {
	match e {
		Error::Http(_) => "Couldn't reach TeraBox. Check your internet, then try again.".into(),
		Error::BadResponse { detail, .. } if detail.contains("stalled") => {
			"The connection stopped moving. Check your internet, then try again.".into()
		}
		Error::BadResponse { detail, .. } if detail.contains("did not finish in time") => {
			"TeraBox is still working on it. Refresh in a moment to see the result.".into()
		}
		Error::BadResponse { call, .. } => {
			format!(
				"TeraBox answered in a way Tern didn't expect ({call}). Try again. If it keeps happening, TeraBox may have changed something and Tern needs an update."
			)
		}
		Error::Api {
			errno: -8 | 12 | 31061, ..
		} => "An item with that name is already there.".into(),
		Error::Api { errno: -9 | 31066, .. } => "That item is no longer on TeraBox. Refresh to see the latest.".into(),
		// Tern's own words about a replacement that stopped partway.
		Error::Api {
			call: "replace",
			errno: -1,
			message,
		} => message.clone(),
		Error::Api { errno: -10, .. } => "Your TeraBox storage is full.".into(),
		// Names the step and keeps TeraBox's own words, so an unknown code can be traced from a screenshot.
		Error::Api { call, errno, message } => {
			let said = if message.is_empty() {
				String::new()
			} else {
				format!(": \"{message}\"")
			};
			format!("TeraBox refused this (step: {call}, error {errno}{said}). Try again in a moment.")
		}
		Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
			"The file was moved or deleted on this PC.".into()
		}
		Error::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied => {
			"Windows did not allow access to the file. It may be open in another app.".into()
		}
		Error::Io(io) if io.kind() == std::io::ErrorKind::StorageFull || io.raw_os_error() == Some(112) => {
			"This PC's disk is full. Free some space, then try again.".into()
		}
		Error::Io(io) => format!("Windows couldn't read or write a file on this PC ({io})."),
		other => other.to_string(),
	}
}
