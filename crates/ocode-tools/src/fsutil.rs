use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use ocode_core::{OcodeError, Result};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn atomic_write(path: &Path, content: &str) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        OcodeError::Invalid(format!("path {} has no parent directory", path.display()))
    })?;
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        counter
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp_path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(OcodeError::Io(error));
    }
    if let Err(error) = std::fs::rename(&temp_path, path) {
        #[cfg(windows)]
        if path.exists() {
            std::fs::remove_file(path)?;
            std::fs::rename(&temp_path, path)?;
            return Ok(());
        }
        let _ = std::fs::remove_file(&temp_path);
        return Err(OcodeError::Io(error));
    }
    Ok(())
}
