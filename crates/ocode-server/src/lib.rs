//! HTTP and WebSocket API of `ocode ui`, bound to `127.0.0.1`.

use std::borrow::Cow;
use std::path::PathBuf;

use axum as _;
use ocode_core::{OcodeError, Result};
use rust_embed::RustEmbed;

/// The web app compiled into the binary.
#[derive(RustEmbed)]
#[folder = "assets/"]
pub struct Assets;

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub project_root: PathBuf,
    /// 0 picks a free port.
    pub port: u16,
    pub open_browser: bool,
    /// Serve the web app from this directory instead of the embedded one.
    pub assets: Option<PathBuf>,
}

/// Content of an embedded file, by its path below `assets/`.
pub fn embedded_asset(path: &str) -> Option<Cow<'static, [u8]>> {
    Assets::get(path).map(|file| file.data)
}

/// Runs the server until it is shut down.
pub async fn serve(_options: ServerOptions) -> Result<()> {
    Err(OcodeError::Internal(
        "the ui server is not implemented yet".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_web_app_is_embedded() {
        assert!(embedded_asset("index.html").is_some());
    }
}
