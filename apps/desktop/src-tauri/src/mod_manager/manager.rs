use crate::app_runtime::AppHandle;
use crate::errors::Error;
use crate::mod_manager::{
  addons_backup_manager::AddonsBackupManager,
  autoexec_manager::AutoexecManager,
  file_tree::{FileTreeAnalyzer, ModFile, ModFileTree},
  filesystem_helper::FileSystemHelper,
  game_config_manager::GameConfigManager,
  game_process_manager::GameProcessManager,
  mod_repository::{Mod, ModRepository},
  reorder_journal::ReorderJournal,
  steam_manager::SteamManager,
  vpk_manager::{MissingVpkPolicy, StagedVpk, VpkManager, VpkPlacement},
  vpk_manifest::{ProfileVpkManifest, ProfileVpkManifestEntry},
};
use log;
use std::{
  collections::{HashMap, HashSet},
  path::{Component, Path, PathBuf},
};
use tauri::Manager;

const UNORDERED_FALLBACK_ORDER: u32 = u32::MAX;

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReorderRecoveryReport {
  pub restored_vpks: Vec<String>,
  pub swept_staged_files: Vec<String>,
  pub manifest_updated: bool,
}

/// What a purge managed to do. A purge never fails because a file was already
/// gone; the frontend decides what to drop from the store by reading this.
#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeReport {
  pub removed_vpks: Vec<String>,
  pub missing_vpks: Vec<String>,
  pub failed_vpks: Vec<String>,
  pub manifest_cleaned: bool,
  pub font_cleanup_failed: bool,
}

/// A downloaded update whose VPK files are staged in the addons dir and ready
/// to replace the mod's live install.
pub struct StagedUpdate<'a> {
  pub mod_id: &'a str,
  pub mod_name: &'a str,
  pub is_map: bool,
  /// The tree the frontend had for the previous install; unselected entries
  /// carry over so the mod's known variants are not forgotten on update.
  pub previous_file_tree: Option<&'a ModFileTree>,
  /// VPK names the frontend still believes are installed.
  pub frontend_vpks: &'a [String],
  pub staged: &'a [StagedVpk],
}

pub struct ModManager {
  steam_manager: SteamManager,
  process_manager: GameProcessManager,
  config_manager: GameConfigManager,
  vpk_manager: VpkManager,
  file_tree_analyzer: FileTreeAnalyzer,
  filesystem: FileSystemHelper,
  mod_repository: ModRepository,
  addons_backup_manager: AddonsBackupManager,
  autoexec_manager: AutoexecManager,
  app_handle: Option<AppHandle>,
}

impl ModManager {
  pub fn new() -> Self {
    let mut manager = Self {
      steam_manager: SteamManager::new(),
      process_manager: GameProcessManager::new(),
      config_manager: GameConfigManager::new(),
      vpk_manager: VpkManager::new(),
      file_tree_analyzer: FileTreeAnalyzer::new(),
      filesystem: FileSystemHelper::new(),
      mod_repository: ModRepository::new(),
      addons_backup_manager: AddonsBackupManager::new(),
      autoexec_manager: AutoexecManager::new(),
      app_handle: None,
    };

    // Try to find the game path on initialization
    if let Err(e) = manager.find_game() {
      log::warn!("Failed to find game path during initialization: {e:?}");
    }

    manager
  }

  pub fn find_steam(&mut self) -> Result<(), Error> {
    self.steam_manager.find_steam()?;
    Ok(())
  }

  pub fn find_steam_path(&mut self) -> Result<PathBuf, Error> {
    self.steam_manager.find_steam()?;
    self
      .steam_manager
      .get_steam_path()
      .ok_or(Error::SteamNotFound)
  }

  pub fn find_game(&mut self) -> Result<PathBuf, Error> {
    let game_path = self.steam_manager.find_game()?.clone();
    Ok(game_path)
  }

  pub fn set_game_path(&mut self, path: PathBuf) -> Result<PathBuf, Error> {
    self.steam_manager.set_game_path(path.clone())?;
    self.addons_backup_manager.set_game_path(path.clone());
    Ok(path)
  }

  pub fn set_steam_path(&mut self, path: PathBuf) -> Result<PathBuf, Error> {
    self.steam_manager.set_steam_dir(path)?;
    self
      .steam_manager
      .get_steam_path()
      .ok_or(Error::SteamNotFound)
  }

  pub fn clear_steam_path(&mut self) {
    self.steam_manager.clear_steam_dir();
  }

  pub fn is_game_running(&mut self) -> Result<bool, Error> {
    self.process_manager.is_game_running()
  }

  pub(crate) fn get_addons_path(&self, profile_folder: Option<&str>) -> Result<PathBuf, Error> {
    let game_path = self
      .steam_manager
      .get_game_path()
      .ok_or(Error::GamePathNotSet)?;

    let addons_path = game_path.join("game").join("citadel").join("addons");
    Ok(match profile_folder {
      Some(folder) => {
        if !Self::is_safe_profile_folder(folder) {
          return Err(Error::InvalidInput(format!(
            "Invalid profile folder path: {folder}"
          )));
        }
        addons_path.join(folder)
      }
      None => addons_path,
    })
  }

  fn is_safe_profile_folder(folder: &str) -> bool {
    !folder.is_empty()
      && Path::new(folder)
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
  }

  /// Mod IDs are joined onto the mods store path and the result is deleted
  /// recursively, so a traversing ID would reach outside the store.
  fn ensure_safe_mod_id(mod_id: &str) -> Result<(), Error> {
    if mod_id.contains("..") || mod_id.contains('/') || mod_id.contains('\\') {
      return Err(Error::InvalidInput(
        "Invalid mod ID: path traversal not allowed".to_string(),
      ));
    }

    Ok(())
  }

  fn vpk_filenames(vpks: &[String]) -> Vec<String> {
    vpks
      .iter()
      .map(|vpk| {
        std::path::Path::new(vpk)
          .file_name()
          .map(|f| f.to_string_lossy().to_string())
          .unwrap_or_else(|| vpk.clone())
      })
      .collect()
  }

  fn existing_vpk_filenames(addons_path: &Path, vpks: &[String]) -> Vec<String> {
    Self::vpk_filenames(vpks)
      .into_iter()
      .filter(|vpk| addons_path.join(vpk).exists())
      .collect()
  }

  fn resolve_reorder_vpks(
    addons_path: &Path,
    manifest_vpks: &[String],
    fallback_vpks: &[String],
  ) -> Vec<String> {
    let manifest_filenames = Self::vpk_filenames(manifest_vpks);
    let existing_manifest_vpks = Self::existing_vpk_filenames(addons_path, &manifest_filenames);

    if !manifest_filenames.is_empty() && existing_manifest_vpks.len() == manifest_filenames.len() {
      return manifest_filenames;
    }

    let fallback_filenames = Self::vpk_filenames(fallback_vpks);
    let existing_fallback_vpks = Self::existing_vpk_filenames(addons_path, &fallback_filenames);

    if !existing_fallback_vpks.is_empty()
      && existing_fallback_vpks.len() == fallback_filenames.len()
    {
      return fallback_filenames;
    }

    if !existing_manifest_vpks.is_empty() {
      return existing_manifest_vpks;
    }

    existing_fallback_vpks
  }

  fn reconcile_manifest_entry_for_reorder(
    addons_path: &Path,
    entry: &mut ProfileVpkManifestEntry,
    fallback_vpks: &[String],
  ) -> bool {
    // Reordering only renumbers what is already enabled, so a disabled entry
    // keeps its recorded state instead of being revived by a stale caller list.
    let fallback_vpks: &[String] = if entry.enabled { fallback_vpks } else { &[] };
    let resolved_vpks = Self::resolve_reorder_vpks(addons_path, &entry.current_vpks, fallback_vpks);
    let mut changed = false;

    if entry.current_vpks != resolved_vpks {
      entry.current_vpks = resolved_vpks;
      changed = true;
    }

    if entry.current_vpks.is_empty() {
      if entry.enabled {
        entry.enabled = false;
        changed = true;
      }
    } else if entry.enabled && !entry.disabled_vpks.is_empty() {
      entry.disabled_vpks.clear();
      changed = true;
    }

    changed
  }

  fn lowest_enabled_vpk_number(entry: &ProfileVpkManifestEntry) -> u32 {
    Self::vpk_filenames(&entry.current_vpks)
      .iter()
      .filter_map(|vpk| VpkManager::enabled_vpk_number(vpk))
      .min()
      .unwrap_or(UNORDERED_FALLBACK_ORDER)
  }

  /// Every enabled manifest entry takes part in a reorder. `preferred_ids` only
  /// decides relative order for the mods it names; the rest are appended in
  /// their current on-disk order so their manifest order stops lying.
  fn ordered_reorder_mod_ids(
    manifest: &ProfileVpkManifest,
    preferred_ids: &[String],
  ) -> Vec<String> {
    let is_reorderable = |mod_id: &String| {
      manifest
        .mods
        .get(mod_id)
        .is_some_and(|entry| entry.enabled && !entry.current_vpks.is_empty())
    };

    let mut ordered: Vec<String> = Vec::new();
    for mod_id in preferred_ids {
      if is_reorderable(mod_id) && !ordered.contains(mod_id) {
        ordered.push(mod_id.clone());
      }
    }

    let mut remaining: Vec<(&String, u32)> = manifest
      .mods
      .iter()
      .filter(|(mod_id, entry)| {
        entry.enabled && !entry.current_vpks.is_empty() && !ordered.contains(mod_id)
      })
      .map(|(mod_id, entry)| (mod_id, Self::lowest_enabled_vpk_number(entry)))
      .collect();
    remaining.sort_by(|(a_id, a_number), (b_id, b_number)| {
      a_number.cmp(b_number).then_with(|| a_id.cmp(b_id))
    });

    ordered.extend(remaining.into_iter().map(|(mod_id, _)| mod_id.clone()));
    ordered
  }

  pub fn stop_game(&mut self) -> Result<(), Error> {
    self.process_manager.stop_game()
  }

  pub fn setup_game_for_mods(&mut self) -> Result<(), Error> {
    // Ensure game is not running before setup
    self.process_manager.ensure_game_not_running()?;

    if self.config_manager.is_game_setup() {
      log::info!("Game already setup");
      return Ok(());
    }

    let game_path = self.steam_manager.find_game()?;
    self.config_manager.validate_game_files(game_path)?;
    self.config_manager.setup_game_for_mods(game_path)?;

    Ok(())
  }

  pub fn toggle_mods(&mut self, vanilla: bool) -> Result<(), Error> {
    let game_path = self
      .steam_manager
      .get_game_path()
      .ok_or(Error::GamePathNotSet)?;

    self.config_manager.toggle_mods(game_path, vanilla)?;

    Ok(())
  }

  pub fn run_game(
    &mut self,
    vanilla: bool,
    additional_args: String,
    profile_folder: Option<String>,
  ) -> Result<(), Error> {
    // Ensure game path is found
    let game_path = self.find_game()?;

    // Toggle mods based on vanilla flag
    if vanilla {
      log::info!("Disabling mods...");
      self.toggle_mods(vanilla)?;
    } else {
      log::info!("Enabling mods for profile: {:?}...", profile_folder);
      // Use update_mod_path to set the correct profile folder path
      self
        .config_manager
        .update_mod_path(&game_path, profile_folder)?;
    }

    // Launch the game through Steam
    self.steam_manager.launch_game(&additional_args)?;

    Ok(())
  }

