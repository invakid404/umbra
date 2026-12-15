//! Share a read-only file view without publishing a native descriptor in the child.
use super::*;
use mach2::vm::{mach_vm_deallocate, mach_vm_remap};
use mach2::vm_inherit::VM_INHERIT_SHARE;
use mach2::vm_prot::{VM_PROT_READ, VM_PROT_WRITE};
use mach2::vm_statistics::VM_FLAGS_ANYWHERE;
use std::fs::File;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use umbra_platform::HostMapping;

fn checked_file(view: &HostMapping) -> Result<File> {
    // SAFETY: sysconf takes a scalar selector, no pointers.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page <= 0
        || !view.offset.is_multiple_of(page as u64)
        || view.length == 0
        || view.offset >= view.size
        || view.length > view.size - view.offset
        || view.size > i64::MAX as u64
        || !view.path.as_bytes().starts_with(b"/")
    {
        return Err(unsupported("unsupported shared mapping request"));
    }
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(OsStr::from_bytes(view.path.as_bytes()))
        .map_err(|e| error("mmap host open", e))?;
    // Compare the open handle, not a second lookup of the name. The supervisor
    // encodes the host device and inode in that order, both big endian.
    let meta = file.metadata().map_err(|e| error("mmap host stat", e))?;
    let identity = (u128::from(meta.dev()) << 64) | u128::from(meta.ino());
    if !meta.is_file() || meta.len() != view.size || view.object.0.as_u128() != identity {
        return Err(unsupported("shared mapping binding changed"));
    }
    Ok(file)
}

pub(super) fn place(task: &Task, view: HostMapping) -> Result<u64> {
    let file = checked_file(&view)?;
    let length = view.length as usize;
    let (mut address, mut current, mut maximum) = (0, 0, 0);
    // SAFETY: the checked descriptor stays live across mmap. The source range
    // is ours until munmap. The stopped target's task right is held throughout;
    // ANYWHERE allocates a fresh range and copy=false shares the file object.
    unsafe {
        let source = libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            view.offset as i64,
        );
        if source == libc::MAP_FAILED {
            return Err(error("mmap host", std::io::Error::last_os_error()));
        }
        let result = mach_vm_remap(
            task.0,
            &mut address,
            view.length,
            0,
            VM_FLAGS_ANYWHERE,
            mach_task_self(),
            source as u64,
            0,
            &mut current,
            &mut maximum,
            VM_INHERIT_SHARE,
        );
        let released = libc::munmap(source, length);
        mach(result, "share host mapping")?;
        if released != 0 || current != VM_PROT_READ || maximum & VM_PROT_WRITE != 0 {
            mach(
                mach_vm_deallocate(task.0, address, view.length),
                "discard host mapping",
            )?;
            return Err(unsupported("shared mapping cleanup or protection failed"));
        }
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rechecks_identity_and_size_after_authorization() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mapped");
        let original = File::create(&path).unwrap();
        original.set_len(8).unwrap();
        let meta = original.metadata().unwrap();
        let mut view = HostMapping {
            path: BytePath::new(path.as_os_str().as_bytes().to_vec()).unwrap(),
            object: ObjectId(uuid::Uuid::from_u128(
                (u128::from(meta.dev()) << 64) | u128::from(meta.ino()),
            )),
            size: 8,
            offset: 0,
            length: 1,
        };
        let pinned = checked_file(&view).unwrap();
        view.offset = 1;
        assert!(checked_file(&view).is_err());
        view.offset = 0;
        original.set_len(7).unwrap();
        assert!(checked_file(&view).is_err());
        std::fs::remove_file(&path).unwrap();
        File::create(&path).unwrap().set_len(8).unwrap();
        assert!(checked_file(&view).is_err());
        assert_eq!(pinned.metadata().unwrap().len(), 7);
    }
}
