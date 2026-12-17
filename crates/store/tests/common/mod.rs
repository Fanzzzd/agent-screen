//! Shared temporary-directory helper for `crates/store` integration tests.

use std::ops::Deref;
use std::path::Path;

pub(crate) struct Scratch(tempfile::TempDir);

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.0.path()
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        self.0.path()
    }
}

/// A fresh, empty folder that is removed automatically when dropped.
pub(crate) fn folder(name: &str) -> Scratch {
    Scratch(
        tempfile::Builder::new()
            .prefix(&format!("as-store-{name}-"))
            .tempdir()
            .expect("the scratch folder is created under the temp dir"),
    )
}
