//! Copy Darwin's mount table before its static buffer can be reused.

use umbra_core::{special_mount::Mount, ErrorKind, Result, UmbraError};

pub(crate) fn snapshot() -> Result<Vec<Mount>> {
    let mut entries = std::ptr::null_mut();
    // Darwin owns this buffer. The platform dispatch thread copies it immediately,
    // and no pointer into it escapes this function.
    let count = unsafe { libc::getmntinfo(&mut entries, libc::MNT_NOWAIT) };
    if count <= 0 || entries.is_null() {
        return Err(UmbraError::new(
            ErrorKind::Io,
            "platform.mount_table",
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let bytes = |name: &[libc::c_char]| {
        name.iter()
            .take_while(|&&byte| byte != 0)
            .map(|&byte| byte as u8)
            .collect()
    };
    // getmntinfo returned count initialized statfs entries.
    Ok(
        unsafe { std::slice::from_raw_parts(entries, count as usize) }
            .iter()
            .map(|entry| Mount {
                fs_type: bytes(&entry.f_fstypename),
                flags: u64::from(entry.f_flags),
                mount_point: bytes(&entry.f_mntonname),
            })
            .collect(),
    )
}
