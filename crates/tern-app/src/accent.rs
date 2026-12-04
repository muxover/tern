use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

// Windows keeps the accent as 0xAABBGGRR.
pub fn system_accent() -> Option<String> {
	let dwm = RegKey::predef(HKEY_CURRENT_USER)
		.open_subkey(r"Software\Microsoft\Windows\DWM")
		.ok()?;
	let abgr: u32 = dwm.get_value("AccentColor").ok()?;
	let (r, g, b) = (abgr & 0xff, (abgr >> 8) & 0xff, (abgr >> 16) & 0xff);
	Some(format!("#{r:02x}{g:02x}{b:02x}"))
}

// Mica needs Windows 11 (build 22000 or later); Windows 10 keeps a solid window.
pub fn has_mica() -> bool {
	let Ok(key) =
		RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
	else {
		return false;
	};
	key.get_value::<String, _>("CurrentBuildNumber")
		.ok()
		.and_then(|b| b.parse::<u32>().ok())
		.is_some_and(|b| b >= 22000)
}
