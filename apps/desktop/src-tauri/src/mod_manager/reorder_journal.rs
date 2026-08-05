use crate::errors::Error;
use serde::{Deserialize, Serialize};
use std::{
  fs,
  path::{Path, PathBuf},
};

const JOURNAL_FILENAME: &str = ".dmm-reorder-journal.json";
const CURRENT_JOURNAL_VERSION: u32 = 1;

const fn current_journal_version() -> u32 {
  CURRENT_JOURNAL_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReorderJournalEntry {
  pub mod_id: String,
  pub old_name: String,
  pub tmp_name: String,
  pub final_name: String,
}

/// Records the full planned rename mapping before a reorder touches any file, so
/// an interrupted reorder can be recovered from disk names alone.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReorderJournal {
  #[serde(default = "current_journal_version")]
  pub version: u32,
  #[serde(default)]
  pub entries: Vec<ReorderJournalEntry>,
}

impl ReorderJournal {
  pub fn new(entries: Vec<ReorderJournalEntry>) -> Self {
    Self {
      version: CURRENT_JOURNAL_VERSION,
      entries,
    }
  }

  pub fn path(addons_path: &Path) -> PathBuf {
    addons_path.join(JOURNAL_FILENAME)
  }

  pub fn exists(addons_path: &Path) -> bool {
    Self::path(addons_path).exists()
  }

  pub fn load(addons_path: &Path) -> Result<Option<Self>, Error> {
    let journal_path = Self::path(addons_path);
    if !journal_path.exists() {
      return Ok(None);
    }

    let journal_json = fs::read_to_string(&journal_path)?;
    let journal: Self = serde_json::from_str(&journal_json).map_err(|e| {
      Error::InvalidInput(format!(
        "Failed to parse reorder journal at {}: {e}",
        journal_path.display()
      ))
    })?;

    Ok(Some(journal))
  }

  /// Written through a temp file so the journal is either absent or complete —
  /// a torn journal would be unrecoverable exactly when recovery is needed.
  pub fn save(&self, addons_path: &Path) -> Result<(), Error> {
    fs::create_dir_all(addons_path)?;

    let journal_path = Self::path(addons_path);
    let temp_path = addons_path.join(format!("{JOURNAL_FILENAME}.tmp"));
    let journal_json = serde_json::to_string_pretty(self).map_err(|e| {
      Error::InvalidInput(format!(
        "Failed to serialize reorder journal at {}: {e}",
        journal_path.display()
      ))
    })?;

    fs::write(&temp_path, journal_json)?;
    if let Err(err) = fs::rename(&temp_path, &journal_path) {
      if err.kind() == std::io::ErrorKind::AlreadyExists {
        fs::remove_file(&journal_path)?;
        fs::rename(&temp_path, &journal_path)?;
      } else {
        return Err(err.into());
      }
    }

    Ok(())
  }

  pub fn remove(addons_path: &Path) -> Result<(), Error> {
    match fs::remove_file(Self::path(addons_path)) {
      Ok(()) => Ok(()),
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
      Err(e) => Err(e.into()),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn entry(mod_id: &str, old: &str, tmp: &str, new: &str) -> ReorderJournalEntry {
    ReorderJournalEntry {
      mod_id: mod_id.to_string(),
      old_name: old.to_string(),
      tmp_name: tmp.to_string(),
      final_name: new.to_string(),
    }
  }

  #[test]
  fn persists_and_reloads_journal() {
    let temp = tempfile::tempdir().unwrap();
    let journal = ReorderJournal::new(vec![entry(
      "123456",
      "pak02_dir.vpk",
      "dmm_reorder_123456_0.vpk.tmp",
      "pak01_dir.vpk",
    )]);

    journal.save(temp.path()).unwrap();

    assert_eq!(ReorderJournal::load(temp.path()).unwrap(), Some(journal));
  }

  #[test]
  fn load_returns_none_without_a_journal() {
    let temp = tempfile::tempdir().unwrap();

    assert_eq!(ReorderJournal::load(temp.path()).unwrap(), None);
  }

  #[test]
  fn remove_is_idempotent() {
    let temp = tempfile::tempdir().unwrap();

    ReorderJournal::remove(temp.path()).unwrap();
    ReorderJournal::new(Vec::new()).save(temp.path()).unwrap();
    ReorderJournal::remove(temp.path()).unwrap();

    assert!(!ReorderJournal::exists(temp.path()));
  }
}
