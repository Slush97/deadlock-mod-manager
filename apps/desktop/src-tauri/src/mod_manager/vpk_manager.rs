use crate::errors::Error;
use crate::mod_manager::filesystem_helper::FileSystemHelper;
use crate::mod_manager::fs_retry;
use crate::mod_manager::reorder_journal::{ReorderJournal, ReorderJournalEntry};
use log;
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

const LEGACY_REORDER_DIR: &str = "temp_reorder";
const STAGED_VPK_PREFIX: &str = "dmm_staged_";
const STAGED_VPK_SUFFIX: &str = ".part";

/// Where each journalled VPK ended up after an interrupted reorder was recovered.
pub struct RecoveredReorder {
  /// One name per journal entry, in journal order.
  pub resolved_names: Vec<String>,
  /// Only the files this recovery actually moved.
  pub restored_vpks: Vec<String>,
}

/// A VPK an update has downloaded into the addons dir under a staging name but
/// has not committed onto the live install yet.
#[derive(Clone, Debug)]
pub struct StagedVpk {
  pub original_name: String,
  pub archive_name: String,
}

/// What a tolerant removal pass actually managed to do, file by file.
#[derive(Debug, Default)]
pub struct VpkRemovalOutcome {
  pub removed: Vec<String>,
  pub missing: Vec<String>,
  pub failed: Vec<String>,
}

/// Where newly enabled VPK files land in the pak sequence.
pub enum VpkPlacement {
  /// Put them after everything already enabled. Filling a gap instead would
  /// drop a fresh install into the hole a failed purge left behind and make it
  /// load ahead of the mods its manifest order puts it after.
  Append,
  /// Hand out these pak numbers first, in order, skipping any that are still
  /// occupied; whatever they do not cover appends. Lets an update land back on
  /// the numbers its previous version just vacated.
  Reuse(Vec<u32>),
}

/// How to handle enabled VPK files that are recorded but missing on disk.
pub enum MissingVpkPolicy {
  /// Fail if any recorded enabled VPK file is missing (variant switch, swap).
  Strict,
  /// Filter missing files, warn, and proceed with those that exist (uninstall/disable).
  Reconcile,
}

/// Manages VPK file operations and installation
pub struct VpkManager {
  filesystem: FileSystemHelper,
}

impl VpkManager {
  pub fn new() -> Self {
    Self {
      filesystem: FileSystemHelper::new(),
    }
  }

  fn used_vpk_numbers(addons_path: &Path) -> Result<HashSet<u32>, Error> {
    let mut used_numbers = HashSet::new();

    if !addons_path.exists() {
      return Ok(used_numbers);
    }

    for entry in fs::read_dir(addons_path)? {
      let path = entry?.path();

      if path.is_file()
        && path.extension().is_some_and(|ext| ext == "vpk")
        && let Some(name) = path.file_name().and_then(|n| n.to_str())
        && let Some(num) = Self::enabled_vpk_number(name)
      {
        used_numbers.insert(num);
      }
    }

    Ok(used_numbers)
  }