  pub fn get_mod_file_tree(&self, mod_path: &PathBuf) -> Result<ModFileTree, Error> {
    self.file_tree_analyzer.get_mod_file_tree(mod_path)
  }

  pub fn install_mod(
    &mut self,
    mut deadlock_mod: Mod,
    profile_folder: Option<String>,
    placement: VpkPlacement,
  ) -> Result<Mod, Error> {
    log::info!(
      "Starting installation (enable) of mod: {} (profile: {profile_folder:?})",
      deadlock_mod.name,
    );

    if !self.config_manager.is_game_setup() {
      log::info!("Setting up game for mods...");
      self.setup_game_for_mods()?;
    }

    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    // Find prefixed VPKs in addons (mod is downloaded but not enabled)
    let mut prefixed_vpks = self
      .vpk_manager
      .find_prefixed_vpks(&addons_path, &deadlock_mod.id)?;

    // Recover older local imports that were added before prefixed VPKs were copied.
    if prefixed_vpks.is_empty() && deadlock_mod.id.starts_with("local-") {
      let local_files_dir = self
        .get_mods_store_path()?
        .join(&deadlock_mod.id)
        .join("files");

      if local_files_dir.exists() {
        log::info!(
          "No prefixed VPKs found for local mod {}, restoring from {:?}",
          deadlock_mod.id,
          local_files_dir
        );
        prefixed_vpks = self.vpk_manager.copy_vpks_with_prefix(
          &local_files_dir,
          &addons_path,
          &deadlock_mod.id,
        )?;
      }
    }

    if prefixed_vpks.is_empty() {
      log::error!("No prefixed VPKs found for mod {}", deadlock_mod.id);
      return Err(Error::ModInvalid(
        "Mod needs to be downloaded first. No VPK files found in addons folder.".into(),
      ));
    }

    log::info!("Found {} prefixed VPKs, enabling them", prefixed_vpks.len());

    let installed_vpks =
      self
        .vpk_manager
        .enable_vpks(&addons_path, &deadlock_mod.id, &prefixed_vpks, placement)?;

    deadlock_mod.installed_vpks = installed_vpks;
    deadlock_mod.original_vpk_names = prefixed_vpks
      .iter()
      .map(|name| {
        name
          .strip_prefix(&format!("{}_", deadlock_mod.id))
          .unwrap_or(name)
          .to_string()
      })
      .collect();

    if deadlock_mod.file_tree.is_none() && !deadlock_mod.original_vpk_names.is_empty() {
      let files: Vec<ModFile> = deadlock_mod
        .original_vpk_names
        .iter()
        .map(|name| ModFile {
          name: name.clone(),
          path: name.clone(),
          size: 0,
          is_selected: true,
          archive_name: String::new(),
        })
        .collect();
      let total_files = files.len();
      deadlock_mod.file_tree = Some(ModFileTree {
        files,
        total_files,
        has_multiple_files: total_files > 1,
      });
    }

    log::info!("Adding mod to managed mods list");
    self.mod_repository.add_mod(deadlock_mod.clone());

    let mut manifest = ProfileVpkManifest::load(&addons_path)?;
    manifest.mark_enabled(
      &deadlock_mod.id,
      deadlock_mod.installed_vpks.clone(),
      deadlock_mod.original_vpk_names.clone(),
      deadlock_mod.install_order,
    );
    manifest.save(&addons_path)?;

    log::info!("Mod installation (enable) completed successfully");
    Ok(deadlock_mod)
  }

  /// The staged files must exist and carry bytes before the old install is
  /// allowed to go; a truncated download would otherwise destroy a working mod.
  pub fn validate_staged_update(
    &self,
    profile_folder: Option<&str>,
    mod_id: &str,
    staged: &[StagedVpk],
  ) -> Result<(), Error> {
    if staged.is_empty() {
      return Err(Error::ModInvalid(format!(
        "Update for mod {mod_id} produced no VPK files"
      )));
    }

    let addons_path = self.get_addons_path(profile_folder)?;

    for entry in staged {
      let staged_name = VpkManager::staged_vpk_name(mod_id, &entry.original_name);
      let metadata = std::fs::metadata(addons_path.join(&staged_name))
        .map_err(|e| Error::ModInvalid(format!("Staged VPK {staged_name} is not readable: {e}")))?;

      if metadata.len() == 0 {
        return Err(Error::ModInvalid(format!(
          "Staged VPK {staged_name} is empty"
        )));
      }
    }

    Ok(())
  }

  pub fn discard_staged_update(
    &self,
    profile_folder: Option<&str>,
    mod_id: &str,
    staged: &[StagedVpk],
  ) {
    let Ok(addons_path) = self.get_addons_path(profile_folder) else {
      return;
    };

    let originals: Vec<String> = staged
      .iter()
      .map(|entry| entry.original_name.clone())
      .collect();
    self
      .vpk_manager
      .discard_staged_vpks(&addons_path, mod_id, &originals);
  }

  /// Commit a validated staged update: capture the load order, retire every old
  /// VPK, promote the staged files onto their disabled names, enable them, and
  /// put the captured order back. Any failure before the removal leaves the old
  /// install untouched; after it the manifest still describes what is on disk.
  pub fn apply_staged_update(
    &mut self,
    update: StagedUpdate<'_>,
    profile_folder: Option<String>,
  ) -> Result<Mod, Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    let mut manifest = ProfileVpkManifest::load(&addons_path)?;
    let manifest_entry = manifest.mods.get(update.mod_id).cloned();
    let install_order = manifest_entry.as_ref().and_then(|entry| entry.order);

    let old_vpks = Self::resolve_replaced_vpks(
      &addons_path,
      update.mod_id,
      manifest_entry.as_ref(),
      update.frontend_vpks,
    )?;

    log::info!(
      "Retiring {} old VPK file(s) for mod {}: {old_vpks:?}",
      old_vpks.len(),
      update.mod_id
    );

    // The pak numbers the outgoing version occupies are where the new files go,
    // so an update never moves a mod in the load order. A version with more VPKs
    // than the last one gets the surplus appended.
    let mut vacated_numbers: Vec<u32> = old_vpks
      .iter()
      .filter_map(|name| VpkManager::enabled_vpk_number(name))
      .collect();
    vacated_numbers.sort_unstable();
    vacated_numbers.dedup();

    // Pre-checks every file for write access before deleting any, so a locked
    // VPK aborts here with the old install still whole.
    self.vpk_manager.remove_vpks(&old_vpks, &addons_path)?;

    manifest.remove_mod(update.mod_id);
    manifest.save(&addons_path)?;

    let mut promoted: Vec<(String, &StagedVpk)> = Vec::with_capacity(update.staged.len());
    for entry in update.staged {
      let prefixed_name =
        self
          .vpk_manager
          .promote_staged_vpk(&addons_path, update.mod_id, &entry.original_name)?;
      promoted.push((prefixed_name, entry));
    }

    let file_tree = Self::build_updated_file_tree(&addons_path, update.previous_file_tree, &promoted);

    let installed_mod = self.install_mod(
      Mod {
        id: update.mod_id.to_string(),
        name: update.mod_name.to_string(),
        is_map: update.is_map,
        installed_vpks: Vec::new(),
        file_tree: Some(file_tree),
        // The manifest entry was removed with the old files, so the captured
        // order is written back below rather than through install_mod.
        install_order: None,
        original_vpk_names: Vec::new(),
      },
      profile_folder,
      VpkPlacement::Reuse(vacated_numbers),
    )?;

    if install_order.is_some() {
      let mut manifest = ProfileVpkManifest::load(&addons_path)?;
      manifest.mark_enabled(
        update.mod_id,
        installed_mod.installed_vpks.clone(),
        installed_mod.original_vpk_names.clone(),
        install_order,
      );
      manifest.save(&addons_path)?;
    }

