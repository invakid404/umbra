//! Path-free descriptor identity query for local directory records.
/// Offsets of `soi_linger` and `soi_rcv.sbi_timeo` in `struct socket_fdinfo`.
const LINGER_AT: usize = 190;
const TIMEOUT_AT: usize = 230;

#[cfg(target_os = "macos")]
pub fn query(
    task: umbra_core::TaskId,
    fd: umbra_core::TracedFd,
) -> std::io::Result<umbra_core::DescriptorInspection> {
    #[repr(C)]
    struct FileInfo {
        flags: u32,
        status: u32,
        offset: i64,
        kind: i32,
        guard: u32,
    }
    #[repr(C)]
    struct VnodeInfo {
        file: FileInfo,
        vnode: libc::vnode_info,
    }
    let pid =
        i32::try_from(task.0.native_id).map_err(|_| std::io::Error::other("invalid process"))?;
    let mut info: VnodeInfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<VnodeInfo>();
    let count = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd.0,
            1,
            (&mut info as *mut VnodeInfo).cast(),
            size as i32,
        )
    };
    if count == size as i32 {
        let stat = info.vnode.vi_stat;
        let kind = stat.vst_mode & libc::S_IFMT;
        if kind != libc::S_IFDIR {
            return Ok(umbra_core::DescriptorInspection::NonDirectory);
        }
        return Ok(umbra_core::DescriptorInspection::Directory(
            umbra_core::DescriptorIdentity {
                device: stat.vst_dev,
                inode: stat.vst_ino,
                birth_seconds: stat.vst_birthtime,
                birth_nanoseconds: stat.vst_birthtimensec,
                file_type: kind,
            },
        ));
    }
    // PROC_PIDFDSOCKETINFO is 3. The stand-in's mark is its unused linger time.
    #[repr(C, align(8))]
    struct SocketInfo([u8; 792]);
    let mut socket = SocketInfo([0; 792]);
    // SAFETY: the buffer has the size of struct socket_fdinfo.
    let count =
        unsafe { libc::proc_pidfdinfo(pid, fd.0, 3, (&mut socket as *mut SocketInfo).cast(), 792) };
    let short = |at: usize| u16::from_ne_bytes([socket.0[at], socket.0[at + 1]]);
    if count == 792 && short(LINGER_AT) == 0x4d31 && short(TIMEOUT_AT) == 0xe809 {
        return Ok(umbra_core::DescriptorInspection::Reserved);
    }
    // Distinguish a closed number from a non-vnode descriptor, without paths.
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut entries: Vec<libc::proc_fdinfo> =
        (0..(needed as usize / std::mem::size_of::<libc::proc_fdinfo>() + 32))
            .map(|_| unsafe { std::mem::zeroed() })
            .collect();
    let bytes = entries.len() * std::mem::size_of::<libc::proc_fdinfo>();
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            entries.as_mut_ptr().cast(),
            bytes as i32,
        )
    };
    if read <= 0
        || read as usize >= bytes
        || !(read as usize).is_multiple_of(std::mem::size_of::<libc::proc_fdinfo>())
    {
        return Err(std::io::Error::other(
            "descriptor inventory unavailable or truncated",
        ));
    }
    entries.truncate(read as usize / std::mem::size_of::<libc::proc_fdinfo>());
    match entries.iter().find(|entry| entry.proc_fd == fd.0) {
        None => Ok(umbra_core::DescriptorInspection::Closed),
        Some(entry) if entry.proc_fdtype != 1 => Ok(umbra_core::DescriptorInspection::NonDirectory),
        Some(_) => Err(std::io::Error::other("descriptor identity unavailable")),
    }
}
