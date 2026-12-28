//! The optional "Copy with Slipstream" entry in Explorer, and power actions.
use std::io;
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows_sys::Win32::System::Registry::*;

const KEYS: [&str; 2] = [r"Software\Classes\*\shell\Slipstream", r"Software\Classes\Directory\shell\Slipstream"];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn write(key: &str, name: &str, value: &str) -> io::Result<()> {
    let v = wide(value);
    let e = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), REG_SZ, v.as_ptr() as _, (v.len() * 2) as u32)
    };
    if e == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(e as i32)) }
}

/// Only the current user's settings are touched, so no administrator is needed.
pub fn set(on: bool) -> io::Result<()> {
    for k in KEYS {
        if on {
            let exe = std::env::current_exe()?.display().to_string();
            write(k, "", "Copy with Slipstream")?;
            write(k, "Icon", &exe)?;
            write(k, "MultiSelectModel", "Player")?;
            write(&format!(r"{k}\command"), "", &format!("\"{exe}\" \"%1\""))?;
        } else {
            let e = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(k).as_ptr()) };
            if e != 0 && e != 2 {
                return Err(io::Error::from_raw_os_error(e as i32));
            }
        }
    }
    Ok(())
}

pub fn is_set() -> bool {
    let mut h = std::ptr::null_mut();
    unsafe {
        let e = RegOpenKeyExW(HKEY_CURRENT_USER, wide(KEYS[0]).as_ptr(), 0, KEY_READ, &mut h);
        if e == 0 {
            RegCloseKey(h);
        }
        e == 0
    }
}

pub fn power(action: &str) {
    match action {
        // A minute's notice, which `shutdown /a` can cancel.
        "shutdown" => {
            let _ = Command::new("shutdown")
                .args(["/s", "/t", "60", "/c", "Slipstream has finished copying. Run shutdown /a to cancel."])
                .creation_flags(0x0800_0000)
                .spawn();
        }
        "sleep" => unsafe {
            windows_sys::Win32::System::Power::SetSuspendState(false, false, false);
        },
        _ => {}
    }
}
