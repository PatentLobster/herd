//! The spool writer (wire.md section 9): temporary name, then rename; 0600 in a 0700
//! directory.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use herd_protocol::spool::{spool_file_name, SpoolFile};
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{format_ms, Ctx, Home};

/// Writes one spool file for a command; returns its path.
pub fn write(
    home: &Home,
    request_id: &str,
    params: CmdSubmitParams,
    ctx: Option<Ctx>,
    now_ms: i64,
) -> std::io::Result<std::path::PathBuf> {
    let dir = home.spool_dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let id = params.id.clone();
    let mut params = params;
    params.expires_at = None;
    params.wait_ms = None;
    let file = SpoolFile::new(request_id, params, ctx, format_ms(now_ms));
    let bytes = serde_json::to_vec(&file)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let path = dir.join(spool_file_name(&id));
    let tmp = dir.join(format!(".{}.tmp", id));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}