    Ok(installed_mod)
  }

  /// Every name the old install could be sitting under (D-2): the profile
  /// manifest, whatever the frontend still believes, and a live prefix scan. The
  /// in-memory repository is deliberately absent — it is global, stale across
  /// profiles and empty after a restart, which is what let the old count-gated
  /// fallbacks skip live VPK files.
  fn resolve_replaced_vpks(
    addons_path: &Path,
    mod_id: &str,
    manifest_entry: Option<&ProfileVpkManifestEntry>,
    frontend_vpks: &[String],
  ) -> Result<Vec<String>, Error> {
    let mut names: Vec<String> = Vec::new();
    let mut seen = HashSet::new();

    let manifest_vpks: Vec<String> = manifest_entry
      .map(|entry| {
        entry
          .current_vpks
          .iter()
          .chain(entry.disabled_vpks.iter())
          .cloned()
          .collect()
      })
      .unwrap_or_default();

    for name in Self::vpk_filenames(&manifest_vpks)
      .into_iter()
      .chain(Self::vpk_filenames(frontend_vpks))
    {
      if seen.insert(name.clone()) {
        names.push(name);
      }
    }

    for name in VpkManager::new().find_prefixed_vpks(addons_path, mod_id)? {
      if seen.insert(name.clone()) {
        names.push(name);
      }
    }

    Ok(names)
  }

  /// Selected entries describe what was just installed; anything the previous
  /// tree knew about is kept, unselected, so the variant list survives updates.
  fn build_updated_file_tree(
    addons_path: &Path,
    previous: Option<&ModFileTree>,
    promoted: &[(String, &StagedVpk)],
  ) -> ModFileTree {
    let mut files: Vec<ModFile> = Vec::new();
    let mut seen = HashSet::new();

    for (prefixed_name, staged) in promoted {
      if !seen.insert(staged.original_name.clone()) {
        continue;
      }
      files.push(ModFile {
        name: staged.original_name.clone(),
        path: staged.original_name.clone(),
        size: std::fs::metadata(addons_path.join(prefixed_name))
          .map(|metadata| metadata.len())
          .unwrap_or(0),
        is_selected: true,
        archive_name: staged.archive_name.clone(),
      });
    }

    if let Some(previous) = previous {
      for file in &previous.files {
        if seen.insert(file.name.clone()) {
          files.push(ModFile {
            is_selected: false,
            ..file.clone()
          });
        }
      }
    }

    let total_files = files.len();
    ModFileTree {
      files,
      total_files,
      has_multiple_files: total_files > 1,
    }
  }

  pub fn uninstall_mod(
    &mut self,
    mod_id: String,
    vpks: Vec<String>,
    profile_folder: Option<String>,
  ) -> Result<(), Error> {
    log::info!("Uninstalling (disabling) mod: {mod_id} (profile: {profile_folder:?})");

    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    if !addons_path.exists() {
      return Err(Error::GamePathNotSet);
    }

    let mut manifest = ProfileVpkManifest::load(&addons_path)?;
    let manifest_entry = manifest.mods.get(&mod_id).cloned();

    let (installed_vpks, original_vpk_names) = if let Some(entry) = manifest_entry.as_ref()
      && !entry.current_vpks.is_empty()
    {
      log::info!("Using manifest VPK state for mod {mod_id}");
      (
        entry.current_vpks.clone(),
        if entry.original_vpk_names.is_empty() {
          entry.current_vpks.clone()
        } else {
          entry.original_vpk_names.clone()
        },
      )
    } else if !vpks.is_empty() {
      log::warn!("Manifest has no enabled VPKs for {mod_id}, using frontend VPK state");
      let vpk_filenames = Self::vpk_filenames(&vpks);
      (vpk_filenames.clone(), vpk_filenames)
    } else if let Some(local_mod) = self.mod_repository.get_mod(&mod_id)
      && !local_mod.installed_vpks.is_empty()
    {
      log::warn!("Manifest has no enabled VPKs for {mod_id}, using in-memory repository state");
      (
        local_mod.installed_vpks.clone(),
        if local_mod.original_vpk_names.is_empty() {
          local_mod.installed_vpks.clone()
        } else {
          local_mod.original_vpk_names.clone()
        },
      )
    } else if manifest_entry
      .as_ref()
      .is_some_and(|entry| !entry.enabled && !entry.disabled_vpks.is_empty())
    {
      log::info!("Mod {mod_id} is already disabled according to the profile manifest");
      return Ok(());
    } else {
      return Err(Error::ModInvalid(format!(
        "Cannot disable mod {mod_id}: no enabled VPK files are recorded for this profile"
      )));
    };

    let prefixed_vpks = self.vpk_manager.disable_vpks(
      &addons_path,
      &mod_id,
      &installed_vpks,
      &original_vpk_names,
      MissingVpkPolicy::Reconcile,
    )?;

    manifest.mark_disabled(&mod_id, prefixed_vpks.clone(), original_vpk_names);
    manifest.save(&addons_path)?;

    if let Some(mut local_mod) = self.mod_repository.get_mod(&mod_id).cloned() {
      local_mod.installed_vpks = Vec::new();
      self.mod_repository.add_mod(local_mod);
    }

    log::info!(
      "Disabled mod {mod_id} with {} prefixed VPKs",
      prefixed_vpks.len()
    );

    Ok(())
  }

  pub fn purge_mod(
    &mut self,
    mod_id: String,
    vpks: Vec<String>,
    profile_folder: Option<String>,
  ) -> Result<PurgeReport, Error> {
    let mods_path = self.get_mods_store_path()?;
    self.purge_mod_from(mod_id, vpks, profile_folder, &mods_path)
  }

  pub(crate) fn purge_mod_from(
    &mut self,
    mod_id: String,
    vpks: Vec<String>,
    profile_folder: Option<String>,
    mods_path: &Path,
  ) -> Result<PurgeReport, Error> {
    log::info!("Purging mod: {mod_id} (profile: {profile_folder:?})");
    Self::ensure_safe_mod_id(&mod_id)?;

    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    // A mod whose download failed never reached the addons directory, which
    // may not exist at all yet. Its downloaded files still have to go.
    let report = if addons_path.exists() {
      self.purge_mod_vpks(&mod_id, vpks, &addons_path)?
    } else {
      log::info!("Addons path does not exist, skipping VPK cleanup: {addons_path:?}");
      PurgeReport {
        manifest_cleaned: true,
        ..Default::default()
      }
    };

    // Files the OS would not let go still belong to a mod the user can retry
    // deleting, so its archive and repository entry stay put.
    if !report.failed_vpks.is_empty() {
      log::warn!(
        "Purge of mod {mod_id} left {} VPK file(s) behind: {:?}",
        report.failed_vpks.len(),
        report.failed_vpks
      );
      return Ok(report);
    }

    self.mod_repository.remove_mod(&mod_id);

    let user_mod_dir = mods_path.join(&mod_id);

    if user_mod_dir.exists() {
      log::info!("Removing user-mod folder: {user_mod_dir:?}");
      self.filesystem.remove_directory_recursive(&user_mod_dir)?;
    } else {
      log::warn!("User-mod folder not found, skipping: {user_mod_dir:?}");
    }

    Ok(report)
  }

  fn purge_mod_vpks(
    &mut self,
    mod_id: &str,
    vpks: Vec<String>,
    addons_path: &Path,
  ) -> Result<PurgeReport, Error> {
    let mut manifest = ProfileVpkManifest::load(addons_path)?;
    let vpks_to_remove =
      Self::resolve_replaced_vpks(addons_path, mod_id, manifest.mods.get(mod_id), &vpks)?;

    let outcome = self
      .vpk_manager
      .remove_vpks_tolerant(&vpks_to_remove, addons_path);

    let mut report = PurgeReport {
      removed_vpks: outcome.removed,
      missing_vpks: outcome.missing,
      failed_vpks: outcome.failed,
      ..Default::default()
    };

    if report.failed_vpks.is_empty() {
      manifest.remove_mod(mod_id);
      report.manifest_cleaned = true;
    } else if let Some(entry) = manifest.mods.get_mut(mod_id) {
      let surviving: HashSet<&str> = report.failed_vpks.iter().map(String::as_str).collect();
      Self::retain_surviving_vpks(entry, &surviving);
    }

    manifest.save(addons_path)?;
    Ok(report)
  }

  /// Narrow a manifest entry down to the files a partial purge could not delete,
  /// keeping `original_vpk_names` paired index-wise with whichever list it
  /// describes so a later disable still renames the right files.
  fn retain_surviving_vpks(entry: &mut ProfileVpkManifestEntry, surviving: &HashSet<&str>) {
    let paired = if entry.original_vpk_names.len() == entry.current_vpks.len() {
      entry.current_vpks.clone()
    } else if entry.original_vpk_names.len() == entry.disabled_vpks.len() {
      entry.disabled_vpks.clone()
    } else {
      Vec::new()
    };

    if paired.is_empty() {
      entry.original_vpk_names.clear();
    } else {
      let mut index = 0;
      entry.original_vpk_names.retain(|_| {
        let keep = paired
          .get(index)
          .is_some_and(|name| surviving.contains(name.as_str()));
        index += 1;
        keep
      });
    }

    entry
      .current_vpks
      .retain(|name| surviving.contains(name.as_str()));
    entry
      .disabled_vpks
      .retain(|name| surviving.contains(name.as_str()));
    entry.enabled = !entry.current_vpks.is_empty();
  }

  /// Close the pak-number holes a purge leaves behind and write the resulting
  /// dense order back into the manifest. Relative order comes from where the
  /// files actually sit on disk, not from `entry.order`: a purge must not move
  /// anything, and entries with no recorded order would otherwise all be flung
  /// to the end of the load order.
  pub fn reorder_all_mods_for_profile(
    &mut self,
    profile_folder: Option<String>,
  ) -> Result<(), Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    log::info!("Compacting mod load order for profile: {profile_folder:?}");

    let mut manifest = ProfileVpkManifest::load(&addons_path)?;
    let mut manifest_changed = false;
    for entry in manifest.mods.values_mut() {
      manifest_changed |= Self::reconcile_manifest_entry_for_reorder(&addons_path, entry, &[]);
    }

    let ordered_ids = Self::ordered_reorder_mod_ids(&manifest, &[]);
    let mut mod_vpk_mapping = Vec::with_capacity(ordered_ids.len());
    for (index, mod_id) in ordered_ids.iter().enumerate() {
      let Some(entry) = manifest.mods.get_mut(mod_id) else {
        continue;
      };

      let order = index as u32;
      if entry.order != Some(order) {
        entry.order = Some(order);
        manifest_changed = true;
      }

      mod_vpk_mapping.push((mod_id.clone(), entry.current_vpks.clone()));
    }

    if mod_vpk_mapping.is_empty() {
      if manifest_changed {
        manifest.save(&addons_path)?;
      }
      log::info!("No enabled manifest VPKs need reordering");
      return Ok(());
    }

    let updated_vpk_mappings = self
      .vpk_manager
      .reorder_vpks(&mod_vpk_mapping, &addons_path)?;

    for (mod_id, new_vpk_names) in updated_vpk_mappings {
      if let Some(entry) = manifest.mods.get_mut(&mod_id) {
        entry.enabled = true;
        entry.current_vpks = new_vpk_names.clone();
        entry.disabled_vpks.clear();
      }

      if let Some(mut mod_entry) = self.mod_repository.remove_mod(&mod_id) {
        mod_entry.installed_vpks = new_vpk_names;
        self.mod_repository.add_mod(mod_entry);
      }
    }

    manifest.save(&addons_path)?;
    ReorderJournal::remove(&addons_path)?;

    log::info!("All mods reordered successfully");
    Ok(())
  }

  /// Finish an interrupted reorder: put stranded VPKs back on real names and
  /// make the manifest describe where they actually landed. Cheap and idempotent
  /// when there is nothing to recover, so it can run on every startup.
  pub fn recover_pending_reorder(
    &mut self,
    profile_folder: Option<String>,
  ) -> Result<ReorderRecoveryReport, Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;
    let mut report = ReorderRecoveryReport::default();

    if !addons_path.exists() {
      return Ok(report);
    }

    report.restored_vpks = self.vpk_manager.recover_legacy_reorder_dir(&addons_path)?;
    // An update that died between staging and the swap leaves `.part` files no
    // other cleanup path can see, so this is the only place they are reaped.
    report.swept_staged_files = self.vpk_manager.sweep_staged_vpks(&addons_path)?;

    if !ReorderJournal::exists(&addons_path) && report.restored_vpks.is_empty() {
      return Ok(report);
    }

    let journal = ReorderJournal::load(&addons_path)?;
    let recovered = match &journal {
      Some(journal) => Some(
        self
          .vpk_manager
          .recover_reorder_journal(&addons_path, journal)?,
      ),
      None => None,
    };

    let mut manifest = ProfileVpkManifest::load(&addons_path)?;
    let mut manifest_changed = false;

    if let (Some(journal), Some(recovered)) = (&journal, &recovered)
      && !recovered.resolved_names.is_empty()
    {
      let mut placements: HashMap<&str, Vec<String>> = HashMap::new();
      for (entry, placement) in journal.entries.iter().zip(&recovered.resolved_names) {
        placements
          .entry(entry.mod_id.as_str())
          .or_default()
          .push(placement.clone());
      }

      for (mod_id, placement) in placements {
        if let Some(entry) = manifest.mods.get_mut(mod_id)
          && entry.current_vpks != placement
        {
          entry.current_vpks = placement;
          manifest_changed = true;
        }
      }

      report
        .restored_vpks
        .extend(recovered.restored_vpks.iter().cloned());
    }

    for entry in manifest.mods.values_mut() {
      manifest_changed |= Self::reconcile_manifest_entry_for_reorder(&addons_path, entry, &[]);
    }

    if manifest_changed {
      manifest.save(&addons_path)?;
    }
    ReorderJournal::remove(&addons_path)?;

    if !report.restored_vpks.is_empty() {
      log::info!(
        "Recovered {} stranded VPK file(s) for profile {profile_folder:?}",
        report.restored_vpks.len()
      );
    }

    report.manifest_updated = manifest_changed;
    Ok(report)
  }

  /// Reorder mods based on their remote IDs and current VPK files
  pub fn reorder_mods_by_remote_id(
    &mut self,
    mod_order_data: Vec<(String, Vec<String>, u32)>, // (remote_id, current_vpks, order)
    profile_folder: Option<String>,
  ) -> Result<Vec<(String, Vec<String>)>, Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    log::info!(
      "Reordering mods by remote ID for {} mods in profile: {:?}",
      mod_order_data.len(),
      profile_folder
    );

    // Sort by order
    let mut sorted_data = mod_order_data;
    sorted_data.sort_by_key(|(_, _, order)| *order);

    let requested_fallbacks: HashMap<String, Vec<String>> = sorted_data
      .iter()
      .map(|(remote_id, vpk_files, _)| (remote_id.clone(), Self::vpk_filenames(vpk_files)))
      .collect();
    let requested_ids: Vec<String> = sorted_data
      .into_iter()
      .map(|(remote_id, _, _)| remote_id)
      .collect();

    let mut manifest = ProfileVpkManifest::load(&addons_path)?;
    let mut manifest_changed = false;
    for (mod_id, entry) in &mut manifest.mods {
      let fallback_vpks = requested_fallbacks
        .get(mod_id)
        .map(Vec::as_slice)
        .unwrap_or_default();
      manifest_changed |=
        Self::reconcile_manifest_entry_for_reorder(&addons_path, entry, fallback_vpks);
    }

    let ordered_ids = Self::ordered_reorder_mod_ids(&manifest, &requested_ids);
    let mut mod_vpk_mapping = Vec::with_capacity(ordered_ids.len());
    for (index, mod_id) in ordered_ids.iter().enumerate() {
      let Some(entry) = manifest.mods.get_mut(mod_id) else {
        continue;
      };

      let order = index as u32;
      if entry.order != Some(order) {
        entry.order = Some(order);
        manifest_changed = true;
      }

      log::info!(
        "Position {index}: mod {mod_id} with VPKs: {:?}",
        entry.current_vpks
      );
      mod_vpk_mapping.push((mod_id.clone(), entry.current_vpks.clone()));
    }

    if mod_vpk_mapping.is_empty() {
      if manifest_changed {
        manifest.save(&addons_path)?;
      }
      log::warn!("No enabled VPK mappings available to reorder");
      return Ok(Vec::new());
    }

    // Reorder the VPK files and get the updated mappings
    let updated_mappings = self
      .vpk_manager
      .reorder_vpks(&mod_vpk_mapping, &addons_path)?;

    for (remote_id, new_vpks) in &updated_mappings {
      if let Some(entry) = manifest.mods.get_mut(remote_id) {
        entry.current_vpks = new_vpks.clone();
        entry.disabled_vpks.clear();
      }

      if let Some(mut mod_entry) = self.mod_repository.remove_mod(remote_id) {
        mod_entry.installed_vpks = new_vpks.clone();
        self.mod_repository.add_mod(mod_entry);
      }
    }

    manifest.save(&addons_path)?;
    ReorderJournal::remove(&addons_path)?;

    log::info!("Mod reordering by remote ID completed successfully");
    Ok(updated_mappings)
  }

  /// Reorder mods based on the specified order
  pub fn reorder_mods(
    &mut self,
    mod_order_data: Vec<(String, u32)>,
    profile_folder: Option<String>,
  ) -> Result<Vec<Mod>, Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    log::info!(
      "Reordering {} mods for profile: {profile_folder:?}",
      mod_order_data.len()
    );

    // Sort mod order data by the specified order
    let mut sorted_order = mod_order_data;
    sorted_order.sort_by_key(|(_, order)| *order);

    let mut manifest = ProfileVpkManifest::load(&addons_path)?;
    let mut mod_vpk_mapping = Vec::new();
    let mut updated_mods = Vec::new();
    let mut manifest_changed = false;

    for (mod_id, new_order) in sorted_order {
      if let Some(entry) = manifest.mods.get_mut(&mod_id) {
        if entry.order != Some(new_order) {
          entry.order = Some(new_order);
          manifest_changed = true;
        }
        manifest_changed |= Self::reconcile_manifest_entry_for_reorder(&addons_path, entry, &[]);
        if entry.enabled && !entry.current_vpks.is_empty() {
          mod_vpk_mapping.push((mod_id.clone(), entry.current_vpks.clone()));
        }
      }

      if let Some(mut deadlock_mod) = self.mod_repository.remove_mod(&mod_id) {
        deadlock_mod.install_order = Some(new_order);
        updated_mods.push(deadlock_mod);
      } else {
        log::debug!("Mod {mod_id} not found in in-memory repository while reordering");
      }
    }

    if mod_vpk_mapping.is_empty() {
      if manifest_changed {
        manifest.save(&addons_path)?;
      }
      for deadlock_mod in updated_mods {
        self.mod_repository.add_mod(deadlock_mod);
      }
      log::warn!("No enabled manifest VPKs available to reorder");
      return Ok(Vec::new());
    }

    // Reorder the VPK files
    let updated_vpk_mappings = self
      .vpk_manager
      .reorder_vpks(&mod_vpk_mapping, &addons_path)?;

    // Update mod data with new VPK names and re-add to repository
    let mut result_mods = Vec::new();
    for (mod_id, new_vpk_names) in updated_vpk_mappings {
      if let Some(entry) = manifest.mods.get_mut(&mod_id) {
        entry.enabled = true;
        entry.current_vpks = new_vpk_names.clone();
        entry.disabled_vpks.clear();
      }

      if let Some(index) = updated_mods
        .iter()
        .position(|mod_entry| mod_entry.id == mod_id)
      {
        let mut deadlock_mod = updated_mods.remove(index);
        deadlock_mod.installed_vpks = new_vpk_names;
        self.mod_repository.add_mod(deadlock_mod.clone());
        result_mods.push(deadlock_mod);
      }
    }

    for deadlock_mod in updated_mods {
      self.mod_repository.add_mod(deadlock_mod);
    }

    manifest.save(&addons_path)?;
    ReorderJournal::remove(&addons_path)?;

    log::info!("Successfully reordered {} mods", result_mods.len());
    Ok(result_mods)
  }

  pub fn clear_mods(&mut self, profile_folder: Option<String>) -> Result<(), Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    self.vpk_manager.clear_all_vpks(&addons_path)?;
    ProfileVpkManifest::default().save(&addons_path)?;
    Ok(())
  }

  pub fn open_mods_folder(&self, profile_folder: Option<String>) -> Result<(), Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    self
      .filesystem
      .open_folder(addons_path.to_string_lossy().as_ref())
  }

  pub fn open_game_folder(&self) -> Result<(), Error> {
    let game_path = self
      .steam_manager
      .get_game_path()
      .ok_or(Error::GamePathNotSet)?;
    self
      .filesystem
      .open_folder(game_path.to_string_lossy().as_ref())
  }

  pub fn open_mods_data_folder(&self) -> Result<(), Error> {
    let mods_path = self.get_mods_store_path()?;
    self.filesystem.create_directories(&mods_path)?;
    self
      .filesystem
      .open_folder(mods_path.to_string_lossy().as_ref())
  }

  pub fn clear_download_cache(&self) -> Result<u64, Error> {
    let mods_path = self.get_mods_store_path()?;
    if !mods_path.exists() {
      return Ok(0);
    }

    let mut freed = 0u64;
    for entry in std::fs::read_dir(&mods_path)? {
      let entry = entry?;
      let path = entry.path();
      if !path.is_dir() {
        continue;
      }
      if entry.file_name().to_string_lossy().starts_with("local-") {
        continue;
      }
      freed += dir_size(&path);
      self.filesystem.remove_directory_recursive(&path)?;
    }

    log::info!("Cleared download cache: {freed} bytes freed");
    Ok(freed)
  }

  pub fn clear_all_mods_data(&self) -> Result<u64, Error> {
    let mods_path = self.get_mods_store_path()?;
    if !mods_path.exists() {
      return Ok(0);
    }

    let size = dir_size(&mods_path);
    self.filesystem.remove_directory_recursive(&mods_path)?;
    self.filesystem.create_directories(&mods_path)?;
    log::info!("Cleared all mods data: {size} bytes freed");
    Ok(size)
  }

  /// Get a reference to the steam manager
  pub fn get_steam_manager(&self) -> &SteamManager {
    &self.steam_manager
  }

  /// Get a reference to the config manager
  pub fn get_config_manager(&self) -> &GameConfigManager {
    &self.config_manager
  }

  /// Get a mutable reference to the config manager
  pub fn get_config_manager_mut(&mut self) -> &mut GameConfigManager {
    &mut self.config_manager
  }

  /// Get a reference to the mod repository
  pub fn get_mod_repository(&self) -> &ModRepository {
    &self.mod_repository
  }

  /// Get a mutable reference to the mod repository
  pub fn get_mod_repository_mut(&mut self) -> &mut ModRepository {
    &mut self.mod_repository
  }

  pub fn set_app_handle(&mut self, app_handle: AppHandle) {
    self.app_handle = Some(app_handle);
  }

  pub fn get_mods_store_path(&self) -> Result<std::path::PathBuf, Error> {
    let app_handle = self
      .app_handle
      .as_ref()
      .ok_or(Error::AppHandleNotInitialized)?;
    let app_local_data_dir = app_handle
      .path()
      .app_local_data_dir()
      .map_err(Error::Tauri)?;
    Ok(app_local_data_dir.join("mods"))
  }

  pub fn get_profile_vpk_manifest(
    &self,
    profile_folder: Option<String>,
  ) -> Result<ProfileVpkManifest, Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;
    ProfileVpkManifest::load(&addons_path)
  }

  pub fn hydrate_mods_from_manifest(
    &mut self,
    profile_folder: Option<String>,
  ) -> Result<usize, Error> {
    let addons_path = self.get_addons_path(profile_folder.as_deref())?;
    let manifest = ProfileVpkManifest::load(&addons_path)?;

    let mut hydrated = 0usize;
    for (mod_id, entry) in &manifest.mods {
      if self.mod_repository.get_mod(mod_id).is_some() {
        continue;
      }

      let installed_vpks = if entry.enabled {
        entry.current_vpks.clone()
      } else {
        Vec::new()
      };

      let deadlock_mod = Mod {
        id: mod_id.clone(),
        name: mod_id.clone(),
        is_map: false,
        installed_vpks,
        file_tree: None,
        install_order: entry.order,
        original_vpk_names: entry.original_vpk_names.clone(),
      };
      self.mod_repository.add_mod(deadlock_mod);
      hydrated += 1;
    }

    if hydrated > 0 {
      log::info!(
        "Hydrated {hydrated} mods from manifest for profile {profile_folder:?}"
      );
    }

    Ok(hydrated)
  }

  /// Replace VPK files for a mod
  pub fn replace_mod_vpks(
    &mut self,
    mod_id: String,
    source_vpk_paths: Vec<std::path::PathBuf>,
    installed_vpks_from_frontend: Vec<String>,
    profile_folder: Option<String>,
  ) -> Result<(), Error> {
    log::info!("Replacing VPK files for mod: {mod_id} (profile: {profile_folder:?})");
    log::info!("Installed VPKs from frontend: {installed_vpks_from_frontend:?}");

    let addons_path = self.get_addons_path(profile_folder.as_deref())?;

    // Use VPK info from frontend first, then try repository, then look for prefixed VPKs
    let manifest = ProfileVpkManifest::load(&addons_path)?;
    let (installed_vpks, original_names) = if let Some(entry) = manifest.mods.get(&mod_id)
      && !entry.current_vpks.is_empty()
    {
      log::info!("Using manifest VPKs for replacement");
      (entry.current_vpks.clone(), entry.original_vpk_names.clone())
    } else if !installed_vpks_from_frontend.is_empty() {
      log::info!("Using installed VPKs from frontend");
      (installed_vpks_from_frontend, Vec::new())
    } else if let Some(mod_info) = self.mod_repository.get_mod(&mod_id) {
      log::info!("Found mod in repository: {mod_id}");
      (
        mod_info.installed_vpks.clone(),
        mod_info.original_vpk_names.clone(),
      )
    } else {
      log::info!(
        "Mod not in repository and no installed VPKs provided, will find VPKs by prefix: {mod_id}"
      );
      // Mod not in repository - it might be disabled or the repository wasn't loaded
      // We'll let replace_vpks find the prefixed VPKs directly
      (Vec::new(), Vec::new())
    };

    // Use VpkManager to replace the files
    self.vpk_manager.replace_vpks(
      &addons_path,
      &mod_id,
      &source_vpk_paths,
      &installed_vpks,
      &original_names,
    )?;

    let new_original_names: Vec<String> = source_vpk_paths
      .iter()
      .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
      .collect();

    let mut manifest = ProfileVpkManifest::load(&addons_path)?;
    if installed_vpks.is_empty() {
      let prefixed_vpks = self
        .vpk_manager
        .find_prefixed_vpks(&addons_path, &mod_id)?;
      manifest.mark_disabled(&mod_id, prefixed_vpks, new_original_names);
    } else {
      manifest.mark_enabled(&mod_id, installed_vpks, new_original_names, None);
    }
    manifest.save(&addons_path)?;

    log::info!("Successfully replaced VPK files for mod: {mod_id}");
    Ok(())
  }

  /// Validate and canonicalize a path to ensure it's within the allowed mods directory
  fn validate_path_within_mods_root(&self, path: &PathBuf) -> Result<PathBuf, Error> {
    let mods_root = self.get_mods_store_path()?;
    self.filesystem.create_directories(&mods_root)?;
    let canonical_mods_root = mods_root
      .canonicalize()
      .map_err(|_| Error::UnauthorizedPath("Unable to resolve mods directory".to_string()))?;

    // Canonicalize the requested path
    let canonical_path = if path.is_absolute() {
      path.canonicalize().map_err(|_| {
        Error::UnauthorizedPath(format!("Unable to resolve path: {}", path.display()))
      })?
    } else {
      // For relative paths, resolve them relative to the mods root
      mods_root.join(path).canonicalize().map_err(|_| {
        Error::UnauthorizedPath(format!(
          "Unable to resolve relative path: {}",
          path.display()
        ))
      })?
    };

    // Verify the canonicalized path is within the mods root
    if !canonical_path.starts_with(&canonical_mods_root) {
      return Err(Error::UnauthorizedPath(format!(
        "Path '{}' is outside the allowed mods directory '{}'",
        canonical_path.display(),
        canonical_mods_root.display()
      )));
    }

    Ok(canonical_path)
  }

  /// Public method to validate extract target paths for use by commands
  pub fn validate_extract_target_path(&self, path: &PathBuf) -> Result<PathBuf, Error> {
    self.validate_path_within_mods_root(path)
  }

  /// Validate and resolve a mod folder path, rejecting path traversal in mod_id.
  pub fn get_validated_mod_folder_path(&self, mod_id: &str) -> Result<PathBuf, Error> {
    Self::ensure_safe_mod_id(mod_id)?;
    let mods_root = self.get_mods_store_path()?;
    let mod_folder = mods_root.join(mod_id);
    if mod_folder.exists() {
      self.validate_path_within_mods_root(&mod_folder)
    } else {
      Ok(mod_folder)
    }
  }

  /// Remove a mod folder from the filesystem
  pub fn remove_mod_folder(&self, mod_path: &PathBuf) -> Result<(), Error> {
    log::info!("Removing mod folder: {mod_path:?}");

    // Validate and canonicalize the path to ensure it's within the mods directory
    let validated_path = self.validate_path_within_mods_root(mod_path)?;

    if !validated_path.exists() {
      log::warn!("Mod folder does not exist: {validated_path:?}");
      return Ok(());
    }

    self
      .filesystem
      .remove_directory_recursive(&validated_path)?;
    log::info!("Successfully removed mod folder: {validated_path:?}");
    Ok(())
  }

  pub fn get_addons_backup_manager(&mut self) -> &mut AddonsBackupManager {
    if let Some(game_path) = self.steam_manager.get_game_path() {
      self.addons_backup_manager.set_game_path(game_path.clone());
    }
    &mut self.addons_backup_manager
  }

  pub fn set_backup_manager_app_handle(&mut self, app_handle: AppHandle) {
    self.addons_backup_manager.set_app_handle(app_handle);
  }

  pub fn open_addons_backups_folder(&mut self) -> Result<(), Error> {
    let backup_manager = self.get_addons_backup_manager();
    let backup_dir = backup_manager.get_backup_directory()?;

    self.filesystem.create_directories(&backup_dir)?;

    self
      .filesystem
      .open_folder(backup_dir.to_string_lossy().as_ref())
  }

  pub fn get_autoexec_manager(&self) -> &AutoexecManager {
    &self.autoexec_manager
  }
}