  pub fn reorder_vpks(
    &self,
    mod_vpk_mapping: &[(String, Vec<String>)], // (mod_id, vpk_filenames)
    addons_path: &Path,
  ) -> Result<Vec<(String, Vec<String>)>, Error> {
    if !addons_path.exists() {
      return Err(Error::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("Addons path not found: {addons_path:?}"),
      )));
    }

    log::info!("Starting VPK reordering for {} mods", mod_vpk_mapping.len());

    let duplicate_assignments = Self::duplicate_reorder_vpk_assignments(mod_vpk_mapping);
    if !duplicate_assignments.is_empty() {
      return Err(Error::ModInvalid(format!(
        "Cannot reorder mods because VPK files are assigned to multiple mods: {}",
        duplicate_assignments.join("; ")
      )));
    }

    let mut missing_vpks = Vec::new();
    for (mod_id, old_vpk_names) in mod_vpk_mapping {
      for old_vpk_name in old_vpk_names {
        let filename = Self::vpk_filename(old_vpk_name);
        if !addons_path.join(&filename).exists() {
          missing_vpks.push(format!("{mod_id}:{filename}"));
        }
      }
    }

    if !missing_vpks.is_empty() {
      return Err(Error::ModInvalid(format!(
        "Cannot reorder mods because enabled VPK files are missing: {}",
        missing_vpks.join(", ")
      )));
    }

    let owned_vpks: HashSet<String> = mod_vpk_mapping
      .iter()
      .flat_map(|(_, vpk_names)| vpk_names.iter().map(|name| Self::vpk_filename(name)))
      .collect();
    let reserved_numbers = Self::unmanaged_vpk_numbers(addons_path, &owned_vpks)?;
    let journal = ReorderJournal::new(Self::plan_reorder(mod_vpk_mapping, &reserved_numbers));

    if journal.entries.is_empty() {
      log::info!("No VPK files to reorder");
      return Ok(
        mod_vpk_mapping
          .iter()
          .map(|(mod_id, _)| (mod_id.clone(), Vec::new()))
          .collect(),
      );
    }

    journal.save(addons_path)?;

    let mut staged: Vec<(String, String)> = Vec::new();
    for entry in &journal.entries {
      let from = addons_path.join(&entry.old_name);
      let to = addons_path.join(&entry.tmp_name);

      if let Err(e) =
        fs_retry::retry_file_operation("reorder stage", &entry.old_name, || fs::rename(&from, &to))
      {
        log::error!(
          "Failed to stage VPK {} for reorder: {e}, rolling back {count} staged file(s)",
          entry.old_name,
          count = staged.len()
        );
        let error = Self::rollback_vpk_renames_on_failure(
          addons_path,
          staged,
          fs_retry::map_file_lock_error("reorder", &entry.old_name, e),
        );
        return Err(Self::discard_journal_after_rollback(addons_path, error));
      }

      staged.push((entry.tmp_name.clone(), entry.old_name.clone()));
    }

    let mut promoted: Vec<(String, String)> = Vec::new();
    for entry in &journal.entries {
      let from = addons_path.join(&entry.tmp_name);
      let to = addons_path.join(&entry.final_name);

      if let Err(e) = fs_retry::retry_file_operation("reorder promote", &entry.tmp_name, || {
        fs::rename(&from, &to)
      }) {
        log::error!(
          "Failed to promote reordered VPK {} to {}: {e}, rolling back",
          entry.tmp_name,
          entry.final_name
        );
        let error = fs_retry::map_file_lock_error("reorder", &entry.final_name, e);
        let error = Self::rollback_vpk_renames_on_failure(addons_path, promoted, error);
        let error = Self::rollback_vpk_renames_on_failure(addons_path, staged, error);
        return Err(Self::discard_journal_after_rollback(addons_path, error));
      }

      promoted.push((entry.final_name.clone(), entry.tmp_name.clone()));
      log::info!(
        "Reordered {} -> {} for mod {}",
        entry.old_name,
        entry.final_name,
        entry.mod_id
      );
    }

    let mut planned = journal.entries.iter();
    let mut updated_mappings = Vec::with_capacity(mod_vpk_mapping.len());
    for (mod_id, old_vpk_names) in mod_vpk_mapping {
      let new_vpk_names = planned
        .by_ref()
        .take(old_vpk_names.len())
        .map(|entry| entry.final_name.clone())
        .collect();
      updated_mappings.push((mod_id.clone(), new_vpk_names));
    }

    log::info!("VPK reordering completed successfully");
    Ok(updated_mappings)
  }

  /// Enabled pak numbers on disk that no reordered mod owns. They belong to
  /// user-placed VPKs, so the new numbering skips them instead of renaming them.
  fn unmanaged_vpk_numbers(
    addons_path: &Path,
    owned_vpks: &HashSet<String>,
  ) -> Result<HashSet<u32>, Error> {
    let mut unmanaged = HashSet::new();

    for entry in fs::read_dir(addons_path)? {
      let entry = entry?;
      let path = entry.path();

      if path.is_file()
        && let Some(filename) = path.file_name().and_then(|n| n.to_str())
        && let Some(number) = Self::enabled_vpk_number(filename)
        && !owned_vpks.contains(filename)
      {
        log::debug!("Preserving unmanaged VPK during reorder: {filename}");
        unmanaged.insert(number);
      }
    }

    Ok(unmanaged)
  }

  fn plan_reorder(
    mod_vpk_mapping: &[(String, Vec<String>)],
    reserved_numbers: &HashSet<u32>,
  ) -> Vec<ReorderJournalEntry> {
    let mut entries = Vec::new();
    let mut next_number = 1u32;

    for (mod_id, old_vpk_names) in mod_vpk_mapping {
      for old_vpk_name in old_vpk_names {
        while reserved_numbers.contains(&next_number) {
          next_number += 1;
        }

        entries.push(ReorderJournalEntry {
          mod_id: mod_id.clone(),
          old_name: Self::vpk_filename(old_vpk_name),
          tmp_name: format!("dmm_reorder_{mod_id}_{}.vpk.tmp", entries.len()),
          final_name: format!("pak{next_number:02}_dir.vpk"),
        });
        next_number += 1;
      }
    }

    entries
  }

  /// Puts every file still parked under a `.vpk.tmp` staging name back onto a
  /// real VPK name, using the journal's recorded old/tmp/final facts.
  pub fn recover_reorder_journal(
    &self,
    addons_path: &Path,
    journal: &ReorderJournal,
  ) -> Result<RecoveredReorder, Error> {
    let staged: Vec<bool> = journal
      .entries
      .iter()
      .map(|entry| addons_path.join(&entry.tmp_name).is_file())
      .collect();
    let staged_count = staged.iter().filter(|is_staged| **is_staged).count();

    if staged_count == 0 {
      // No file is stranded, so disk holds either the whole old arrangement or
      // the whole new one and the manifest already matches. Guessing which one
      // would only risk relabelling entries that are already correct.
      return Ok(RecoveredReorder {
        resolved_names: Vec::new(),
        restored_vpks: Vec::new(),
      });
    }

    // Both phases walk the journal in order, so a leading run of staged files
    // means staging was interrupted and a trailing run means promotion was.
    let interrupted_during_promotion = staged_count < journal.entries.len() && !staged[0];

    let mut resolved_names: Vec<String> = journal
      .entries
      .iter()
      .zip(&staged)
      .map(|(entry, is_staged)| {
        if *is_staged {
          String::new()
        } else if interrupted_during_promotion {
          entry.final_name.clone()
        } else {
          entry.old_name.clone()
        }
      })
      .collect();
    let mut restored_vpks = Vec::with_capacity(staged_count);

    for (index, entry) in journal.entries.iter().enumerate() {
      if !staged[index] {
        continue;
      }

      let destination = Self::free_vpk_destination(addons_path, &entry.old_name);
      let from = addons_path.join(&entry.tmp_name);
      let to = addons_path.join(&destination);

      if let Err(e) = fs_retry::retry_file_operation("reorder recovery", &entry.tmp_name, || {
        fs::rename(&from, &to)
      }) {
        return Err(fs_retry::map_file_lock_error(
          "reorder recovery",
          &entry.tmp_name,
          e,
        ));
      }

      log::info!(
        "Recovered interrupted reorder for mod {}: {} -> {destination}",
        entry.mod_id,
        entry.tmp_name
      );
      resolved_names[index] = destination.clone();
      restored_vpks.push(destination);
    }

    Ok(RecoveredReorder {
      resolved_names,
      restored_vpks,
    })
  }

  /// Restores VPKs stranded in the pre-journal `temp_reorder/` staging directory.
  pub fn recover_legacy_reorder_dir(&self, addons_path: &Path) -> Result<Vec<String>, Error> {
    let legacy_dir = addons_path.join(LEGACY_REORDER_DIR);
    if !legacy_dir.is_dir() {
      return Ok(Vec::new());
    }

    let mut restored = Vec::new();
    for entry in fs::read_dir(&legacy_dir)? {
      let path = entry?.path();
      if !path.is_file() || path.extension().is_none_or(|ext| ext != "vpk") {
        continue;
      }

      let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
        continue;
      };

      let destination = Self::free_vpk_destination(addons_path, filename);
      let to = addons_path.join(&destination);

      if let Err(e) = fs_retry::retry_file_operation("legacy reorder recovery", filename, || {
        fs::rename(&path, &to)
      }) {
        return Err(fs_retry::map_file_lock_error(
          "legacy reorder recovery",
          filename,
          e,
        ));
      }

      log::info!("Restored stranded VPK from {LEGACY_REORDER_DIR}: {filename} -> {destination}");
      restored.push(destination);
    }

    // Whatever is left is not ours, so the directory stays for the user to see.
    if fs::read_dir(&legacy_dir)?.next().is_none() {
      fs::remove_dir(&legacy_dir)?;
    }

    Ok(restored)
  }

  /// `fs::rename` replaces an existing destination on both Unix and Windows, so
  /// recovery must never restore onto a name another file already occupies.
  fn free_vpk_destination(addons_path: &Path, preferred: &str) -> String {
    if !addons_path.join(preferred).exists() {
      return preferred.to_string();
    }

    let mut number = 1u32;
    loop {
      let candidate = format!("pak{number:02}_dir.vpk");
      if !addons_path.join(&candidate).exists() {
        return candidate;
      }
      number += 1;
    }
  }

  /// A completed rollback leaves nothing to recover; an incomplete one keeps the
  /// journal so the next startup recovery can finish placing the files.
  fn discard_journal_after_rollback(addons_path: &Path, error: Error) -> Error {
    if matches!(error, Error::RollbackFailed(_)) {
      return error;
    }

    if let Err(e) = ReorderJournal::remove(addons_path) {
      log::warn!("Failed to remove reorder journal after rollback: {e}");
    }

    error
  }

  fn duplicate_reorder_vpk_assignments(mod_vpk_mapping: &[(String, Vec<String>)]) -> Vec<String> {
    let mut owners_by_vpk: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (mod_id, vpk_names) in mod_vpk_mapping {
      for vpk_name in vpk_names {
        owners_by_vpk
          .entry(Self::vpk_filename(vpk_name))
          .or_default()
          .push(mod_id.clone());
      }
    }

    owners_by_vpk
      .into_iter()
      .filter_map(|(vpk_name, owners)| {
        if owners.len() > 1 {
          Some(format!("{vpk_name} -> {}", owners.join(", ")))
        } else {
          None
        }
      })
      .collect()
  }

  /// Pre-check: verify existing VPK files can be opened for write before deleting any.
  /// Opening with write access fails (e.g. OS error 32) if a file is in use.
  fn ensure_existing_vpks_writable_for_removal(
    addons_path: &Path,
    vpk_names: impl IntoIterator<Item = impl AsRef<str>>,
  ) -> Result<(), Error> {
    let mut locked_files: Vec<String> = Vec::new();

    for vpk_name in vpk_names {
      let vpk_name = vpk_name.as_ref();
      let vpk_path = addons_path.join(vpk_name);
      if vpk_path.exists()
        && let Err(e) = fs_retry::retry_file_operation("open for write", vpk_name, || {
          fs::OpenOptions::new().write(true).open(&vpk_path).map(|_| ())
        })
      {
        log::error!("Cannot access VPK for removal (file may be in use): {vpk_name}: {e}");
        locked_files.push(vpk_name.to_string());
      }
    }

    if !locked_files.is_empty() {
      return Err(Error::VpkInUse(locked_files.join(", ")));
    }

    Ok(())
  }

  fn rollback_vpk_renames_on_failure(
    addons_path: &Path,
    renamed: Vec<(String, String)>,
    original_error: Error,
  ) -> Error {
    let mut rollback_failures = Vec::new();
    for (from_name, to_name) in renamed.into_iter().rev() {
      let from = addons_path.join(&from_name);
      let to = addons_path.join(&to_name);
      if let Err(rb_err) =
        fs_retry::retry_file_operation("rollback rename", &from_name, || fs::rename(&from, &to))
      {
        log::error!("Rollback failed for {from_name} -> {to_name}: {rb_err}");
        rollback_failures.push(format!("{from_name} -> {to_name}: {rb_err}"));
      } else {
        log::info!("Rolled back VPK: {from_name} -> {to_name}");
      }
    }
    if !rollback_failures.is_empty() {
      Error::RollbackFailed(format!(
        "Original error: {original_error}. Failed to roll back: {}",
        rollback_failures.join(", ")
      ))
    } else {
      original_error
    }
  }

  pub fn remove_vpks(&self, vpk_names: &[String], addons_path: &Path) -> Result<(), Error> {
    if !addons_path.exists() {
      log::warn!("Addons path does not exist: {addons_path:?}");
      return Ok(());
    }

    Self::ensure_existing_vpks_writable_for_removal(addons_path, vpk_names)?;

    // All files are accessible, safe to delete
    for vpk_name in vpk_names {
      let vpk_path = addons_path.join(vpk_name);
      if vpk_path.exists() {
        if let Err(e) = fs_retry::retry_file_operation("remove", vpk_name, || fs::remove_file(&vpk_path))
        {
          return Err(fs_retry::map_file_lock_error("remove", vpk_name, e));
        }
        log::info!("Removed VPK: {vpk_name}");
      } else {
        log::warn!("VPK not found for removal: {vpk_name}");
      }
    }

    Ok(())
  }

  /// Best-effort removal for purges: a name that is already gone is reported,
  /// not fatal, so a retried purge converges instead of erroring on the files it
  /// removed the first time; a file the OS refuses to delete is reported too,
  /// leaving the caller to decide what survives.
  pub fn remove_vpks_tolerant(
    &self,
    vpk_names: &[String],
    addons_path: &Path,
  ) -> VpkRemovalOutcome {
    let mut outcome = VpkRemovalOutcome::default();

    for vpk_name in vpk_names {
      let vpk_path = addons_path.join(vpk_name);
      if !vpk_path.exists() {
        log::info!("VPK already gone, nothing to remove: {vpk_name}");
        outcome.missing.push(vpk_name.clone());
        continue;
      }

      match fs_retry::retry_file_operation("remove", vpk_name, || fs::remove_file(&vpk_path)) {
        Ok(()) => {
          log::info!("Removed VPK: {vpk_name}");
          outcome.removed.push(vpk_name.clone());
        }
        Err(e) => {
          log::error!("Failed to remove VPK {vpk_name} (file may be in use): {e}");
          outcome.failed.push(vpk_name.clone());
        }
      }
    }

    outcome
  }

  pub fn clear_all_vpks(&self, addons_path: &Path) -> Result<(), Error> {
    if !addons_path.exists() {
      return Ok(());
    }

    let vpk_files = self
      .filesystem
      .get_files_with_extension(addons_path, "vpk")?;

    for vpk_path in vpk_files {
      self.filesystem.remove_file(&vpk_path)?;
      log::info!("Removed VPK: {vpk_path:?}");
    }

    Ok(())
  }

  /// Copy selected VPK files from extracted directory based on file tree selection
  pub fn copy_selected_vpks_with_prefix(
    &self,
    source_dir: &Path,
    destination_dir: &Path,
    mod_id: &str,
    file_tree: &crate::mod_manager::file_tree::ModFileTree,
  ) -> Result<Vec<String>, Error> {
    let mut prefixed_vpks = Vec::new();

    // Get all VPK files from source directory with their relative paths
    let mut all_vpk_files = Vec::new();
    self.collect_vpks_from_dir(source_dir, &mut all_vpk_files)?;

    log::info!(
      "Found {} VPK files in source directory for mod {}",
      all_vpk_files.len(),
      mod_id
    );

    // Create a map of relative paths to full paths
    let mut vpk_map: std::collections::HashMap<String, std::path::PathBuf> =
      std::collections::HashMap::new();
    for vpk_path in all_vpk_files {
      if let Ok(relative_path) = vpk_path.strip_prefix(source_dir) {
        let relative_str = relative_path.to_string_lossy().replace('\\', "/");
        log::debug!(
          "Mapping VPK path: {} -> {}",
          relative_str,
          vpk_path.display()
        );
        vpk_map.insert(relative_str, vpk_path);
      }
    }

    log::info!(
      "File tree has {} files, {} are selected",
      file_tree.files.len(),
      file_tree.files.iter().filter(|f| f.is_selected).count()
    );

    // Copy only selected files
    for file in &file_tree.files {
      log::debug!(
        "Processing file: {} (selected: {}, path: {})",
        file.name,
        file.is_selected,
        file.path
      );

      if !file.is_selected {
        continue;
      }

      // Match file path (normalize separators)
      let normalized_path = file.path.replace('\\', "/");
      if let Some(vpk_path) = vpk_map.get(&normalized_path) {
        if let Some(file_name) = vpk_path.file_name().and_then(|n| n.to_str()) {
          let prefixed_name = format!("{mod_id}_{file_name}");
          let dest_path = destination_dir.join(&prefixed_name);

          self.filesystem.copy_file(vpk_path, &dest_path)?;
          prefixed_vpks.push(prefixed_name.clone());

          log::info!(
            "Copied selected VPK with prefix: {} -> {prefixed_name}",
            vpk_path.display()
          );
        }
      } else {
        log::warn!(
          "Selected VPK file not found in extracted directory: {}",
          file.path
        );
      }
    }

    Ok(prefixed_vpks)
  }

  /// Copy VPK files from source directory to addons with mod ID prefix
  pub fn copy_vpks_with_prefix(
    &self,
    source_dir: &Path,
    destination_dir: &Path,
    mod_id: &str,
  ) -> Result<Vec<String>, Error> {
    let mut prefixed_vpks = Vec::new();
    let mut vpk_files = Vec::new();

    // Recursively collect all VPK files
    self.collect_vpks_from_dir(source_dir, &mut vpk_files)?;
    vpk_files.sort();

    for vpk_path in vpk_files {
      if let Some(file_name) = vpk_path.file_name().and_then(|n| n.to_str()) {
        let prefixed_name = format!("{mod_id}_{file_name}");
        let dest_path = destination_dir.join(&prefixed_name);

        self.filesystem.copy_file(&vpk_path, &dest_path)?;
        prefixed_vpks.push(prefixed_name.clone());

        log::info!(
          "Copied VPK with prefix: {} -> {prefixed_name}",
          vpk_path.display()
        );
      }
    }

    Ok(prefixed_vpks)
  }

  /// Staging name for a VPK an update has downloaded but not committed yet.
  /// The `.part` extension is not `.vpk`, so the pak regex, every `.vpk`
  /// extension filter and `find_prefixed_vpks` all skip it, and promotion is a
  /// same-directory rename (atomic, never cross-device).
  pub fn staged_vpk_name(mod_id: &str, original_name: &str) -> String {
    format!("{STAGED_VPK_PREFIX}{mod_id}_{original_name}{STAGED_VPK_SUFFIX}")
  }

  /// Copy the selected VPKs out of an extracted archive into the addons dir
  /// under staging names. Returns the original file names that were staged.
  pub fn stage_vpks(
    &self,
    source_dir: &Path,
    addons_path: &Path,
    mod_id: &str,
    selected_originals: Option<&HashSet<String>>,
  ) -> Result<Vec<String>, Error> {
    let mut vpk_files = Vec::new();
    self.collect_vpks_from_dir(source_dir, &mut vpk_files)?;
    vpk_files.sort();

    // A single-VPK archive offers nothing to choose between, so a selection
    // recorded against the previous release's file name must not skip it.
    let selection = if vpk_files.len() > 1 {
      selected_originals
    } else {
      None
    };

    let mut staged = Vec::new();
    for vpk_path in vpk_files {
      let Some(original_name) = vpk_path.file_name().and_then(|n| n.to_str()) else {
        continue;
      };

      if selection.is_some_and(|names| !names.contains(original_name)) {
        continue;
      }

      let staged_name = Self::staged_vpk_name(mod_id, original_name);
      self
        .filesystem
        .copy_file(&vpk_path, &addons_path.join(&staged_name))?;
      log::info!("Staged VPK for mod {mod_id}: {original_name} -> {staged_name}");
      staged.push(original_name.to_string());
    }

    Ok(staged)
  }

  /// Move a staged VPK onto its disabled `{mod_id}_{original}` name.
  pub fn promote_staged_vpk(
    &self,
    addons_path: &Path,
    mod_id: &str,
    original_name: &str,
  ) -> Result<String, Error> {
    let staged_name = Self::staged_vpk_name(mod_id, original_name);
    let from = addons_path.join(&staged_name);
    let prefixed_name = format!("{mod_id}_{original_name}");
    let to = addons_path.join(&prefixed_name);

    // `fs::rename` replaces the destination on both Unix and Windows, so
    // anything holding the target name goes deliberately, never silently.
    if to.exists()
      && let Err(e) =
        fs_retry::retry_file_operation("remove", &prefixed_name, || fs::remove_file(&to))
    {
      return Err(fs_retry::map_file_lock_error(
        "promote staged",
        &prefixed_name,
        e,
      ));
    }

    if let Err(e) = fs_retry::retry_file_operation("promote staged", &staged_name, || {
      fs::rename(&from, &to)
    }) {
      return Err(fs_retry::map_file_lock_error(
        "promote staged",
        &staged_name,
        e,
      ));
    }

    log::info!("Promoted staged VPK for mod {mod_id}: {staged_name} -> {prefixed_name}");
    Ok(prefixed_name)
  }

  /// Drop the staging artifacts of an update that gave up before committing.
  pub fn discard_staged_vpks(&self, addons_path: &Path, mod_id: &str, original_names: &[String]) {
    for original_name in original_names {
      let staged_name = Self::staged_vpk_name(mod_id, original_name);
      let staged_path = addons_path.join(&staged_name);
      if !staged_path.exists() {
        continue;
      }
      match fs::remove_file(&staged_path) {
        Ok(()) => log::info!("Discarded staged VPK: {staged_name}"),
        Err(e) => log::warn!("Failed to discard staged VPK {staged_name}: {e}"),
      }
    }
  }

  /// Remove staging artifacts stranded by an update that died mid-flight. They
  /// are invisible to `clear_all_vpks`' `.vpk` filter, so nothing else reaps them.
  pub fn sweep_staged_vpks(&self, addons_path: &Path) -> Result<Vec<String>, Error> {
    if !addons_path.exists() {
      return Ok(Vec::new());
    }

    let mut swept = Vec::new();
    for entry in fs::read_dir(addons_path)? {
      let path = entry?.path();

      if path.is_file()
        && let Some(file_name) = path.file_name().and_then(|n| n.to_str())
        && file_name.starts_with(STAGED_VPK_PREFIX)
        && file_name.ends_with(STAGED_VPK_SUFFIX)
      {
        if let Err(e) = fs::remove_file(&path) {
          log::warn!("Failed to sweep orphaned staged VPK {file_name}: {e}");
          continue;
        }
        log::info!("Swept orphaned staged VPK: {file_name}");
        swept.push(file_name.to_string());
      }
    }

    swept.sort();
    Ok(swept)
  }

  /// Helper method to recursively collect VPK files
  fn collect_vpks_from_dir(
    &self,
    dir: &Path,
    vpk_files: &mut Vec<std::path::PathBuf>,
  ) -> Result<(), Error> {
    for entry in fs::read_dir(dir)? {
      let entry = entry?;
      let path = entry.path();

      if path.is_dir() {
        self.collect_vpks_from_dir(&path, vpk_files)?;
      } else if path.extension().is_some_and(|ext| ext == "vpk") {
        vpk_files.push(path);
      }
    }
    Ok(())
  }

  /// Find all VPK files with a specific mod ID prefix
  pub fn find_prefixed_vpks(&self, addons_path: &Path, mod_id: &str) -> Result<Vec<String>, Error> {
    let mut prefixed_vpks = Vec::new();

    if !addons_path.exists() {
      return Ok(prefixed_vpks);
    }

    let prefix = format!("{mod_id}_");

    for entry in fs::read_dir(addons_path)? {
      let entry = entry?;
      let path = entry.path();

      if path.is_file()
        && path.extension().is_some_and(|ext| ext == "vpk")
        && let Some(file_name) = path.file_name().and_then(|n| n.to_str())
        && file_name.starts_with(&prefix)
      {
        prefixed_vpks.push(file_name.to_string());
      }
    }

    prefixed_vpks.sort();
    Ok(prefixed_vpks)
  }

  /// Enable VPKs by renaming them from prefixed to sequential numbering
  pub fn enable_vpks(
    &self,
    addons_path: &Path,
    mod_id: &str,
    prefixed_vpks: &[String],
    placement: VpkPlacement,
  ) -> Result<Vec<String>, Error> {
    if prefixed_vpks.is_empty() {
      return Ok(Vec::new());
    }

    let mut used_numbers = Self::used_vpk_numbers(addons_path)?;
    let mut reserved = match placement {
      VpkPlacement::Append => Vec::new(),
      VpkPlacement::Reuse(numbers) => numbers,
    }
    .into_iter();

    // Track successful renames so we can roll back on partial failure
    let mut renamed: Vec<(String, String)> = Vec::new();

    for prefixed_name in prefixed_vpks {
      let old_path = addons_path.join(prefixed_name);
      if !old_path.exists() {
        log::warn!("Prefixed VPK not found: {prefixed_name}");
        continue;
      }

      let next_number = reserved
        .find(|number| !used_numbers.contains(number))
        .unwrap_or_else(|| used_numbers.iter().copied().max().map_or(1, |max| max + 1));
      used_numbers.insert(next_number);

      let new_name = format!("pak{next_number:02}_dir.vpk");
      let new_path = addons_path.join(&new_name);

      if let Err(e) = fs_retry::retry_file_operation("rename", prefixed_name, || {
        fs::rename(&old_path, &new_path)
      }) {
        log::error!(
          "Failed to enable VPK {prefixed_name}: {e}, rolling back {count} already-renamed file(s)",
          count = renamed.len()
        );
        return Err(Self::rollback_vpk_renames_on_failure(
          addons_path,
          renamed,
          fs_retry::map_file_lock_error("enable", prefixed_name, e),
        ));
      }

      renamed.push((new_name.clone(), prefixed_name.clone()));
      log::info!("Enabled VPK for mod {mod_id}: {prefixed_name} -> {new_name}");
    }

    Ok(renamed.into_iter().map(|(new_name, _)| new_name).collect())
  }

  fn filter_existing_vpk_pairs(
    addons_path: &Path,
    installed_vpks: &[String],
    original_names: &[String],
  ) -> Vec<(String, String)> {
    installed_vpks
      .iter()
      .zip(original_names.iter())
      .filter_map(|(installed_vpk, original_name)| {
        let vpk_name = Self::vpk_filename(installed_vpk);
        if addons_path.join(&vpk_name).exists() {
          Some((vpk_name, original_name.clone()))
        } else {
          log::warn!("Enabled VPK file missing during disable: {vpk_name}");
          None
        }
      })
      .collect()
  }

  /// Disable VPKs by renaming them from sequential numbering to prefixed
  pub fn disable_vpks(
    &self,
    addons_path: &Path,
    mod_id: &str,
    installed_vpks: &[String],
    original_names: &[String],
    missing_policy: MissingVpkPolicy,
  ) -> Result<Vec<String>, Error> {
    if installed_vpks.is_empty() {
      return Ok(Vec::new());
    }

    if original_names.len() != installed_vpks.len() {
      return Err(Error::ModInvalid(format!(
        "Cannot disable mod because original VPK name count ({}) does not match installed VPK count ({})",
        original_names.len(),
        installed_vpks.len()
      )));
    }

    let missing_vpks: Vec<String> = installed_vpks
      .iter()
      .map(|vpk_name| Self::vpk_filename(vpk_name))
      .filter(|vpk_name| !addons_path.join(vpk_name).exists())
      .collect();

    if !missing_vpks.is_empty() {
      match missing_policy {
        MissingVpkPolicy::Strict => {
          return Err(Error::ModInvalid(format!(
            "Cannot disable mod because enabled VPK files are missing: {}",
            missing_vpks.join(", ")
          )));
        }
        MissingVpkPolicy::Reconcile => {
          if missing_vpks.len() == installed_vpks.len() {
            log::warn!(
              "Mod {mod_id} is marked enabled but none of its enabled VPK files exist; marking it disabled without renaming files"
            );
            return Ok(Vec::new());
          }

          log::warn!(
            "Mod {mod_id} is missing some enabled VPK files; disabling only the files that still exist"
          );
        }
      }
    }

    let vpk_pairs = match missing_policy {
      MissingVpkPolicy::Strict => installed_vpks
        .iter()
        .zip(original_names.iter())
        .map(|(installed_vpk, original_name)| {
          (Self::vpk_filename(installed_vpk), original_name.clone())
        })
        .collect::<Vec<_>>(),
      MissingVpkPolicy::Reconcile => {
        Self::filter_existing_vpk_pairs(addons_path, installed_vpks, original_names)
      }
    };

    if vpk_pairs.is_empty() {
      return Ok(Vec::new());
    }

    // Track successful renames so we can roll back on partial failure
    let mut renamed: Vec<(String, String)> = Vec::new();

    for (vpk_name, original_name) in vpk_pairs {
      let old_path = addons_path.join(&vpk_name);

      let prefixed_name = format!("{mod_id}_{original_name}");
      let new_path = addons_path.join(&prefixed_name);

      if new_path.exists() {
        log::info!(
          "Prefixed destination already exists (newly staged variant), removing old active VPK: {vpk_name}"
        );
        if let Err(e) = fs_retry::retry_file_operation("remove", &vpk_name, || fs::remove_file(&old_path))
        {
          log::error!(
            "Failed to remove old active VPK {vpk_name}: {e}, rolling back {count} already-renamed file(s)",
            count = renamed.len()
          );
          return Err(Self::rollback_vpk_renames_on_failure(
            addons_path,
            renamed,
            fs_retry::map_file_lock_error("disable", &vpk_name, e),
          ));
        }
      } else if let Err(e) = fs_retry::retry_file_operation("rename", &vpk_name, || {
        fs::rename(&old_path, &new_path)
      }) {
        log::error!(
          "Failed to disable VPK {vpk_name}: {e}, rolling back {count} already-renamed file(s)",
          count = renamed.len()
        );
        return Err(Self::rollback_vpk_renames_on_failure(
          addons_path,
          renamed,
          fs_retry::map_file_lock_error("disable", &vpk_name, e),
        ));
      }

      renamed.push((prefixed_name.clone(), vpk_name.clone()));
      log::info!("Disabled VPK for mod {mod_id}: {vpk_name} -> {prefixed_name}");
    }

    Ok(renamed.into_iter().map(|(prefixed, _)| prefixed).collect())
  }

  /// Extract mod ID from a prefixed VPK filename
  pub fn extract_mod_id_from_prefix(filename: &str) -> Option<String> {
    if Self::is_enabled_vpk_name(filename) {
      return None;
    }

    if let Some(underscore_pos) = filename.find('_') {
      let potential_id = &filename[..underscore_pos];
      if !potential_id.is_empty()
        && (potential_id.chars().all(|c| c.is_ascii_digit()) || potential_id.starts_with("local-"))
      {
        return Some(potential_id.to_string());
      }
    }
    None
  }

  fn is_enabled_vpk_name(filename: &str) -> bool {
    Self::enabled_vpk_number(filename).is_some()
  }

  pub fn enabled_vpk_number(filename: &str) -> Option<u32> {
    static ENABLED_VPK_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
      Regex::new(r"^pak(\d+)_dir\.vpk$").expect("enabled VPK regex must be valid")
    });

    ENABLED_VPK_PATTERN
      .captures(filename)?
      .get(1)?
      .as_str()
      .parse()
      .ok()
  }

  fn vpk_filename(vpk_name: &str) -> String {
    std::path::Path::new(vpk_name)
      .file_name()
      .map(|f| f.to_string_lossy().to_string())
      .unwrap_or_else(|| vpk_name.to_string())
  }

  /// Atomically swap which VPK files are enabled for a mod.
  ///
  /// Disables all currently-enabled VPKs (rename `pak##_dir.vpk` -> `{mod_id}_{original}.vpk`)
  /// and then enables only the newly selected ones (rename `{mod_id}_{original}.vpk` -> `pak##_dir.vpk`).
  ///
  /// On failure to enable, the previously-enabled VPKs are re-enabled to restore prior state.
  /// Returns the new list of installed VPK names (`pak##_dir.vpk`).
  pub fn swap_enabled_vpks(
    &self,
    addons_path: &Path,
    mod_id: &str,
    current_installed_vpks: &[String],
    current_original_names: &[String],
    new_selection_original_names: &[String],
  ) -> Result<Vec<String>, Error> {
    if !addons_path.exists() {
      return Err(Error::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("Addons path not found: {addons_path:?}"),
      )));
    }

    log::info!(
      "Swapping enabled VPKs for mod {mod_id}: {} currently enabled -> {} newly selected",
      current_installed_vpks.len(),
      new_selection_original_names.len()
    );

    let previously_prefixed = if current_installed_vpks.is_empty() {
      Vec::new()
    } else {
      self.disable_vpks(
        addons_path,
        mod_id,
        current_installed_vpks,
        current_original_names,
        MissingVpkPolicy::Strict,
      )?
    };

    // Changing which files of a mod are enabled must not change where the mod
    // loads, so the new selection reclaims the numbers the old one just freed.
    let mut vacated_numbers: Vec<u32> = current_installed_vpks
      .iter()
      .filter_map(|name| Self::enabled_vpk_number(&Self::vpk_filename(name)))
      .collect();
    vacated_numbers.sort_unstable();
    vacated_numbers.dedup();

    let prefixed_to_enable: Vec<String> = new_selection_original_names
      .iter()
      .map(|name| format!("{mod_id}_{name}"))
      .collect();

    for prefixed in &prefixed_to_enable {
      if !addons_path.join(prefixed).exists() {
        log::error!(
          "Selected VPK not found for mod {mod_id}: {prefixed}, restoring previous state"
        );
        if !previously_prefixed.is_empty()
          && let Err(restore_err) = self.enable_vpks(
            addons_path,
            mod_id,
            &previously_prefixed,
            VpkPlacement::Reuse(vacated_numbers.clone()),
          )
        {
          log::error!("Failed to restore previous state for mod {mod_id}: {restore_err}");
        }
        return Err(Error::ModFileNotFound);
      }
    }

    match self.enable_vpks(
      addons_path,
      mod_id,
      &prefixed_to_enable,
      VpkPlacement::Reuse(vacated_numbers.clone()),
    ) {
      Ok(installed) => Ok(installed),
      Err(e) => {
        log::error!(
          "Failed to enable selected VPKs for mod {mod_id}: {e}, restoring previous state"
        );
        if !previously_prefixed.is_empty()
          && let Err(restore_err) = self.enable_vpks(
            addons_path,
            mod_id,
            &previously_prefixed,
            VpkPlacement::Reuse(vacated_numbers),
          )
        {
          log::error!("Failed to restore previous state for mod {mod_id}: {restore_err}");
        }
        Err(e)
      }
    }
  }

  /// Replace VPK files for a mod with new ones
  /// Handles both enabled (pak##_dir.vpk) and disabled (modid_*.vpk) mods
  pub fn replace_vpks(
    &self,
    addons_path: &Path,
    mod_id: &str,
    source_vpk_paths: &[std::path::PathBuf],
    installed_vpks: &[String],
    _original_names: &[String],
  ) -> Result<(), Error> {
    if source_vpk_paths.is_empty() {
      return Err(Error::InvalidInput(
        "No VPK files provided for replacement".into(),
      ));
    }

    if !addons_path.exists() {
      return Err(Error::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("Addons path not found: {addons_path:?}"),
      )));
    }

    log::info!(
      "Replacing {} VPK file(s) for mod {mod_id}",
      source_vpk_paths.len()
    );

    // Determine if mod is enabled (has installed_vpks) or disabled (has prefixed VPKs)
    let is_enabled = !installed_vpks.is_empty();

    if is_enabled {
      // Mod is enabled - replace pak##_dir.vpk files
      if source_vpk_paths.len() != installed_vpks.len() {
        return Err(Error::InvalidInput(format!(
          "Replacement VPK count ({}) does not match installed VPK count ({})",
          source_vpk_paths.len(),
          installed_vpks.len()
        )));
      }

      for (source_path, installed_vpk) in source_vpk_paths.iter().zip(installed_vpks.iter()) {
        let dest_path = addons_path.join(installed_vpk);

        if !dest_path.exists() {
          log::warn!("Installed VPK not found: {installed_vpk}");
          continue;
        }

        self.filesystem.copy_file(source_path, &dest_path)?;
        log::info!(
          "Replaced enabled VPK: {installed_vpk} with {:?}",
          source_path.file_name().unwrap_or_default()
        );
      }
    } else {
      // Mod is disabled - replace prefixed VPKs
      log::info!("Looking for prefixed VPKs with pattern: {mod_id}_*.vpk");
      let prefixed_vpks = self.find_prefixed_vpks(addons_path, mod_id)?;
      log::info!(
        "Found {} prefixed VPK(s): {prefixed_vpks:?}",
        prefixed_vpks.len()
      );

      if prefixed_vpks.is_empty() {
        // List all VPK files in addons to help debug
        let all_vpks: Vec<String> = fs::read_dir(addons_path)
          .ok()
          .map(|entries| {
            entries
              .filter_map(|e| e.ok())
              .filter(|e| e.path().extension().is_some_and(|ext| ext == "vpk"))
              .filter_map(|e| e.file_name().to_str().map(String::from))
              .collect()
          })
          .unwrap_or_default();
        log::warn!("No prefixed VPKs found. All VPKs in addons: {all_vpks:?}");
        return Err(Error::ModFileNotFound);
      }

      if source_vpk_paths.len() != prefixed_vpks.len() {
        return Err(Error::InvalidInput(format!(
          "Replacement VPK count ({}) does not match mod VPK count ({})",
          source_vpk_paths.len(),
          prefixed_vpks.len()
        )));
      }

      for (source_path, prefixed_vpk) in source_vpk_paths.iter().zip(prefixed_vpks.iter()) {
        let dest_path = addons_path.join(prefixed_vpk);

        if !dest_path.exists() {
          log::warn!("Prefixed VPK not found: {prefixed_vpk}");
          continue;
        }

        self.filesystem.copy_file(source_path, &dest_path)?;
        log::info!(
          "Replaced disabled VPK: {prefixed_vpk} with {:?}",
          source_path.file_name().unwrap_or_default()
        );
      }
    }

    log::info!("VPK replacement completed successfully for mod {mod_id}");
    Ok(())
  }
}

