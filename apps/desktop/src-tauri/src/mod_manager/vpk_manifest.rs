use crate::errors::Error;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path};

const MANIFEST_FILENAME: &str = ".dmm.json";
const CURRENT_MANIFEST_VERSION: u32 = 1;

const fn current_manifest_version() -> u32 {
  CURRENT_MANIFEST_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileVpkManifest {
  #[serde(default = "current_manifest_version")]
  pub version: u32,
  #[serde(default)]
  pub mods: BTreeMap<String, ProfileVpkManifestEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileVpkManifestEntry {
  #[serde(default)]
  pub enabled: bool,
  #[serde(default)]
  pub order: Option<u32>,
  #[serde(default)]
  pub current_vpks: Vec<String>,
  #[serde(default)]
  pub disabled_vpks: Vec<String>,
  #[serde(default)]
  pub original_vpk_names: Vec<String>,
}

impl Default for ProfileVpkManifest {
  fn default() -> Self {
    Self {
      version: CURRENT_MANIFEST_VERSION,
      mods: BTreeMap::new(),
    }
  }
}

impl ProfileVpkManifest {
  pub fn load(addons_path: &Path) -> Result<Self, Error> {
    let manifest_path = addons_path.join(MANIFEST_FILENAME);
    let temp_path = addons_path.join(format!("{MANIFEST_FILENAME}.tmp"));

    if manifest_path.exists() && temp_path.exists() {
      fs::remove_file(&temp_path).map_err(|e| {
        Error::InvalidInput(format!(
          "Failed to remove stale VPK manifest temp file at {}: {e}",
          temp_path.display()
        ))
      })?;
    } else if !manifest_path.exists() && temp_path.exists() {
      fs::rename(&temp_path, &manifest_path).map_err(|e| {
        Error::InvalidInput(format!(
          "Failed to recover VPK manifest temp file from {} to {}: {e}",
          temp_path.display(),
          manifest_path.display()
        ))
      })?;
    }

    if !manifest_path.exists() {
      return Ok(Self::default());
    }

    let manifest_json = fs::read_to_string(&manifest_path)?;
    let mut manifest: Self = serde_json::from_str(&manifest_json).map_err(|e| {
      Error::InvalidInput(format!(
        "Failed to parse VPK manifest at {}: {e}",
        manifest_path.display()
      ))
    })?;

    if manifest.version == 0 {
      manifest.version = CURRENT_MANIFEST_VERSION;
    }

    Ok(manifest)
  }

  pub fn save(&self, addons_path: &Path) -> Result<(), Error> {
    fs::create_dir_all(addons_path)?;

    let manifest_path = addons_path.join(MANIFEST_FILENAME);
    let temp_path = addons_path.join(format!("{MANIFEST_FILENAME}.tmp"));
    let manifest_json = serde_json::to_string_pretty(self).map_err(|e| {
      Error::InvalidInput(format!(
        "Failed to serialize VPK manifest at {}: {e}",
        manifest_path.display()
      ))
    })?;

    fs::write(&temp_path, manifest_json)?;
    if let Err(err) = fs::rename(&temp_path, &manifest_path) {
      if err.kind() == ErrorKind::AlreadyExists {
        fs::remove_file(&manifest_path)?;
        fs::rename(&temp_path, &manifest_path)?;
      } else {
        return Err(err.into());
      }
    }

    Ok(())
  }

  pub fn mark_enabled(
    &mut self,
    mod_id: &str,
    current_vpks: Vec<String>,
    original_vpk_names: Vec<String>,
    order: Option<u32>,
  ) {
    let entry = self.mods.entry(mod_id.to_string()).or_default();
    entry.enabled = true;
    entry.current_vpks = current_vpks;
    entry.disabled_vpks.clear();
    if !original_vpk_names.is_empty() {
      entry.original_vpk_names = original_vpk_names;
    }
    if order.is_some() {
      entry.order = order;
    }
  }

  pub fn mark_disabled(
    &mut self,
    mod_id: &str,
    disabled_vpks: Vec<String>,
    original_vpk_names: Vec<String>,
  ) {
    let entry = self.mods.entry(mod_id.to_string()).or_default();
    entry.enabled = false;
    entry.current_vpks.clear();
    entry.disabled_vpks = disabled_vpks;
    if !original_vpk_names.is_empty() {
      entry.original_vpk_names = original_vpk_names;
    }
  }

  /// Record what addon analysis found on disk. Analysis only reports files
  /// as-is, so when it reports exactly the VPKs the entry already pairs with
  /// original names it merely confirms the entry and the rename history must
  /// survive. Anything else means the entry describes a different install:
  /// uninstall pairs originals with `current_vpks` index-wise and `disable_vpks`
  /// hard-errors on a count mismatch, so stale originals would corrupt the
  /// disable renames.
  pub fn record_analyzed(
    &mut self,
    mod_id: &str,
    installed_vpks: Vec<String>,
    order: Option<u32>,
  ) {
    let analysis_confirms_entry = self.mods.get(mod_id).is_some_and(|entry| {
      entry.current_vpks == installed_vpks && entry.original_vpk_names.len() == installed_vpks.len()
    });

    self.mark_enabled(mod_id, installed_vpks, Vec::new(), order);

    // mark_enabled skips overwriting original_vpk_names when passed empty.
    if !analysis_confirms_entry
      && let Some(entry) = self.mods.get_mut(mod_id)
    {
      entry.original_vpk_names.clear();
    }
  }

  pub fn remove_mod(&mut self, mod_id: &str) {
    self.mods.remove(mod_id);
  }

  /// Forget a single VPK file that has been deleted from disk. The name is
  /// dropped from whichever list holds it together with the original name it
  /// pairs with index-wise, and an entry left describing no files at all goes.
  /// Returns whether anything changed.
  pub fn remove_vpk(&mut self, vpk_name: &str) -> bool {
    let mut emptied: Vec<String> = Vec::new();
    let mut changed = false;

    for (mod_id, entry) in &mut self.mods {
      let position = entry
        .current_vpks
        .iter()
        .position(|name| name == vpk_name)
        .map(|index| (index, true))
        .or_else(|| {
          entry
            .disabled_vpks
            .iter()
            .position(|name| name == vpk_name)
            .map(|index| (index, false))
        });

      let Some((index, in_current)) = position else {
        continue;
      };

      let paired = if in_current {
        entry.original_vpk_names.len() == entry.current_vpks.len()
      } else {
        entry.original_vpk_names.len() == entry.disabled_vpks.len()
      };
      if paired {
        entry.original_vpk_names.remove(index);
      }

      if in_current {
        entry.current_vpks.remove(index);
        entry.enabled = !entry.current_vpks.is_empty();
      } else {
        entry.disabled_vpks.remove(index);
      }

      changed = true;

      if entry.current_vpks.is_empty() && entry.disabled_vpks.is_empty() {
        emptied.push(mod_id.clone());
      }
    }

    for mod_id in emptied {
      self.mods.remove(&mod_id);
    }

    changed
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn persists_profile_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["cool_mod.vpk".to_string()],
      Some(0),
    );

    manifest.save(temp.path()).unwrap();
    let loaded = ProfileVpkManifest::load(temp.path()).unwrap();

    assert_eq!(loaded, manifest);
  }

  #[test]
  fn load_recovers_temp_manifest_when_main_is_missing() {
    let temp = tempfile::tempdir().unwrap();
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["cool_mod.vpk".to_string()],
      Some(0),
    );
    let temp_path = temp.path().join(format!("{MANIFEST_FILENAME}.tmp"));
    fs::write(&temp_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

    let loaded = ProfileVpkManifest::load(temp.path()).unwrap();

    assert_eq!(loaded, manifest);
    assert!(temp.path().join(MANIFEST_FILENAME).exists());
    assert!(!temp_path.exists());
  }

  #[test]
  fn load_removes_stale_temp_manifest_when_main_exists() {
    let temp = tempfile::tempdir().unwrap();
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["cool_mod.vpk".to_string()],
      Some(0),
    );
    manifest.save(temp.path()).unwrap();
    let temp_path = temp.path().join(format!("{MANIFEST_FILENAME}.tmp"));
    fs::write(&temp_path, "{}").unwrap();

    let loaded = ProfileVpkManifest::load(temp.path()).unwrap();

    assert_eq!(loaded, manifest);
    assert!(!temp_path.exists());
  }

  #[test]
  fn mark_enabled_preserves_original_names_when_empty() {
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["cool_mod.vpk".to_string()],
      Some(0),
    );

    manifest.mark_enabled(
      "123",
      vec!["pak02_dir.vpk".to_string()],
      Vec::new(),
      Some(1),
    );

    let entry = manifest.mods.get("123").unwrap();
    assert_eq!(entry.original_vpk_names, vec!["cool_mod.vpk".to_string()]);
    assert_eq!(entry.current_vpks, vec!["pak02_dir.vpk".to_string()]);
    assert_eq!(entry.order, Some(1));
  }

  #[test]
  fn record_analyzed_preserves_originals_when_analysis_confirms_the_entry() {
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()],
      vec!["a.vpk".to_string(), "b.vpk".to_string()],
      Some(3),
    );

    manifest.record_analyzed(
      "123",
      vec!["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()],
      Some(3),
    );

    let entry = manifest.mods.get("123").unwrap();
    assert_eq!(
      entry.original_vpk_names,
      vec!["a.vpk".to_string(), "b.vpk".to_string()]
    );
  }

  #[test]
  fn record_analyzed_clears_originals_when_disk_no_longer_matches_the_entry() {
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()],
      vec!["a.vpk".to_string(), "b.vpk".to_string()],
      Some(3),
    );

    manifest.record_analyzed("123", vec!["pak01_dir.vpk".to_string()], Some(3));

    let entry = manifest.mods.get("123").unwrap();
    assert!(entry.original_vpk_names.is_empty());
    assert_eq!(entry.current_vpks, vec!["pak01_dir.vpk".to_string()]);
    assert_eq!(entry.order, Some(3));
  }

  #[test]
  fn remove_vpk_drops_the_file_and_its_paired_original_name() {
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()],
      vec!["a.vpk".to_string(), "b.vpk".to_string()],
      Some(0),
    );

    assert!(manifest.remove_vpk("pak01_dir.vpk"));

    let entry = manifest.mods.get("123").unwrap();
    assert!(entry.enabled);
    assert_eq!(entry.current_vpks, vec!["pak02_dir.vpk".to_string()]);
    assert_eq!(entry.original_vpk_names, vec!["b.vpk".to_string()]);
  }

  #[test]
  fn remove_vpk_drops_the_entry_once_it_describes_nothing() {
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_disabled(
      "123",
      vec!["123_a.vpk".to_string()],
      vec!["a.vpk".to_string()],
    );

    assert!(manifest.remove_vpk("123_a.vpk"));
    assert!(manifest.mods.is_empty());
  }

  #[test]
  fn remove_vpk_reports_no_change_for_an_unmanaged_file() {
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["a.vpk".to_string()],
      Some(0),
    );

    assert!(!manifest.remove_vpk("pak09_dir.vpk"));
    assert_eq!(manifest.mods.len(), 1);
  }

  #[test]
  fn record_analyzed_clears_originals_when_their_count_cannot_pair_with_disk() {
    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["a.vpk".to_string(), "b.vpk".to_string()],
      Some(0),
    );

    manifest.record_analyzed("123", vec!["pak01_dir.vpk".to_string()], Some(0));

    assert!(
      manifest
        .mods
        .get("123")
        .unwrap()
        .original_vpk_names
        .is_empty()
    );
  }
}
