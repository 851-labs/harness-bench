//! A trial owns only the directory it created, never an existing path.

use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::path::{Path, PathBuf};

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> io::Result<Self> {
        let root = std::path::absolute(std::env::temp_dir())?;
        let mut dir = fs::DirBuilder::new();
        // Non-recursive creation fails atomically if the path already exists.
        dir.recursive(false);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);

        let names = RandomState::new();
        for attempt in 0..32 {
            let suffix = names.hash_one((std::process::id(), attempt));
            let path = root.join(format!("harness-bench-{suffix:016x}"));
            match dir.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot allocate a temporary home",
        ))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