impl Default for ModManager {
  fn default() -> Self {
    Self::new()
  }
}

fn dir_size(path: &std::path::Path) -> u64 {
  std::fs::read_dir(path)
    .map(|entries| {
      entries
        .filter_map(|e| e.ok())
        .map(|e| {
          let meta = e.metadata().ok();
          if e.path().is_dir() {
            dir_size(&e.path())
          } else {
            meta.map_or(0, |m| m.len())
          }
        })
        .sum()
    })
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
  use crate::mod_manager::reorder_journal::ReorderJournalEntry;
  use crate::mod_manager::vpk_manifest::ProfileVpkManifestEntry;

  use super::*;
  use std::fs;

  fn write_vpk(addons_path: &std::path::Path, name: &str) {
    fs::write(addons_path.join(name), b"test vpk").unwrap();
  }

  /// Builds a manager pointing at a throwaway game install, bypassing the
  /// Steam lookup and the app handle that `ModManager::new` depends on.
  fn test_manager(game_path: &Path) -> ModManager {
    let mut manager = ModManager {
      steam_manager: SteamManager::new(),
      process_manager: GameProcessManager::new(),
      config_manager: GameConfigManager::new(),
      vpk_manager: VpkManager::new(),
      file_tree_analyzer: FileTreeAnalyzer::new(),
      filesystem: FileSystemHelper::new(),
      mod_repository: ModRepository::new(),
      addons_backup_manager: AddonsBackupManager::new(),
      autoexec_manager: AutoexecManager::new(),
      app_handle: None,
    };

    manager
      .steam_manager
      .set_game_path(game_path.to_path_buf())
      .unwrap();

    manager
  }

  /// Vanilla-shaped gameinfo.gi so `install_mod`'s one-time game setup can patch
  /// it instead of bailing out on an unparseable file.
  const VANILLA_GAMEINFO: &str = r#""GameInfo"
{
  game        "Deadlock"
  FileSystem
  {
    SearchPaths
    {
      Game_Language       citadel_*LANGUAGE*
      Mod                 citadel
      Write               citadel
      Game                citadel
      Mod                 core
      Write               core
      Game                core
    }
  }
}
"#;

  fn game_dir() -> tempfile::TempDir {
    let game = tempfile::tempdir().unwrap();
    let citadel = game.path().join("game").join("citadel");
    fs::create_dir_all(&citadel).unwrap();
    fs::write(citadel.join("gameinfo.gi"), VANILLA_GAMEINFO).unwrap();
    game
  }

  fn addons_dir(game: &tempfile::TempDir) -> PathBuf {
    let addons_path = game.path().join("game").join("citadel").join("addons");
    fs::create_dir_all(&addons_path).unwrap();
    addons_path
  }

  fn downloaded_mod(mods_store: &std::path::Path, mod_id: &str) -> PathBuf {
    let mod_dir = mods_store.join(mod_id);
    fs::create_dir_all(&mod_dir).unwrap();
    fs::write(mod_dir.join("mod.zip"), b"downloaded archive").unwrap();
    mod_dir
  }

  #[test]
  fn profile_folder_validation_rejects_path_escape_components() {
    assert!(ModManager::is_safe_profile_folder("profile_123"));
    assert!(ModManager::is_safe_profile_folder("server_abc"));
    assert!(ModManager::is_safe_profile_folder("profiles/imported"));

    assert!(!ModManager::is_safe_profile_folder(""));
    assert!(!ModManager::is_safe_profile_folder("."));
    assert!(!ModManager::is_safe_profile_folder("../profile_123"));
    assert!(!ModManager::is_safe_profile_folder("/tmp/profile_123"));

    #[cfg(windows)]
    assert!(!ModManager::is_safe_profile_folder("C:\\tmp\\profile_123"));
  }

  #[test]
  fn reorder_vpk_resolution_prefers_valid_manifest_names() {
    let temp = tempfile::tempdir().unwrap();
    write_vpk(temp.path(), "pak01_dir.vpk");
    write_vpk(temp.path(), "pak02_dir.vpk");

    let resolved = ModManager::resolve_reorder_vpks(
      temp.path(),
      &["pak01_dir.vpk".to_string()],
      &["pak02_dir.vpk".to_string()],
    );

    assert_eq!(resolved, vec!["pak01_dir.vpk".to_string()]);
  }

  #[test]
  fn reorder_vpk_resolution_uses_frontend_names_when_manifest_is_stale() {
    let temp = tempfile::tempdir().unwrap();
    write_vpk(temp.path(), "pak02_dir.vpk");

    let resolved = ModManager::resolve_reorder_vpks(
      temp.path(),
      &["pak01_dir.vpk".to_string()],
      &["pak02_dir.vpk".to_string()],
    );

    assert_eq!(resolved, vec!["pak02_dir.vpk".to_string()]);
  }

  #[test]
  fn reorder_manifest_reconciliation_disables_entries_without_existing_vpks() {
    let temp = tempfile::tempdir().unwrap();
    let mut entry = ProfileVpkManifestEntry {
      enabled: true,
      current_vpks: vec!["pak01_dir.vpk".to_string()],
      ..Default::default()
    };

    let changed = ModManager::reconcile_manifest_entry_for_reorder(temp.path(), &mut entry, &[]);

    assert!(changed);
    assert!(!entry.enabled);
    assert!(entry.current_vpks.is_empty());
  }

  #[test]
  fn reorder_manifest_reconciliation_does_not_enable_disabled_entries_without_fallback() {
    let temp = tempfile::tempdir().unwrap();
    write_vpk(temp.path(), "pak01_dir.vpk");
    let mut entry = ProfileVpkManifestEntry {
      enabled: false,
      current_vpks: vec!["pak01_dir.vpk".to_string()],
      ..Default::default()
    };

    let changed = ModManager::reconcile_manifest_entry_for_reorder(temp.path(), &mut entry, &[]);

    assert!(!changed);
    assert!(!entry.enabled);
    assert_eq!(entry.current_vpks, vec!["pak01_dir.vpk".to_string()]);
  }

  #[test]
  fn reorder_manifest_reconciliation_does_not_enable_disabled_entries_from_fallback() {
    let temp = tempfile::tempdir().unwrap();
    write_vpk(temp.path(), "pak01_dir.vpk");
    let mut entry = ProfileVpkManifestEntry {
      enabled: false,
      disabled_vpks: vec!["123_disabled.vpk".to_string()],
      ..Default::default()
    };

    let changed = ModManager::reconcile_manifest_entry_for_reorder(
      temp.path(),
      &mut entry,
      &["pak01_dir.vpk".to_string()],
    );

    assert!(!changed);
    assert!(!entry.enabled);
    assert!(entry.current_vpks.is_empty());
    assert_eq!(entry.disabled_vpks, vec!["123_disabled.vpk".to_string()]);
  }

  #[test]
  fn reorder_by_remote_id_includes_enabled_manifest_mods_the_caller_omits() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    write_vpk(&addons_path, "pak01_dir.vpk");
    write_vpk(&addons_path, "pak02_dir.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "named",
      vec!["pak02_dir.vpk".to_string()],
      vec!["named.vpk".to_string()],
      Some(1),
    );
    manifest.mark_enabled(
      "omitted",
      vec!["pak01_dir.vpk".to_string()],
      vec!["omitted.vpk".to_string()],
      Some(0),
    );
    manifest.save(&addons_path).unwrap();

    let mut manager = test_manager(game.path());
    let updated = manager
      .reorder_mods_by_remote_id(
        vec![("named".to_string(), vec!["pak02_dir.vpk".to_string()], 0)],
        None,
      )
      .unwrap();

    assert_eq!(
      updated,
      vec![
        ("named".to_string(), vec!["pak01_dir.vpk".to_string()]),
        ("omitted".to_string(), vec!["pak02_dir.vpk".to_string()]),
      ]
    );

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(saved.mods["named"].order, Some(0));
    assert_eq!(saved.mods["omitted"].order, Some(1));
    assert_eq!(
      saved.mods["omitted"].current_vpks,
      vec!["pak02_dir.vpk".to_string()]
    );
  }

  #[test]
  fn reorder_by_remote_id_preserves_unmanaged_vpks_and_skips_their_numbers() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak01_dir.vpk"), b"user placed").unwrap();
    write_vpk(&addons_path, "pak02_dir.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "managed",
      vec!["pak02_dir.vpk".to_string()],
      vec!["managed.vpk".to_string()],
      Some(0),
    );
    manifest.save(&addons_path).unwrap();

    let mut manager = test_manager(game.path());
    let updated = manager
      .reorder_mods_by_remote_id(
        vec![("managed".to_string(), vec!["pak02_dir.vpk".to_string()], 0)],
        None,
      )
      .unwrap();

    assert_eq!(
      updated,
      vec![("managed".to_string(), vec!["pak02_dir.vpk".to_string()])]
    );
    assert_eq!(
      fs::read(addons_path.join("pak01_dir.vpk")).unwrap(),
      b"user placed"
    );
  }

  #[test]
  fn reorder_by_remote_id_never_enables_a_disabled_manifest_entry() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    write_vpk(&addons_path, "pak01_dir.vpk");
    write_vpk(&addons_path, "123_disabled.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_disabled(
      "123",
      vec!["123_disabled.vpk".to_string()],
      vec!["disabled.vpk".to_string()],
    );
    manifest.save(&addons_path).unwrap();

    let mut manager = test_manager(game.path());
    let updated = manager
      .reorder_mods_by_remote_id(
        vec![("123".to_string(), vec!["pak01_dir.vpk".to_string()], 0)],
        None,
      )
      .unwrap();

    assert!(updated.is_empty());
    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert!(!saved.mods["123"].enabled);
    assert!(saved.mods["123"].current_vpks.is_empty());
    assert!(addons_path.join("123_disabled.vpk").exists());
    assert!(addons_path.join("pak01_dir.vpk").exists());
  }

  fn journal_entry(mod_id: &str, old: &str, tmp: &str, new: &str) -> ReorderJournalEntry {
    ReorderJournalEntry {
      mod_id: mod_id.to_string(),
      old_name: old.to_string(),
      tmp_name: tmp.to_string(),
      final_name: new.to_string(),
    }
  }

  #[test]
  fn recovery_is_a_no_op_without_a_journal_or_legacy_directory() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    write_vpk(&addons_path, "pak01_dir.vpk");
    let mut manager = test_manager(game.path());

    let report = manager.recover_pending_reorder(None).unwrap();

    assert!(report.restored_vpks.is_empty());
    assert!(!report.manifest_updated);
    assert!(!addons_path.join(".dmm.json").exists());
  }

  #[test]
  fn recovery_rolls_staged_files_back_when_staging_was_interrupted() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    // Staging renamed the first file and crashed before the second.
    write_vpk(&addons_path, "dmm_reorder_second_0.vpk.tmp");
    write_vpk(&addons_path, "pak01_dir.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "second",
      vec!["pak02_dir.vpk".to_string()],
      vec!["second.vpk".to_string()],
      Some(1),
    );
    manifest.mark_enabled(
      "first",
      vec!["pak01_dir.vpk".to_string()],
      vec!["first.vpk".to_string()],
      Some(0),
    );
    manifest.save(&addons_path).unwrap();

    ReorderJournal::new(vec![
      journal_entry(
        "second",
        "pak02_dir.vpk",
        "dmm_reorder_second_0.vpk.tmp",
        "pak01_dir.vpk",
      ),
      journal_entry(
        "first",
        "pak01_dir.vpk",
        "dmm_reorder_first_1.vpk.tmp",
        "pak02_dir.vpk",
      ),
    ])
    .save(&addons_path)
    .unwrap();

    let mut manager = test_manager(game.path());
    let report = manager.recover_pending_reorder(None).unwrap();

    assert_eq!(report.restored_vpks, vec!["pak02_dir.vpk".to_string()]);
    assert!(addons_path.join("pak01_dir.vpk").is_file());
    assert!(addons_path.join("pak02_dir.vpk").is_file());
    assert!(!ReorderJournal::exists(&addons_path));

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(
      saved.mods["second"].current_vpks,
      vec!["pak02_dir.vpk".to_string()]
    );
    assert_eq!(
      saved.mods["first"].current_vpks,
      vec!["pak01_dir.vpk".to_string()]
    );
  }

  #[test]
  fn recovery_does_not_clobber_a_promoted_file_sitting_on_an_old_name() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    // Promotion moved "first" onto pak02 and crashed before promoting "second",
    // so "second" can no longer roll back onto its own old name.
    fs::write(addons_path.join("pak02_dir.vpk"), b"first mod").unwrap();
    fs::write(
      addons_path.join("dmm_reorder_second_1.vpk.tmp"),
      b"second mod",
    )
    .unwrap();

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "first",
      vec!["pak01_dir.vpk".to_string()],
      vec!["first.vpk".to_string()],
      Some(0),
    );
    manifest.mark_enabled(
      "second",
      vec!["pak02_dir.vpk".to_string()],
      vec!["second.vpk".to_string()],
      Some(1),
    );
    manifest.save(&addons_path).unwrap();

    ReorderJournal::new(vec![
      journal_entry(
        "first",
        "pak01_dir.vpk",
        "dmm_reorder_first_0.vpk.tmp",
        "pak02_dir.vpk",
      ),
      journal_entry(
        "second",
        "pak02_dir.vpk",
        "dmm_reorder_second_1.vpk.tmp",
        "pak01_dir.vpk",
      ),
    ])
    .save(&addons_path)
    .unwrap();

    let mut manager = test_manager(game.path());
    let report = manager.recover_pending_reorder(None).unwrap();

    assert_eq!(report.restored_vpks, vec!["pak01_dir.vpk".to_string()]);
    assert_eq!(
      fs::read(addons_path.join("pak02_dir.vpk")).unwrap(),
      b"first mod"
    );
    assert_eq!(
      fs::read(addons_path.join("pak01_dir.vpk")).unwrap(),
      b"second mod"
    );

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(
      saved.mods["first"].current_vpks,
      vec!["pak02_dir.vpk".to_string()]
    );
    assert_eq!(
      saved.mods["second"].current_vpks,
      vec!["pak01_dir.vpk".to_string()]
    );
    assert!(saved.mods["first"].enabled);
    assert!(saved.mods["second"].enabled);
  }

  #[test]
  fn recovery_restores_legacy_temp_reorder_without_overwriting_live_vpks() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak01_dir.vpk"), b"live").unwrap();

    let legacy_dir = addons_path.join("temp_reorder");
    fs::create_dir_all(&legacy_dir).unwrap();
    fs::write(legacy_dir.join("pak01_dir.vpk"), b"stranded").unwrap();
    fs::write(legacy_dir.join("notes.txt"), b"not a vpk").unwrap();

    let mut manager = test_manager(game.path());
    let report = manager.recover_pending_reorder(None).unwrap();

    assert_eq!(report.restored_vpks, vec!["pak02_dir.vpk".to_string()]);
    assert_eq!(
      fs::read(addons_path.join("pak01_dir.vpk")).unwrap(),
      b"live"
    );
    assert_eq!(
      fs::read(addons_path.join("pak02_dir.vpk")).unwrap(),
      b"stranded"
    );
    // Left behind because a file we do not own is still inside it.
    assert!(legacy_dir.join("notes.txt").is_file());
  }

  #[test]
  fn recovery_removes_the_legacy_directory_once_it_is_empty() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    let legacy_dir = addons_path.join("temp_reorder");
    fs::create_dir_all(&legacy_dir).unwrap();
    write_vpk(&legacy_dir, "pak03_dir.vpk");

    let mut manager = test_manager(game.path());
    let report = manager.recover_pending_reorder(None).unwrap();

    assert_eq!(report.restored_vpks, vec!["pak03_dir.vpk".to_string()]);
    assert!(!legacy_dir.exists());
  }

  #[test]
  fn reorder_keeps_the_journal_until_the_manifest_save_succeeds() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    write_vpk(&addons_path, "pak01_dir.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["mod.vpk".to_string()],
      Some(0),
    );
    manifest.save(&addons_path).unwrap();

    let mut manager = test_manager(game.path());
    let mapping = vec![("123".to_string(), vec!["pak01_dir.vpk".to_string()])];
    manager
      .vpk_manager
      .reorder_vpks(&mapping, &addons_path)
      .unwrap();

    assert!(ReorderJournal::exists(&addons_path));

    manager
      .reorder_mods_by_remote_id(
        vec![("123".to_string(), vec!["pak01_dir.vpk".to_string()], 0)],
        None,
      )
      .unwrap();

    assert!(!ReorderJournal::exists(&addons_path));
  }

  #[test]
  fn purge_deletes_downloaded_files_when_addons_directory_is_missing() {
    let game = game_dir();
    let mods_store = tempfile::tempdir().unwrap();
    let mod_dir = downloaded_mod(mods_store.path(), "650634");
    let mut manager = test_manager(game.path());

    assert!(
      !game
        .path()
        .join("game")
        .join("citadel")
        .join("addons")
        .exists()
    );

    manager
      .purge_mod_from("650634".to_string(), Vec::new(), None, mods_store.path())
      .unwrap();

    assert!(!mod_dir.exists());
  }

  #[test]
  fn purge_deletes_downloaded_files_and_installed_vpks_when_addons_exist() {
    let game = game_dir();
    let addons_path = game.path().join("game").join("citadel").join("addons");
    fs::create_dir_all(&addons_path).unwrap();
    write_vpk(&addons_path, "pak01_dir.vpk");

    let mods_store = tempfile::tempdir().unwrap();
    let mod_dir = downloaded_mod(mods_store.path(), "650634");
    let mut manager = test_manager(game.path());

    manager
      .purge_mod_from(
        "650634".to_string(),
        vec!["pak01_dir.vpk".to_string()],
        None,
        mods_store.path(),
      )
      .unwrap();

    assert!(!mod_dir.exists());
    assert!(!addons_path.join("pak01_dir.vpk").exists());
  }

  /// After a restart the in-memory repository is empty; the old code only used
  /// the frontend list in that case and left disabled/renamed files behind.
  #[test]
  fn purge_unions_manifest_frontend_and_prefix_scan_with_an_empty_repository() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    write_vpk(&addons_path, "pak01_dir.vpk");
    write_vpk(&addons_path, "pak02_dir.vpk");
    write_vpk(&addons_path, "650634_extra.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "650634",
      vec!["pak01_dir.vpk".to_string()],
      vec!["a.vpk".to_string()],
      Some(0),
    );
    manifest.save(&addons_path).unwrap();

    let mods_store = tempfile::tempdir().unwrap();
    let mod_dir = downloaded_mod(mods_store.path(), "650634");
    let mut manager = test_manager(game.path());
    assert!(manager.mod_repository.get_mod("650634").is_none());

    let report = manager
      .purge_mod_from(
        "650634".to_string(),
        vec!["pak02_dir.vpk".to_string()],
        None,
        mods_store.path(),
      )
      .unwrap();

    assert!(!addons_path.join("pak01_dir.vpk").exists());
    assert!(!addons_path.join("pak02_dir.vpk").exists());
    assert!(!addons_path.join("650634_extra.vpk").exists());
    assert!(!mod_dir.exists());
    assert_eq!(report.removed_vpks.len(), 3);
    assert!(report.missing_vpks.is_empty());
    assert!(report.failed_vpks.is_empty());
    assert!(report.manifest_cleaned);
    assert!(!report.font_cleanup_failed);
    assert!(
      ProfileVpkManifest::load(&addons_path)
        .unwrap()
        .mods
        .is_empty()
    );
  }

  #[test]
  fn purge_is_idempotent_when_the_files_are_already_gone() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    let mods_store = tempfile::tempdir().unwrap();
    let mut manager = test_manager(game.path());

    let report = manager
      .purge_mod_from(
        "650634".to_string(),
        vec!["pak01_dir.vpk".to_string()],
        None,
        mods_store.path(),
      )
      .unwrap();

    assert!(report.removed_vpks.is_empty());
    assert_eq!(report.missing_vpks, vec!["pak01_dir.vpk".to_string()]);
    assert!(report.failed_vpks.is_empty());
    assert!(report.manifest_cleaned);
    assert!(!addons_path.join("pak01_dir.vpk").exists());
  }

  #[test]
  fn purge_keeps_the_manifest_paired_for_the_files_it_could_not_delete() {
    let mut entry = ProfileVpkManifestEntry {
      enabled: true,
      order: Some(2),
      current_vpks: vec![
        "pak01_dir.vpk".to_string(),
        "pak02_dir.vpk".to_string(),
        "pak03_dir.vpk".to_string(),
      ],
      disabled_vpks: Vec::new(),
      original_vpk_names: vec![
        "a.vpk".to_string(),
        "b.vpk".to_string(),
        "c.vpk".to_string(),
      ],
    };

    let surviving: HashSet<&str> = ["pak02_dir.vpk"].into_iter().collect();
    ModManager::retain_surviving_vpks(&mut entry, &surviving);

    assert!(entry.enabled);
    assert_eq!(entry.current_vpks, vec!["pak02_dir.vpk".to_string()]);
    assert_eq!(entry.original_vpk_names, vec!["b.vpk".to_string()]);
  }

  /// A deleted mod leaves a gap in the pak sequence; compaction closes it
  /// without disturbing the numbers a user-placed VPK occupies.
  #[test]
  fn compaction_after_a_purge_closes_the_hole_and_skips_unmanaged_numbers() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak02_dir.vpk"), b"user placed").unwrap();
    write_vpk(&addons_path, "pak01_dir.vpk");
    write_vpk(&addons_path, "pak03_dir.vpk");
    write_vpk(&addons_path, "pak04_dir.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "first",
      vec!["pak01_dir.vpk".to_string()],
      vec!["first.vpk".to_string()],
      Some(0),
    );
    manifest.mark_enabled(
      "middle",
      vec!["pak03_dir.vpk".to_string()],
      vec!["middle.vpk".to_string()],
      Some(1),
    );
    manifest.mark_enabled(
      "last",
      vec!["pak04_dir.vpk".to_string()],
      vec!["last.vpk".to_string()],
      Some(2),
    );
    manifest.save(&addons_path).unwrap();

    let mods_store = tempfile::tempdir().unwrap();
    let mut manager = test_manager(game.path());
    manager
      .purge_mod_from("middle".to_string(), Vec::new(), None, mods_store.path())
      .unwrap();
    manager.reorder_all_mods_for_profile(None).unwrap();

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(
      saved.mods["first"].current_vpks,
      vec!["pak01_dir.vpk".to_string()]
    );
    assert_eq!(saved.mods["first"].order, Some(0));
    assert_eq!(
      saved.mods["last"].current_vpks,
      vec!["pak03_dir.vpk".to_string()]
    );
    assert_eq!(saved.mods["last"].order, Some(1));
    assert!(!saved.mods.contains_key("middle"));
    assert_eq!(
      fs::read(addons_path.join("pak02_dir.vpk")).unwrap(),
      b"user placed"
    );
    assert!(!addons_path.join("pak04_dir.vpk").exists());
  }

  /// Compaction must not reshuffle by manifest order: an entry that never had
  /// one used to sort to the very end of the load order.
  #[test]
  fn compaction_keeps_order_less_entries_where_they_sit_on_disk() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    write_vpk(&addons_path, "pak02_dir.vpk");
    write_vpk(&addons_path, "pak05_dir.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "unordered",
      vec!["pak02_dir.vpk".to_string()],
      vec!["unordered.vpk".to_string()],
      None,
    );
    manifest.mark_enabled(
      "ordered",
      vec!["pak05_dir.vpk".to_string()],
      vec!["ordered.vpk".to_string()],
      Some(7),
    );
    manifest.save(&addons_path).unwrap();

    let mut manager = test_manager(game.path());
    manager.reorder_all_mods_for_profile(None).unwrap();

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(saved.mods["unordered"].order, Some(0));
    assert_eq!(
      saved.mods["unordered"].current_vpks,
      vec!["pak01_dir.vpk".to_string()]
    );
    assert_eq!(saved.mods["ordered"].order, Some(1));
    assert_eq!(
      saved.mods["ordered"].current_vpks,
      vec!["pak02_dir.vpk".to_string()]
    );
  }

  #[test]
  fn purge_rejects_mod_ids_that_escape_the_mods_store() {
    let game = game_dir();
    let root = tempfile::tempdir().unwrap();
    let mods_store = root.path().join("mods");
    fs::create_dir_all(&mods_store).unwrap();

    let outside = root.path().join("victim");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), b"not yours to delete").unwrap();

    let mut manager = test_manager(game.path());

    for mod_id in ["../victim", "..\\victim", "/etc"] {
      let result = manager.purge_mod_from(mod_id.to_string(), Vec::new(), None, &mods_store);

      assert!(matches!(result, Err(Error::InvalidInput(_))), "{mod_id}");
    }

    assert!(outside.join("keep.txt").exists());
  }

  fn installable(mod_id: &str, install_order: Option<u32>) -> Mod {
    Mod {
      id: mod_id.to_string(),
      name: "Cool Mod".to_string(),
      is_map: false,
      installed_vpks: Vec::new(),
      file_tree: None,
      install_order,
      original_vpk_names: Vec::new(),
    }
  }

  fn two_mod_profile(addons_path: &Path) {
    write_vpk(addons_path, "pak01_dir.vpk");
    write_vpk(addons_path, "pak02_dir.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "first",
      vec!["pak01_dir.vpk".to_string()],
      vec!["first.vpk".to_string()],
      Some(0),
    );
    manifest.mark_enabled(
      "second",
      vec!["pak02_dir.vpk".to_string()],
      vec!["second.vpk".to_string()],
      Some(1),
    );
    manifest.save(addons_path).unwrap();
  }

  #[test]
  fn install_appends_after_the_last_pak_and_records_the_order_it_was_given() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    two_mod_profile(&addons_path);
    write_vpk(&addons_path, "650634_new.vpk");

    let mut manager = test_manager(game.path());
    let installed = manager
      .install_mod(installable("650634", Some(2)), None, VpkPlacement::Append)
      .unwrap();

    assert_eq!(installed.installed_vpks, vec!["pak03_dir.vpk".to_string()]);

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(saved.mods["650634"].order, Some(2));
    // Installing renumbers nothing: the mods already in the profile keep both
    // their files and their recorded order.
    assert_eq!(
      saved.mods["first"].current_vpks,
      vec!["pak01_dir.vpk".to_string()]
    );
    assert_eq!(saved.mods["first"].order, Some(0));
    assert_eq!(
      saved.mods["second"].current_vpks,
      vec!["pak02_dir.vpk".to_string()]
    );
    assert_eq!(saved.mods["second"].order, Some(1));
  }

  /// A purge that could not delete every file leaves a hole in the pak
  /// sequence. Filling it would put the new mod ahead of mods its manifest
  /// order says it comes after.
  #[test]
  fn install_does_not_fill_the_hole_a_failed_purge_left_behind() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    write_vpk(&addons_path, "pak01_dir.vpk");
    write_vpk(&addons_path, "pak03_dir.vpk");
    write_vpk(&addons_path, "650634_new.vpk");

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "first",
      vec!["pak01_dir.vpk".to_string()],
      vec!["first.vpk".to_string()],
      Some(0),
    );
    manifest.mark_enabled(
      "last",
      vec!["pak03_dir.vpk".to_string()],
      vec!["last.vpk".to_string()],
      Some(2),
    );
    manifest.save(&addons_path).unwrap();

    let mut manager = test_manager(game.path());
    let installed = manager
      .install_mod(installable("650634", Some(3)), None, VpkPlacement::Append)
      .unwrap();

    assert_eq!(installed.installed_vpks, vec!["pak04_dir.vpk".to_string()]);
    assert!(!addons_path.join("pak02_dir.vpk").exists());
  }

  fn stage(addons_path: &Path, mod_id: &str, original: &str, bytes: &[u8]) {
    fs::write(
      addons_path.join(VpkManager::staged_vpk_name(mod_id, original)),
      bytes,
    )
    .unwrap();
  }

  fn staged_vpk(original: &str) -> StagedVpk {
    StagedVpk {
      original_name: original.to_string(),
      archive_name: "mod.zip".to_string(),
    }
  }

  fn staged_update<'a>(mod_id: &'a str, staged: &'a [StagedVpk]) -> StagedUpdate<'a> {
    StagedUpdate {
      mod_id,
      mod_name: "Cool Mod",
      is_map: false,
      previous_file_tree: None,
      frontend_vpks: &[],
      staged,
    }
  }

  #[test]
  fn staged_update_replaces_a_multi_vpk_install_and_keeps_its_order() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak01_dir.vpk"), b"old a").unwrap();
    fs::write(addons_path.join("pak02_dir.vpk"), b"old b").unwrap();

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()],
      vec!["a.vpk".to_string(), "b.vpk".to_string()],
      Some(4),
    );
    manifest.save(&addons_path).unwrap();

    stage(&addons_path, "123", "a.vpk", b"new a");
    stage(&addons_path, "123", "b.vpk", b"new b");
    let staged = vec![staged_vpk("a.vpk"), staged_vpk("b.vpk")];

    let mut manager = test_manager(game.path());
    manager.validate_staged_update(None, "123", &staged).unwrap();
    let installed = manager
      .apply_staged_update(staged_update("123", &staged), None)
      .unwrap();

    assert_eq!(
      installed.installed_vpks,
      vec!["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()]
    );
    assert_eq!(
      installed.original_vpk_names,
      vec!["a.vpk".to_string(), "b.vpk".to_string()]
    );
    assert_eq!(fs::read(addons_path.join("pak01_dir.vpk")).unwrap(), b"new a");
    assert_eq!(fs::read(addons_path.join("pak02_dir.vpk")).unwrap(), b"new b");
    assert!(
      !addons_path
        .join(VpkManager::staged_vpk_name("123", "a.vpk"))
        .exists()
    );

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    let entry = &saved.mods["123"];
    assert!(entry.enabled);
    assert_eq!(entry.order, Some(4));
    assert_eq!(
      entry.current_vpks,
      vec!["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()]
    );
    assert_eq!(
      entry.original_vpk_names,
      vec!["a.vpk".to_string(), "b.vpk".to_string()]
    );
  }

  #[test]
  fn staged_update_validation_rejects_an_empty_staged_file_before_anything_is_removed() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak01_dir.vpk"), b"old").unwrap();

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["a.vpk".to_string()],
      Some(0),
    );
    manifest.save(&addons_path).unwrap();

    stage(&addons_path, "123", "a.vpk", b"");
    let staged = vec![staged_vpk("a.vpk")];

    let manager = test_manager(game.path());
    let err = manager
      .validate_staged_update(None, "123", &staged)
      .unwrap_err();
    manager.discard_staged_update(None, "123", &staged);

    assert!(err.to_string().contains("is empty"), "{err}");
    assert_eq!(fs::read(addons_path.join("pak01_dir.vpk")).unwrap(), b"old");
    assert!(
      !addons_path
        .join(VpkManager::staged_vpk_name("123", "a.vpk"))
        .exists()
    );
    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(
      saved.mods["123"].current_vpks,
      vec!["pak01_dir.vpk".to_string()]
    );
  }

  #[test]
  fn staged_update_keeps_the_old_install_when_an_old_vpk_cannot_be_removed() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak01_dir.vpk"), b"old a").unwrap();
    // Opening a directory for write always fails, so the removal pre-check
    // rejects the batch before a single old file is deleted.
    fs::create_dir(addons_path.join("pak02_dir.vpk")).unwrap();

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string(), "pak02_dir.vpk".to_string()],
      vec!["a.vpk".to_string(), "b.vpk".to_string()],
      Some(2),
    );
    manifest.save(&addons_path).unwrap();

    stage(&addons_path, "123", "a.vpk", b"new a");
    let staged = vec![staged_vpk("a.vpk")];

    let mut manager = test_manager(game.path());
    let err = manager
      .apply_staged_update(staged_update("123", &staged), None)
      .unwrap_err();

    assert!(matches!(err, Error::VpkInUse(_)), "{err}");
    assert_eq!(fs::read(addons_path.join("pak01_dir.vpk")).unwrap(), b"old a");
    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert!(saved.mods["123"].enabled);
    assert_eq!(saved.mods["123"].order, Some(2));
  }

  #[test]
  fn staged_update_leaves_the_manifest_truthful_when_promotion_fails() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak01_dir.vpk"), b"old a").unwrap();
    // A directory on the promotion target cannot be removed or renamed over, so
    // the swap dies after the old install is already gone.
    fs::create_dir(addons_path.join("123_a.vpk")).unwrap();

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["a.vpk".to_string()],
      Some(1),
    );
    manifest.save(&addons_path).unwrap();

    stage(&addons_path, "123", "a.vpk", b"new a");
    let staged = vec![staged_vpk("a.vpk")];

    let mut manager = test_manager(game.path());
    manager
      .apply_staged_update(staged_update("123", &staged), None)
      .unwrap_err();

    assert!(!addons_path.join("pak01_dir.vpk").exists());
    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert!(
      !saved.mods.contains_key("123"),
      "manifest must not claim an install whose files are gone"
    );
  }

  #[test]
  fn staged_update_removes_old_vpks_named_only_by_the_frontend_or_found_on_disk() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak01_dir.vpk"), b"manifest").unwrap();
    fs::write(addons_path.join("pak05_dir.vpk"), b"frontend only").unwrap();
    fs::write(addons_path.join("123_extra.vpk"), b"prefix scan only").unwrap();

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "123",
      vec!["pak01_dir.vpk".to_string()],
      vec!["a.vpk".to_string()],
      Some(0),
    );
    manifest.save(&addons_path).unwrap();

    stage(&addons_path, "123", "a.vpk", b"new a");
    let staged = vec![staged_vpk("a.vpk")];

    // A fresh manager stands in for a restart: the in-memory repository is
    // empty, which is exactly when the old count-gated fallbacks gave up.
    let mut manager = test_manager(game.path());
    assert!(manager.mod_repository.get_mod("123").is_none());

    let frontend_vpks = vec!["pak05_dir.vpk".to_string()];
    let installed = manager
      .apply_staged_update(
        StagedUpdate {
          frontend_vpks: &frontend_vpks,
          ..staged_update("123", &staged)
        },
        None,
      )
      .unwrap();

    assert_eq!(installed.installed_vpks, vec!["pak01_dir.vpk".to_string()]);
    assert_eq!(fs::read(addons_path.join("pak01_dir.vpk")).unwrap(), b"new a");
    assert!(!addons_path.join("pak05_dir.vpk").exists());
    assert!(!addons_path.join("123_extra.vpk").exists());
  }

  /// pak01 / pak02 / pak03, with the mod under test sitting in the middle.
  fn sandwiched_profile(addons_path: &Path, middle_vpks: &[&str], middle_originals: &[&str]) {
    fs::write(addons_path.join("pak01_dir.vpk"), b"first").unwrap();
    for (index, vpk) in middle_vpks.iter().enumerate() {
      fs::write(addons_path.join(vpk), format!("middle {index}")).unwrap();
    }
    fs::write(addons_path.join("pak09_dir.vpk"), b"last").unwrap();

    let mut manifest = ProfileVpkManifest::default();
    manifest.mark_enabled(
      "first",
      vec!["pak01_dir.vpk".to_string()],
      vec!["first.vpk".to_string()],
      Some(0),
    );
    manifest.mark_enabled(
      "123",
      middle_vpks.iter().map(|v| (*v).to_string()).collect(),
      middle_originals.iter().map(|v| (*v).to_string()).collect(),
      Some(1),
    );
    manifest.mark_enabled(
      "last",
      vec!["pak09_dir.vpk".to_string()],
      vec!["last.vpk".to_string()],
      Some(2),
    );
    manifest.save(addons_path).unwrap();
  }

  #[test]
  fn staged_update_keeps_the_mod_on_the_pak_numbers_it_already_held() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    sandwiched_profile(&addons_path, &["pak02_dir.vpk"], &["a.vpk"]);

    stage(&addons_path, "123", "a.vpk", b"new a");
    let staged = vec![staged_vpk("a.vpk")];

    let mut manager = test_manager(game.path());
    let installed = manager
      .apply_staged_update(staged_update("123", &staged), None)
      .unwrap();

    assert_eq!(installed.installed_vpks, vec!["pak02_dir.vpk".to_string()]);
    assert_eq!(fs::read(addons_path.join("pak02_dir.vpk")).unwrap(), b"new a");

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(saved.mods["123"].order, Some(1));
    assert_eq!(fs::read(addons_path.join("pak01_dir.vpk")).unwrap(), b"first");
    assert_eq!(fs::read(addons_path.join("pak09_dir.vpk")).unwrap(), b"last");
  }

  /// The extra file cannot take a number another mod owns, so it appends; the
  /// mod itself still starts where it did.
  #[test]
  fn staged_update_with_more_vpks_keeps_its_slot_and_appends_the_surplus() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    sandwiched_profile(&addons_path, &["pak02_dir.vpk"], &["a.vpk"]);

    stage(&addons_path, "123", "a.vpk", b"new a");
    stage(&addons_path, "123", "b.vpk", b"new b");
    let staged = vec![staged_vpk("a.vpk"), staged_vpk("b.vpk")];

    let mut manager = test_manager(game.path());
    let installed = manager
      .apply_staged_update(staged_update("123", &staged), None)
      .unwrap();

    assert_eq!(
      installed.installed_vpks,
      vec!["pak02_dir.vpk".to_string(), "pak10_dir.vpk".to_string()]
    );
    assert_eq!(fs::read(addons_path.join("pak02_dir.vpk")).unwrap(), b"new a");
    assert_eq!(fs::read(addons_path.join("pak10_dir.vpk")).unwrap(), b"new b");

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(saved.mods["123"].order, Some(1));
    assert_eq!(fs::read(addons_path.join("pak09_dir.vpk")).unwrap(), b"last");
  }

  #[test]
  fn staged_update_with_fewer_vpks_keeps_the_lowest_number_it_held() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    sandwiched_profile(
      &addons_path,
      &["pak02_dir.vpk", "pak03_dir.vpk"],
      &["a.vpk", "b.vpk"],
    );

    stage(&addons_path, "123", "a.vpk", b"new a");
    let staged = vec![staged_vpk("a.vpk")];

    let mut manager = test_manager(game.path());
    let installed = manager
      .apply_staged_update(staged_update("123", &staged), None)
      .unwrap();

    assert_eq!(installed.installed_vpks, vec!["pak02_dir.vpk".to_string()]);
    assert_eq!(fs::read(addons_path.join("pak02_dir.vpk")).unwrap(), b"new a");
    assert!(!addons_path.join("pak03_dir.vpk").exists());

    let saved = ProfileVpkManifest::load(&addons_path).unwrap();
    assert_eq!(saved.mods["123"].order, Some(1));
    assert_eq!(fs::read(addons_path.join("pak09_dir.vpk")).unwrap(), b"last");
  }

  #[test]
  fn recovery_sweeps_orphaned_staged_files_and_leaves_live_vpks_alone() {
    let game = game_dir();
    let addons_path = addons_dir(&game);
    fs::write(addons_path.join("pak01_dir.vpk"), b"live").unwrap();
    stage(&addons_path, "123", "a.vpk", b"abandoned");
    stage(&addons_path, "456", "b.vpk", b"abandoned");

    let mut manager = test_manager(game.path());
    let report = manager.recover_pending_reorder(None).unwrap();

    assert_eq!(
      report.swept_staged_files,
      vec![
        "dmm_staged_123_a.vpk.part".to_string(),
        "dmm_staged_456_b.vpk.part".to_string(),
      ]
    );
    assert!(report.restored_vpks.is_empty());
    assert_eq!(fs::read(addons_path.join("pak01_dir.vpk")).unwrap(), b"live");
  }
}
