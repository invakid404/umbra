//! Independent caller observations for routed startup. Keep failures visible even
//! when another operation on the same descriptor succeeds.
use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

extern "C" {
    fn __getdirentries64(fd: c_int, buf: *mut u8, size: usize, position: *mut i64) -> isize;
    fn getcwd(buf: *mut c_char, size: usize) -> *mut c_char;
    fn free(buf: *mut c_void);
    fn flock(fd: c_int, op: c_int) -> c_int;
    fn fchdir(fd: c_int) -> c_int;
    fn unlinkat(fd: c_int, name: *const c_char, flags: c_int) -> c_int;
    fn opendir(name: *const c_char) -> *mut c_void;
    fn readdir(dir: *mut c_void) -> *mut c_void;
    fn closedir(dir: *mut c_void) -> c_int;
    fn __error() -> *mut c_int;
    fn getpagesize() -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap()
}

fn cwd(expected: &Path) {
    let mut bytes = expected.as_os_str().as_bytes().to_vec();
    bytes.push(0);
    let n = bytes.len();
    for size in [n, n - 1, 0, n + 1] {
        let mut buf = vec![0x55u8; n + 2];
        let ptr = buf.as_mut_ptr().cast();
        let result = unsafe { getcwd(ptr, size) };
        let error = if result.is_null() { errno() } else { 0 };
        eprintln!(
            "routed: getcwd size={size} errno={error} same={} exact={} guard={}",
            result == ptr,
            !result.is_null() && buf[..n] == bytes,
            // Darwin can use the unused byte inside an oversized buffer.
            // Only the bytes beyond the supplied capacity are guards.
            buf[size..].iter().all(|byte| *byte == 0x55)
        );
    }
    for size in [0, 1, usize::MAX] {
        let result = unsafe { getcwd(std::ptr::null_mut(), size) };
        if result.is_null() {
            eprintln!("routed: allocated size={size} errno={}", errno());
        } else {
            unsafe {
                eprintln!(
                    "routed: allocated size={size} exact={}",
                    CStr::from_ptr(result).to_bytes_with_nul() == bytes
                );
                free(result.cast());
            }
        }
    }
}