impl Default for VpkManager {
  fn default() -> Self {
    Self::new()
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::mod_manager::vpk_manager::MissingVpkPolicy;
  use std::fs;

  fn write_vpk(addons_path: &std::path::Path, name: &str) {
    fs::write(addons_path.join(name), b"test vpk").unwrap();
  }

  #[test]
  fn detects_disabled_local_mod_prefixes() {
    assert_eq!(
      VpkManager::extract_mod_id_from_prefix("local-abc-123_mod.vpk"),
      Some("local-abc-123".to_string())
    );
    assert_eq!(
      VpkManager::extract_mod_id_from_prefix("123456_mod.vpk"),
      Some("123456".to_string())
    );
    assert_eq!(
      VpkManager::extract_mod_id_from_prefix("pak01_dir.vpk"),
      None
    );
  }

  #[test]
  fn reorder_keeps_disabled_local_vpks_disabled() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    write_vpk(addons_path, "pak01_dir.vpk");
    write_vpk(addons_path, "local-abc-123_original.vpk");

    let manager = VpkManager::new();
    let updated = manager
      .reorder_vpks(
        &[("123456".to_string(), vec!["pak01_dir.vpk".to_string()])],
        addons_path,
      )
      .unwrap();

    assert_eq!(
      updated,
      vec![("123456".to_string(), vec!["pak01_dir.vpk".to_string()])]
    );
    assert!(addons_path.join("local-abc-123_original.vpk").exists());
    assert!(!addons_path.join("pak02_dir.vpk").exists());
  }

