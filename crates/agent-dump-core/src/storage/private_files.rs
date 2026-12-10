use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::Path;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hash = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(hash, "{byte:02x}");
    }
    hash
}

pub fn sync(file: &fs::File) -> std::io::Result<()> {
    // Match Python's os.fsync; Apple's std::fs::File::sync_all uses F_FULLFSYNC.
    #[cfg(target_vendor = "apple")]
    return nix::unistd::fsync(file).map_err(Into::into);
    #[cfg(not(target_vendor = "apple"))]
    file.sync_all()
}

pub fn ensure_directory(path: &Path) -> crate::Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    let result = match builder.create(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                ensure_directory(parent)?;
            }
            builder.create(path)
        }
        result => result,
    };
    match result {
        Err(_) if path.is_dir() => Ok(()),
        result => result.map_err(|error| {
            crate::storage::source_io::Error::native(path, &error).into()
        }),
    }
}

pub fn write_bytes(path: &Path, bytes: &[u8]) -> crate::Result<()> {
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_directory(directory)?;
    let filename = path
        .file_name()
        .ok_or("Invalid output filename")?
        .to_string_lossy();
    let mut temporary = tempfile::Builder::new()
        .prefix(&format!(".{filename}."))
        .suffix(".tmp")
        .rand_bytes(8)
        .tempfile_in(directory)?;
    temporary.write_all(bytes)?;
    sync(temporary.as_file())?;
    temporary.persist(path).map_err(|error| {
        crate::storage::source_io::Error::rename(
            error.file.path(),
            path,
            &error.error,
        )
    })?;
    Ok(())
}

pub fn write_text(path: &Path, text: &str) -> crate::Result<()> {
    #[cfg(windows)]
    let text = &text.replace('\n', "\r\n");
    write_bytes(path, text.as_bytes())
}
