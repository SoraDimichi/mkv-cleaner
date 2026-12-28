//! Everything that is different between the operating systems. All other modules are the same on each of them.
#[cfg(unix)]
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::path::Path;

#[cfg(not(target_pointer_width = "64"))]
compile_error!("mkv-cleaner needs a 64-bit system, because MKV files are often bigger than 4 GB");

/// Opens a file without the cache of the system. Then memory, positions and sizes must be in full sectors.
#[cfg(target_os = "linux")]
pub fn ask_direct_access(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_DIRECT);
}

#[cfg(windows)]
pub fn ask_direct_access(options: &mut OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    options.custom_flags(FILE_FLAG_NO_BUFFERING);
}

/// macOS has no such option for opening a file, so it uses the cache.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn ask_direct_access(_: &mut OpenOptions) {}

/// After this, new and changed names in the folder are safe on the disk.
#[cfg(unix)]
pub fn save_folder(folder: &Path) -> io::Result<()> {
    File::open(folder)?.sync_all()
}

/// Windows cannot open a folder as a file, and NTFS writes a journal of all name changes.
#[cfg(windows)]
pub fn save_folder(_: &Path) -> io::Result<()> {
    Ok(())
}
