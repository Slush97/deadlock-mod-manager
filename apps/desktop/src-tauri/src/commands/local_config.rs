use crate::app_runtime::AppHandle;
use crate::errors::Error;
use std::path::PathBuf;
use tauri::Manager;

const BACKUP_FILE_NAME: &str = "state.backup.json";

fn backup_path(app_handle: &AppHandle) -> Result<PathBuf, Error> {
  let dir = app_handle
    .path()
    .app_local_data_dir()
    .map_err(Error::Tauri)?;
  Ok(dir.join(BACKUP_FILE_NAME))
}

// Takes the serialized `local-config` blob, never a copy of state.json: Rust
// writes `auth_token` into state.json outside zustand's flow, so copying the
// file could capture a torn save and would duplicate the secret into a second
// file on disk.
#[tauri::command]
pub async fn backup_local_config(app_handle: AppHandle, content: String) -> Result<(), Error> {
  let path = backup_path(&app_handle)?;

  if let Some(parent) = path.parent() {
    std::fs::create_dir_all(parent)?;
  }

  std::fs::write(&path, content).map_err(|e| {
    Error::FileWriteFailed(format!(
      "Failed to write local-config backup to {}: {e}",
      path.display()
    ))
  })?;

  log::info!("Backed up local-config to {}", path.display());
  Ok(())
}

#[tauri::command]
pub async fn prune_local_config_backup(app_handle: AppHandle) -> Result<(), Error> {
  let path = backup_path(&app_handle)?;

  match std::fs::remove_file(&path) {
    Ok(()) => {
      log::info!("Pruned local-config backup at {}", path.display());
      Ok(())
    }
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
    Err(e) => Err(Error::Io(e)),
  }
}