  #[test]
  fn reorder_errors_before_mutating_when_vpk_is_assigned_to_multiple_mods() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    write_vpk(addons_path, "pak01_dir.vpk");

    let manager = VpkManager::new();
    let err = manager
      .reorder_vpks(
        &[
          ("first".to_string(), vec!["pak01_dir.vpk".to_string()]),
          ("second".to_string(), vec!["pak01_dir.vpk".to_string()]),
        ],
        addons_path,
      )
      .unwrap_err();

    assert!(err.to_string().contains(
      "Cannot reorder mods because VPK files are assigned to multiple mods: pak01_dir.vpk -> first, second"
    ));
    assert!(addons_path.join("pak01_dir.vpk").exists());
    assert!(!ReorderJournal::exists(addons_path));
  }

  #[test]
  fn reorder_journals_the_full_plan_and_leaves_it_for_the_caller() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    write_vpk(addons_path, "pak01_dir.vpk");
    write_vpk(addons_path, "pak02_dir.vpk");

    let manager = VpkManager::new();
    let updated = manager
      .reorder_vpks(
        &[
          ("second".to_string(), vec!["pak02_dir.vpk".to_string()]),
          ("first".to_string(), vec!["pak01_dir.vpk".to_string()]),
        ],
        addons_path,
      )
      .unwrap();

    assert_eq!(
      updated,
      vec![
        ("second".to_string(), vec!["pak01_dir.vpk".to_string()]),
        ("first".to_string(), vec!["pak02_dir.vpk".to_string()]),
      ]
    );

    let journal = ReorderJournal::load(addons_path).unwrap().unwrap();
    assert_eq!(
      journal.entries,
      vec![
        ReorderJournalEntry {
          mod_id: "second".to_string(),
          old_name: "pak02_dir.vpk".to_string(),
          tmp_name: "dmm_reorder_second_0.vpk.tmp".to_string(),
          final_name: "pak01_dir.vpk".to_string(),
        },
        ReorderJournalEntry {
          mod_id: "first".to_string(),
          old_name: "pak01_dir.vpk".to_string(),
          tmp_name: "dmm_reorder_first_1.vpk.tmp".to_string(),
          final_name: "pak02_dir.vpk".to_string(),
        },
      ]
    );
  }

  #[test]
  fn reorder_skips_numbers_held_by_unmanaged_vpks() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    write_vpk(addons_path, "pak01_dir.vpk");
    fs::write(addons_path.join("pak02_dir.vpk"), b"user placed").unwrap();
    write_vpk(addons_path, "pak03_dir.vpk");

    let manager = VpkManager::new();
    let updated = manager
      .reorder_vpks(
        &[
          ("owned-a".to_string(), vec!["pak03_dir.vpk".to_string()]),
          ("owned-b".to_string(), vec!["pak01_dir.vpk".to_string()]),
        ],
        addons_path,
      )
      .unwrap();

    assert_eq!(
      updated,
      vec![
        ("owned-a".to_string(), vec!["pak01_dir.vpk".to_string()]),
        ("owned-b".to_string(), vec!["pak03_dir.vpk".to_string()]),
      ]
    );
    assert_eq!(
      fs::read(addons_path.join("pak02_dir.vpk")).unwrap(),
      b"user placed"
    );
  }

  #[test]
  fn reorder_rolls_back_and_clears_the_journal_when_a_promotion_fails() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    write_vpk(addons_path, "pak03_dir.vpk");
    write_vpk(addons_path, "pak04_dir.vpk");
    // Renaming a file onto a directory always fails, so the second promotion
    // blows up after the first one already moved a file.
    fs::create_dir(addons_path.join("pak02_dir.vpk")).unwrap();

    let manager = VpkManager::new();
    let err = manager
      .reorder_vpks(
        &[
          ("first".to_string(), vec!["pak03_dir.vpk".to_string()]),
          ("second".to_string(), vec!["pak04_dir.vpk".to_string()]),
        ],
        addons_path,
      )
      .unwrap_err();

    assert!(!matches!(err, Error::RollbackFailed(_)), "{err}");
    assert!(addons_path.join("pak03_dir.vpk").is_file());
    assert!(addons_path.join("pak04_dir.vpk").is_file());
    assert!(!addons_path.join("pak01_dir.vpk").exists());
    assert!(!ReorderJournal::exists(addons_path));
    assert!(!fs::read_dir(addons_path).unwrap().any(|entry| {
      entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".vpk.tmp")
    }));
  }

  #[test]
  fn disable_errors_when_enabled_vpk_is_missing() {
    let temp = tempfile::tempdir().unwrap();
    let manager = VpkManager::new();

    let err = manager
      .disable_vpks(
        temp.path(),
        "123456",
        &["pak01_dir.vpk".to_string()],
        &["original.vpk".to_string()],
        MissingVpkPolicy::Strict,
      )
      .unwrap_err();

    assert!(err.to_string().contains("enabled VPK files are missing"));
  }

  #[test]
  fn disable_errors_when_original_name_count_does_not_match() {
    let temp = tempfile::tempdir().unwrap();
    write_vpk(temp.path(), "pak01_dir.vpk");
    write_vpk(temp.path(), "pak02_dir.vpk");
    let manager = VpkManager::new();

    let err = manager
      .disable_vpks(
        temp.path(),
        "123456",
        &["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()],
        &["first.vpk".to_string()],
        MissingVpkPolicy::Strict,
      )
      .unwrap_err();

    assert!(
      err
        .to_string()
        .contains("original VPK name count (1) does not match installed VPK count (2)")
    );
  }

  #[test]
  fn disable_reconciles_when_enabled_vpk_is_missing() {
    let temp = tempfile::tempdir().unwrap();
    let manager = VpkManager::new();

    let result = manager
      .disable_vpks(
        temp.path(),
        "123456",
        &["pak01_dir.vpk".to_string()],
        &["original.vpk".to_string()],
        MissingVpkPolicy::Reconcile,
      )
      .unwrap();

    assert!(result.is_empty());
  }

  #[test]
  fn disable_reconciles_partial_missing() {
    let temp = tempfile::tempdir().unwrap();
    write_vpk(temp.path(), "pak01_dir.vpk");
    let manager = VpkManager::new();

    let result = manager
      .disable_vpks(
        temp.path(),
        "123456",
        &["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()],
        &["first.vpk".to_string(), "second.vpk".to_string()],
        MissingVpkPolicy::Reconcile,
      )
      .unwrap();

    assert_eq!(result, vec!["123456_first.vpk".to_string()]);
    assert!(temp.path().join("123456_first.vpk").exists());
    assert!(!temp.path().join("pak01_dir.vpk").exists());
  }

  #[test]
  fn staging_honours_the_selection_for_a_multi_vpk_archive() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("extracted");
    let addons_path = temp.path().join("addons");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&addons_path).unwrap();
    write_vpk(&source, "wanted.vpk");
    write_vpk(&source, "unwanted.vpk");

    let selection: HashSet<String> = ["wanted.vpk".to_string()].into_iter().collect();
    let staged = VpkManager::new()
      .stage_vpks(&source, &addons_path, "123", Some(&selection))
      .unwrap();

    assert_eq!(staged, vec!["wanted.vpk".to_string()]);
    assert!(addons_path.join("dmm_staged_123_wanted.vpk.part").is_file());
    assert!(!addons_path.join("dmm_staged_123_unwanted.vpk.part").exists());
  }

  #[test]
  fn staging_ignores_a_stale_selection_for_a_single_vpk_archive() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("extracted");
    let addons_path = temp.path().join("addons");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&addons_path).unwrap();
    write_vpk(&source, "renamed_by_the_author.vpk");

    let selection: HashSet<String> = ["old_name.vpk".to_string()].into_iter().collect();
    let staged = VpkManager::new()
      .stage_vpks(&source, &addons_path, "123", Some(&selection))
      .unwrap();

    assert_eq!(staged, vec!["renamed_by_the_author.vpk".to_string()]);
  }

  #[test]
  fn staged_files_are_invisible_to_every_vpk_scanner() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    write_vpk(addons_path, "pak01_dir.vpk");
    fs::write(
      addons_path.join(VpkManager::staged_vpk_name("123", "a.vpk")),
      b"staged",
    )
    .unwrap();

    let manager = VpkManager::new();
    assert!(
      manager
        .find_prefixed_vpks(addons_path, "123")
        .unwrap()
        .is_empty()
    );
    assert_eq!(
      VpkManager::used_vpk_numbers(addons_path).unwrap(),
      HashSet::from([1])
    );
    assert_eq!(
      VpkManager::enabled_vpk_number("dmm_staged_123_a.vpk.part"),
      None
    );
  }

  #[test]
  fn promotion_moves_a_staged_file_onto_its_disabled_name() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    fs::write(
      addons_path.join(VpkManager::staged_vpk_name("123", "a.vpk")),
      b"new",
    )
    .unwrap();

    let promoted = VpkManager::new()
      .promote_staged_vpk(addons_path, "123", "a.vpk")
      .unwrap();

    assert_eq!(promoted, "123_a.vpk");
    assert_eq!(fs::read(addons_path.join("123_a.vpk")).unwrap(), b"new");
    assert!(
      !addons_path
        .join(VpkManager::staged_vpk_name("123", "a.vpk"))
        .exists()
    );
  }

  #[test]
  fn swapping_a_selection_puts_the_new_files_on_the_numbers_the_old_ones_held() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    // pak01 belongs to another mod: the swap must not drift onto it.
    write_vpk(addons_path, "pak01_dir.vpk");
    write_vpk(addons_path, "pak04_dir.vpk");
    write_vpk(addons_path, "pak07_dir.vpk");
    write_vpk(addons_path, "123_c.vpk");

    let installed = VpkManager::new()
      .swap_enabled_vpks(
        addons_path,
        "123",
        &["pak04_dir.vpk".to_string(), "pak07_dir.vpk".to_string()],
        &["a.vpk".to_string(), "b.vpk".to_string()],
        &["c.vpk".to_string()],
      )
      .unwrap();

    assert_eq!(installed, vec!["pak04_dir.vpk".to_string()]);
    assert!(addons_path.join("123_a.vpk").is_file());
    assert!(addons_path.join("123_b.vpk").is_file());
    assert!(!addons_path.join("pak07_dir.vpk").exists());
    assert!(addons_path.join("pak01_dir.vpk").is_file());
  }

  /// Mirrors what `switch_download_variant` does once the new archive is
  /// extracted: disable the old files, drop the new ones in prefixed, then
  /// enable them onto the numbers the old selection just released.
  #[test]
  fn switching_variant_keeps_its_pak_number_and_appends_the_surplus() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    write_vpk(addons_path, "pak02_dir.vpk");
    write_vpk(addons_path, "pak03_dir.vpk");

    let manager = VpkManager::new();
    manager
      .disable_vpks(
        addons_path,
        "123",
        &["pak03_dir.vpk".to_string()],
        &["old.vpk".to_string()],
        MissingVpkPolicy::Strict,
      )
      .unwrap();
    write_vpk(addons_path, "123_new_a.vpk");
    write_vpk(addons_path, "123_new_b.vpk");

    let installed = manager
      .enable_vpks(
        addons_path,
        "123",
        &["123_new_a.vpk".to_string(), "123_new_b.vpk".to_string()],
        VpkPlacement::Reuse(vec![3]),
      )
      .unwrap();

    assert_eq!(
      installed,
      vec!["pak03_dir.vpk".to_string(), "pak04_dir.vpk".to_string()]
    );
    assert!(addons_path.join("pak02_dir.vpk").is_file());
    assert!(addons_path.join("123_old.vpk").is_file());
  }

  #[test]
  fn sweeping_removes_only_staging_artifacts() {
    let temp = tempfile::tempdir().unwrap();
    let addons_path = temp.path();
    write_vpk(addons_path, "pak01_dir.vpk");
    write_vpk(addons_path, "123_disabled.vpk");
    fs::write(
      addons_path.join(VpkManager::staged_vpk_name("123", "a.vpk")),
      b"staged",
    )
    .unwrap();

    let swept = VpkManager::new().sweep_staged_vpks(addons_path).unwrap();

    assert_eq!(swept, vec!["dmm_staged_123_a.vpk.part".to_string()]);
    assert!(addons_path.join("pak01_dir.vpk").is_file());
    assert!(addons_path.join("123_disabled.vpk").is_file());
  }
}