fn listing() {
    let file = File::open(".").unwrap();
    for _ in 0..8 {
        let mut buf = [0x55; 8192];
        let mut pos = -1;
        let n =
            unsafe { __getdirentries64(file.as_raw_fd(), buf.as_mut_ptr(), buf.len(), &mut pos) };
        let flags = u32::from_ne_bytes(buf[8188..].try_into().unwrap());
        let position = match pos {
            0 => "start",
            2147483647 => "end",
            1.. => "continuation",
            _ => panic!("invalid position {pos}"),
        };
        eprintln!("routed: raw nonempty={} position={position} flags={flags}", n > 0);
        eprintln!("routed: raw cookie={pos}");
        assert!(n >= 0);
        if n == 0 {
            break;
        }
    }
    drop(file);
    unsafe {
        let dir = opendir(c".".as_ptr());
        assert!(!dir.is_null());
        *__error() = 0;
        let first = readdir(dir);
        let err = *__error();
        eprintln!("routed: readdir entry={} errno={err}", !first.is_null());
        if !first.is_null() {
            for entry in [first, readdir(dir)] {
                assert!(!entry.is_null());
                let entry = entry.cast::<u8>();
                let name = CStr::from_ptr(entry.add(21).cast());
                eprintln!("routed: dirent {name:?} type={}", *entry.add(20));
            }
        }
        assert_eq!(closedir(dir), 0);
    }
    for pass in 0..2 {
        let mut entries = Vec::new();
        for entry in fs::read_dir(".").unwrap() {
            match entry {
                Ok(e) => entries.push((e.file_name(), e.file_type().unwrap().is_dir())),
                Err(e) => {
                    eprintln!("routed: read_dir pass={pass} errno={:?}", e.raw_os_error());
                    return;
                }
            }
        }
        entries.sort();
        eprintln!("routed: read_dir pass={pass} EOF {entries:?}");
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().collect();
    let handoff = args[2] == "handoff";
    let report = args.last().unwrap();
    let root = Path::new(report).parent().unwrap();
    let observe = || -> io::Result<()> {
        if handoff {
            use std::io::Write;
            io::stdout().write_all(b"H")?;
            io::stdout().flush()?;
            let mut ack = [0];
            io::stdin().read_exact(&mut ack)?;
            assert_eq!(ack, *b"K");
        }
        Ok(())
    };
    match args[1].to_str().unwrap() {
        "cwd" => cwd(root),
        "long" => {
            let mut expected = root.to_owned();
            let name = "a".repeat(190);
            while expected.as_os_str().as_bytes().len() < 1025 {
                fs::create_dir(&name)?;
                std::env::set_current_dir(&name)?;
                expected.push(&name);
            }
            cwd(&expected);
        }
        "deleted" | "recreated" => {
            std::env::set_current_dir("empty")?;
            let empty = std::ffi::CString::new(root.join("empty").as_os_str().as_bytes()).unwrap();
            if unsafe { unlinkat(-2, empty.as_ptr(), 0x80) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if args[1] == "recreated" {
                fs::create_dir(root.join("empty"))?;
            }
            cwd(&root.join("empty"));
        }
        fault @ ("overflow" | "unmapped" | "readonly" | "straddle") => unsafe {
            let page = getpagesize() as usize;
            let p = mmap(std::ptr::null_mut(), 2 * page, 3, 0x1002, -1, 0).cast::<u8>();
            assert_ne!(p as isize, -1);
            let out = match fault {
                "overflow" => (usize::MAX - 2) as *mut u8,
                "unmapped" => {
                    assert_eq!(munmap(p.cast(), page), 0);
                    p
                }
                "readonly" => {
                    assert_eq!(mprotect(p.cast(), page, 1), 0);
                    p
                }
                _ => {
                    assert_eq!(mprotect(p.add(page).cast(), page, 0), 0);
                    p.add(page - 2)
                }
            };
            observe()?;
            eprintln!("routed: fault {fault}");
            let result = getcwd(out.cast(), 1024);
            eprintln!("routed: unexpected return {result:p} errno={}", errno());
        },
        "rust" => match std::env::current_dir() {
            Ok(path) => eprintln!("routed: current_dir exact={}", path == root),
            Err(e) => eprintln!("routed: current_dir errno={:?}", e.raw_os_error()),
        },
        "shadow" => {
            fs::create_dir("child")?;
            let dir = File::open("child")?;
            std::env::set_current_dir("child")?;
            cwd(&root.join("child"));
            std::env::set_current_dir(root)?;
            assert_eq!(unsafe { fchdir(dir.as_raw_fd()) }, 0);
            cwd(&root.join("child"));
            fs::write("first", b"child bytes")?;
        }
        "list" => {
            // Darwin AT_FDCWD; the routed platform observes the *at entry.
            if unsafe { unlinkat(-2, c"hidden".as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error());
            }
            fs::create_dir("child")?;
            fs::write("added", b"added bytes")?;
            listing();
        }
        "lock" => {
            let mut first = File::open("seed.txt")?;
            let second = File::open("seed.txt")?;
            let mut bytes = [0; 5];
            first.read_exact(&mut bytes)?;
            assert_eq!(&bytes, b"seed\n");
            for (file, op) in [(&first, 1), (&second, 5), (&first, 8), (&second, 8)] {
                let result = unsafe { flock(file.as_raw_fd(), op) };
                let err = if result == -1 { errno() } else { 0 };
                eprintln!("routed: flock op={op} result={result} errno={err}");
            }
        }
        _ => unreachable!(),
    }
    fs::write(report, b"complete")?;
    observe()
}
