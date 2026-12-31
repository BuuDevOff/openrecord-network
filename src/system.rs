//! What a program usually finds in its environment. OpenRecord starts plugins
//! with an empty one.

/// Put back what the network of Windows needs: without `SystemRoot` it finds
/// none of its own files, and no socket opens. Call it before any thread
/// starts.
pub fn prepare() {
    #[cfg(windows)]
    if std::env::var_os("SystemRoot").is_none() {
        if let Some(folder) = windows::folder() {
            std::env::set_var("SystemRoot", folder);
        }
    }
}

/// The name of this computer, empty when it has none.
pub fn computer_name() -> String {
    #[cfg(windows)]
    let asked = windows::name();
    #[cfg(not(windows))]
    let asked = std::fs::read_to_string("/etc/hostname").ok();
    let named = std::env::var(if cfg!(windows) {
        "COMPUTERNAME"
    } else {
        "HOSTNAME"
    });
    named.ok().or(asked).unwrap_or_default()
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use windows::core::PWSTR;
    use windows::Win32::System::SystemInformation::{
        ComputerNameDnsHostname, GetComputerNameExW, GetSystemWindowsDirectoryW,
    };

    pub fn folder() -> Option<String> {
        let mut path = [0; 260];
        // SAFETY: the function writes at most the length of the slice.
        let length = unsafe { GetSystemWindowsDirectoryW(Some(&mut path)) } as usize;
        let path = path.get(..length).filter(|path| !path.is_empty())?;
        String::from_utf16(path).ok()
    }

    pub fn name() -> Option<String> {
        let mut name = [0; 256];
        let mut length = name.len() as u32;
        let to = Some(PWSTR(name.as_mut_ptr()));
        // SAFETY: `length` says how many characters `name` holds, and then
        // how many were written.
        unsafe { GetComputerNameExW(ComputerNameDnsHostname, to, &raw mut length) }.ok()?;
        String::from_utf16(name.get(..length as usize)?).ok()
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn windows_says_where_it_is_and_what_it_is_called() {
            let folder = super::folder().unwrap();
            assert!(std::path::Path::new(&folder).join("System32").is_dir());
            assert!(!super::name().unwrap().is_empty());
        }
    }
}
