use crate::{
    cipher::Cipher,
    cx::CxEncryption,
    xp3::{Archive, Entry},
};
use anyhow::{Context, Result, ensure};
use krkrz_core::{Limits, storage_name};
use lru::LruCache;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::BTreeMap,
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

/// Mounted archives are resolved in mount order; later mounts override earlier ones.
/// All reads are from the original archives; mounting never extracts files.
pub struct Storage {
    pub project: PathBuf,
    project_prefix: String,
    pub archives: Vec<Archive>,
    pub catalog: BTreeMap<String, usize>,
    cipher: Option<Cipher>,
    search_paths: Vec<String>,
    limits: Limits,
    loose_directories: RefCell<BTreeMap<PathBuf, DirectoryIndex>>,
    resolutions: RefCell<LruCache<String, CachedResolution>>,
}

#[derive(Clone)]
enum ResolvedTarget {
    Loose(PathBuf),
    Archive { index: usize, member: String },
}

// Filesystem facts consulted during one resolution, including absent paths.
// Recheck them on cache hits so loose overrides and symlink changes stay visible.
#[derive(Default)]
struct ResolutionProbe {
    directories: BTreeMap<PathBuf, Option<fs::Metadata>>,
    canonical_paths: BTreeMap<PathBuf, PathBuf>,
}

struct CachedResolution {
    resolved: Option<(String, ResolvedTarget)>,
    probe: ResolutionProbe,
}

impl ResolutionProbe {
    fn unchanged(&self) -> bool {
        self.directories
            .iter()
            .all(|(path, old)| match (old, fs::metadata(path).ok()) {
                (Some(old), Some(new)) => same_metadata(old, &new),
                (None, None) => true,
                _ => false,
            })
            && self
                .canonical_paths
                .iter()
                .all(|(path, old)| path.canonicalize().is_ok_and(|new| new == *old))
    }
}

struct DirectoryIndex {
    metadata: fs::Metadata,
    // None records a case-insensitive collision, which must remain an error.
    entries: BTreeMap<String, Option<PathBuf>>,
}

impl DirectoryIndex {
    fn unchanged(&self, metadata: &fs::Metadata) -> bool {
        same_metadata(&self.metadata, metadata)
    }
}

fn same_metadata(old: &fs::Metadata, metadata: &fs::Metadata) -> bool {
    if old.is_dir() != metadata.is_dir() || old.is_file() != metadata.is_file() {
        return false;
    }
    let modified = old.modified().ok();
    if modified.is_none() || modified != metadata.modified().ok() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (old.dev(), old.ino(), old.ctime(), old.ctime_nsec())
            != (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        {
            return false;
        }
    }
    true
}
impl Storage {
    pub fn open(project: &Path, cipher: Option<Cipher>, limits: Limits) -> Result<Self> {
        let project = project.canonicalize()?;
        let mut files = Vec::new();
        let mut executables = Vec::new();
        for entry in fs::read_dir(&project)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("xp3"))
            {
                files.push(path);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                && path.is_file()
            {
                executables.push(path);
            }
        }
        files.sort_by_key(|p| archive_priority(p));
        executables.sort();
        let project_prefix = format!("{}/", project.display());
        let mut storage = Self {
            project,
            project_prefix,
            archives: vec![],
            catalog: BTreeMap::new(),
            cipher,
            search_paths: vec![],
            limits,
            loose_directories: RefCell::new(BTreeMap::new()),
            resolutions: RefCell::new(LruCache::new(NonZeroUsize::new(4096).unwrap())),
        };
        // Embedded resources form the base. Separate archives retain patch priority.
        for path in executables {
            if let Some(archive) = Archive::open_embedded(&path, limits)? {
                storage.mount_archive(archive);
            }
        }
        for path in files {
            storage.mount(&path, limits)?;
        }
        Ok(storage)
    }
    pub fn mount(&mut self, path: &Path, limits: Limits) -> Result<()> {
        let archive = Archive::open(path, limits)?;
        self.mount_archive(archive);
        Ok(())
    }
    fn mount_archive(&mut self, archive: Archive) {
        let index = self.archives.len();
        for name in archive.entries.keys() {
            self.catalog.insert(name.clone(), index);
        }
        self.archives.push(archive);
        self.resolutions.get_mut().clear();
    }
    /// Detect protected plaintext or select a supported cipher using the archive's
    /// checksum. Renaming a game directory or executable does not affect this.
    pub fn detect_cipher(&mut self) -> Result<Option<&'static str>> {
        let probe =
            self.catalog
                .iter()
                .filter_map(|(name, &index)| {
                    let entry = &self.archives[index].entries[name];
                    (entry.encrypted && entry.size > 0 && entry.size <= 4 * 1024 * 1024)
                        .then_some((name.clone(), index, entry.size))
                })
                .min_by_key(|(name, _, size)| (name != "startup.tjs", *size));
        let Some((name, index, _)) = probe else {
            ensure!(
                !self
                    .catalog
                    .iter()
                    .any(|(name, &index)| self.archives[index].entries[name].encrypted),
                "encrypted XP3 archives require an explicit cipher profile; no bounded probe entry is available"
            );
            return Ok(None);
        };
        // The XP3 protected bit is not proof of encryption. Some repacks keep
        // it after decrypting their payloads. Reads without a cipher verify
        // every protected entry independently before returning plaintext.
        if self.archives[index].verify(&name, None).is_ok() {
            self.cipher = None;
            return Ok(Some("plaintext"));
        }
        for (label, cipher) in [
            ("applique", Cipher::Applique),
            ("poring-soft", Cipher::PoringSoft),
        ] {
            if self.archives[index].verify(&name, Some(&cipher)).is_ok() {
                self.cipher = Some(cipher);
                return Ok(Some(label));
            }
        }
        for &(label, json) in crate::cx::BUILTIN_PROFILES {
            let cipher = Cipher::Cx(CxEncryption::from_json(json)?);
            if self.archives[index].verify(&name, Some(&cipher)).is_ok() {
                self.cipher = Some(cipher);
                return Ok(Some(label));
            }
        }
        anyhow::bail!(
            "encrypted XP3 archives do not match a supported cipher. Use --cx-profile FILE for another Cx profile"
        )
    }
    pub fn add_search_path(&mut self, path: &str) -> Result<()> {
        let path = self.normalize(path, true)?;
        if let Some((archive, _)) = path.split_once('>')
            && let Some(file) = self.loose_path(archive)?
            && !self.archives.iter().any(|mounted| mounted.path == file)
        {
            self.mount(&file, self.limits)?;
        }
        self.search_paths.retain(|existing| existing != &path);
        self.search_paths.push(path);
        self.resolutions.get_mut().clear();
        Ok(())
    }
    /// Normalize a storage name without requiring the file or directory to
    /// exist. Auto paths and patch selection belong to `resolve`, not this API.
    pub fn full_path(&self, name: &str) -> Result<String> {
        if name.is_empty() {
            return Ok(String::new());
        }
        ensure!(!name.contains('\0'), "NUL in storage name");
        let name = name.replace('\\', "/").to_ascii_lowercase();
        let name = krkrz_core::local_storage_path(&name);
        ensure!(
            !name.contains(':'),
            "unsupported storage medium or drive path"
        );
        let (outer, member) = name
            .split_once('>')
            .map_or((name, None), |(a, b)| (a, Some(b)));
        ensure!(
            !outer.is_empty(),
            "archive storage requires an archive name"
        );
        let absolute = if outer.starts_with('/') {
            outer.to_owned()
        } else {
            format!("{}/{outer}", self.project.display())
        };
        let outer = normalize_full_component(&absolute, true)?;
        let mut result = format!("file://.{outer}");
        if let Some(member) = member {
            ensure!(
                !member.contains('>'),
                "nested archive storage is not supported"
            );
            result.push('>');
            result.push_str(&normalize_full_component(member, false)?);
        }
        Ok(result)
    }
    /// Convert a storage name to a local path without auto-path lookup or
    /// an existence requirement. Archive members have no local path.
    pub fn local_name(&self, name: &str) -> Result<String> {
        let normalized = self.full_path(name)?;
        ensure!(
            !normalized.is_empty() && !normalized.contains('>'),
            "storage has no local filesystem path: {name}"
        );
        let local = krkrz_core::local_storage_path(&normalized);
        let mut path = PathBuf::from("/");
        // Storage names use ASCII case folding. Recover existing filesystem
        // spelling so the result also works on case-sensitive hosts.
        for component in local.split('/').filter(|part| !part.is_empty()) {
            let mut matched = None;
            if let Ok(entries) = fs::read_dir(&path) {
                for (count, entry) in entries.enumerate() {
                    ensure!(
                        count < self.limits.entries,
                        "local directory entry limit exceeded"
                    );
                    let entry = entry?;
                    if entry
                        .file_name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(component)
                    {
                        ensure!(
                            matched.is_none(),
                            "ambiguous case-insensitive storage name: {name}"
                        );
                        matched = Some(entry.file_name());
                    }
                }
            }
            path.push(matched.unwrap_or_else(|| component.into()));
        }
        let mut result = path.to_string_lossy().into_owned();
        if local.ends_with('/') && !result.ends_with('/') {
            result.push('/');
        }
        Ok(result)
    }
    fn normalize(&self, name: &str, directory: bool) -> Result<String> {
        let owned: Cow<'_, str> = if name.contains('\\') {
            Cow::Owned(name.replace('\\', "/"))
        } else {
            Cow::Borrowed(name)
        };
        let name = krkrz_core::local_storage_path(&owned);
        let prefix_len = self.project_prefix.len();
        let name = if name.is_char_boundary(prefix_len)
            && name[..prefix_len].eq_ignore_ascii_case(&self.project_prefix)
        {
            &name[prefix_len..]
        } else {
            name
        };
        if let Some((archive, member)) = name.split_once('>') {
            ensure!(
                !member.contains('>'),
                "nested archive storage is not supported"
            );
            let archive = storage_name(archive)?;
            let member = if directory && member.is_empty() {
                String::new()
            } else {
                storage_name(member)?
            };
            Ok(format!("{archive}>{member}"))
        } else if directory && (name.is_empty() || name == "." || name == "./") {
            Ok(String::new())
        } else {
            storage_name(name)
        }
    }
    fn archive_location<'a>(&self, name: &'a str) -> Option<(usize, &'a str)> {
        if let Some((archive, member)) = name.split_once('>') {
            self.archives
                .iter()
                .position(|a| {
                    a.path
                        .strip_prefix(&self.project)
                        .is_ok_and(|p| p.to_string_lossy().eq_ignore_ascii_case(archive))
                })
                .filter(|i| self.archives[*i].entries.contains_key(member))
                .map(|i| (i, member))
        } else {
            self.catalog.get(name).map(|i| (*i, name))
        }
    }
    fn locate(&self, name: &str, probe: &mut ResolutionProbe) -> Result<Option<ResolvedTarget>> {
        if let Some(path) = self.loose_path_with_metadata(name, probe)? {
            return Ok(Some(ResolvedTarget::Loose(path)));
        }
        Ok(self
            .archive_location(name)
            .map(|(index, member)| ResolvedTarget::Archive {
                index,
                member: member.to_owned(),
            }))
    }
    fn resolve_target(&self, name: &str) -> Result<(String, ResolvedTarget)> {
        let name = self.normalize(name, false)?;
        if let Some(cached) = self.resolutions.borrow_mut().get(&name)
            && cached.probe.unchanged()
        {
            return cached
                .resolved
                .clone()
                .with_context(|| format!("storage not found: {name}"));
        }
        let mut probe = ResolutionProbe::default();
        let resolved = self.resolve_probed(&name, &mut probe)?;
        // Bound retained names and filesystem dependencies. Never cache errors
        // (collisions, resource limits, escaped symlinks), only hits and misses.
        if name.len() <= 4096 && probe.directories.len() + probe.canonical_paths.len() <= 16 {
            let mut cache = self.resolutions.borrow_mut();
            cache.put(
                name.clone(),
                CachedResolution {
                    resolved: resolved.clone(),
                    probe,
                },
            );
        }
        resolved.with_context(|| format!("storage not found: {name}"))
    }
    pub fn resolve(&self, name: &str) -> Result<String> {
        Ok(self.resolve_target(name)?.0)
    }

    fn resolve_probed(
        &self,
        name: &str,
        probe: &mut ResolutionProbe,
    ) -> Result<Option<(String, ResolvedTarget)>> {
        // Auto paths often share the same missing loose directory. Validate
        // each directory once during this lookup, not once per candidate.
        if let Some(target) = self.locate(name, probe)? {
            return Ok(Some((name.to_owned(), target)));
        }
        if !name.contains('>') {
            // TVPGetPlacedPath searches the auto-path table by storage basename
            // after the direct lookup fails, even if the request has a directory.
            let basename = name.rsplit('/').next().unwrap_or(name);
            for path in self.search_paths.iter().rev() {
                let separator = if path.is_empty() || path.ends_with('>') {
                    ""
                } else {
                    "/"
                };
                let candidate = format!("{path}{separator}{basename}");
                if let Some(target) = self.locate(&candidate, probe)? {
                    return Ok(Some((candidate, target)));
                }
            }
        }
        // Kirikiri auto-paths must be registered explicitly. Do not silently choose
        // one of several basename matches from unrelated archive directories.
        Ok(None)
    }
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        let (name, target) = self.resolve_target(name)?;
        match target {
            ResolvedTarget::Loose(path) => {
                use std::io::Read;
                let file = fs::File::open(path)?;
                let len = file.metadata()?.len();
                ensure!(len <= self.limits.file_bytes, "loose storage exceeds limit");
                let mut bytes = Vec::with_capacity((len as usize).min(16 << 20));
                file.take(self.limits.file_bytes.saturating_add(1))
                    .read_to_end(&mut bytes)?;
                ensure!(
                    bytes.len() as u64 <= self.limits.file_bytes,
                    "loose storage exceeds limit"
                );
                Ok(bytes)
            }
            ResolvedTarget::Archive { index, member } => self.archives[index]
                .read_normalized(&member, self.cipher.as_ref())
                .with_context(|| format!("read {name}")),
        }
    }
    fn loose_path(&self, name: &str) -> Result<Option<PathBuf>> {
        self.loose_path_with_metadata(name, &mut ResolutionProbe::default())
    }

    fn loose_path_with_metadata(
        &self,
        name: &str,
        probe: &mut ResolutionProbe,
    ) -> Result<Option<PathBuf>> {
        if name.contains('>') {
            return Ok(None);
        }
        let mut path = self.project.clone();
        for component in name.split('/') {
            let Some(metadata) = probe
                .directories
                .entry(path.clone())
                .or_insert_with(|| fs::metadata(&path).ok())
                .as_ref()
            else {
                return Ok(None);
            };
            if !metadata.is_dir() {
                return Ok(None);
            }
            let mut cache = self.loose_directories.borrow_mut();
            if !cache
                .get(&path)
                .is_some_and(|index| index.unchanged(metadata))
            {
                let mut entries = BTreeMap::new();
                for (count, entry) in fs::read_dir(&path)?.enumerate() {
                    ensure!(
                        count < self.limits.entries,
                        "loose directory entry limit exceeded"
                    );
                    let entry = entry?;
                    entries
                        .entry(entry.file_name().to_string_lossy().to_ascii_lowercase())
                        .and_modify(|value| *value = None)
                        .or_insert_with(|| Some(entry.path()));
                }
                // Bound both directory count and total indexed names. Eviction
                // affects only lookup speed; metadata validates every cache hit.
                cache.remove(&path);
                if cache.len() >= 64
                    || cache
                        .values()
                        .map(|index| index.entries.len())
                        .sum::<usize>()
                        + entries.len()
                        > self.limits.entries
                {
                    cache.clear();
                }
                cache.insert(
                    path.clone(),
                    DirectoryIndex {
                        metadata: metadata.clone(),
                        entries,
                    },
                );
            }
            let key: Cow<'_, str> = if component.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(component.to_ascii_lowercase())
            } else {
                Cow::Borrowed(component)
            };
            let Some(next) = cache[&path].entries.get(key.as_ref()) else {
                return Ok(None);
            };
            let next = next
                .as_ref()
                .with_context(|| format!("ambiguous case-insensitive storage name: {name}"))?;
            // Revalidate symlinks even when the containing directory is cached.
            path = next.canonicalize()?;
            probe.canonical_paths.insert(next.clone(), path.clone());
            ensure!(
                path.starts_with(&self.project),
                "storage symlink escapes game directory: {name}"
            );
        }
        let is_file = probe
            .directories
            .entry(path.clone())
            .or_insert_with(|| fs::metadata(&path).ok())
            .as_ref()
            .is_some_and(fs::Metadata::is_file);
        Ok(is_file.then_some(path))
    }
    pub fn placed_path(&self, name: &str) -> Result<String> {
        match self.resolve_target(name)?.1 {
            ResolvedTarget::Loose(path) => Ok(path.to_string_lossy().into_owned()),
            ResolvedTarget::Archive { index, member } => {
                let archive = &self.archives[index];
                Ok(format!(
                    "{}>{}",
                    archive.path.display(),
                    archive.entries[&member].name
                ))
            }
        }
    }
    pub fn entry(&self, name: &str) -> Result<(&Path, &Entry)> {
        let (resolved, target) = self.resolve_target(name)?;
        let (index, member) = match &target {
            ResolvedTarget::Archive { index, member } => (*index, member.as_str()),
            ResolvedTarget::Loose(_) => self
                .archive_location(&resolved)
                .context("storage is a loose file, not an archive entry")?,
        };
        let archive = &self.archives[index];
        Ok((&archive.path, &archive.entries[member]))
    }
    pub fn verify(&mut self, name: &str) -> Result<()> {
        let (resolved, target) = self.resolve_target(name)?;
        match target {
            ResolvedTarget::Loose(_) => {
                anyhow::bail!("loose file has no XP3 checksum: {resolved}")
            }
            ResolvedTarget::Archive { index, member } => {
                self.archives[index].verify_normalized(&member, self.cipher.as_ref())
            }
        }
    }
    /// Extract a single explicitly named storage. Never overwrite an existing file.
    pub fn extract(&mut self, name: &str, destination: &Path) -> Result<()> {
        let bytes = self.read(name)?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = parent.canonicalize()?;
        ensure!(
            !parent.starts_with(&self.project),
            "extraction destination must be outside the game installation"
        );
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        file.write_all(&bytes)?;
        Ok(())
    }
}

fn normalize_full_component(path: &str, absolute: bool) -> Result<String> {
    let mut parts = Vec::new();
    let mut directory = path.ends_with('/');
    let mut components = path.split('/').peekable();
    while let Some(part) = components.next() {
        if part.is_empty() {
            continue;
        }
        // The installed engine collapses dot segments only when another path
        // separator follows. A final dot segment remains literal.
        if components.peek().is_some() && part.bytes().all(|c| c == b'.') {
            let parents = part.len() - 1;
            ensure!(parents <= parts.len(), "storage path escapes its root");
            parts.truncate(parts.len() - parents);
            directory = true;
        } else {
            parts.push(part);
            directory = false;
        }
    }
    let mut result = if absolute {
        String::from("/")
    } else {
        String::new()
    };
    result.push_str(&parts.join("/"));
    if (directory || path.ends_with('/')) && !result.is_empty() && !result.ends_with('/') {
        result.push('/');
    }
    Ok(result)
}
fn archive_priority(path: &Path) -> (bool, u64, String) {
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let patch = name.strip_prefix("patch").and_then(|n| {
        if n.is_empty() {
            Some(0)
        } else {
            n.parse().ok()
        }
    });
    (patch.is_some(), patch.unwrap_or(0), name)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patch_order_is_numeric() {
        let mut paths = [
            "patch10.xp3",
            "voice.xp3",
            "patch2.xp3",
            "data.xp3",
            "patch.xp3",
        ]
        .map(PathBuf::from);
        paths.sort_by_key(|p| archive_priority(p));
        assert_eq!(
            paths.map(|p| p.to_string_lossy().into_owned()),
            [
                "data.xp3",
                "voice.xp3",
                "patch.xp3",
                "patch2.xp3",
                "patch10.xp3"
            ]
        );
    }
    #[test]
    fn loose_files_resolve_case_and_registered_paths() {
        let project = tempfile::tempdir().unwrap();
        fs::create_dir(project.path().join("Scripts")).unwrap();
        fs::write(project.path().join("Scripts/Hello.TJS"), b"return 1;").unwrap();
        let mut storage = Storage::open(project.path(), None, Limits::default()).unwrap();
        assert!(storage.read("hello.tjs").is_err());
        storage.add_search_path("scripts/").unwrap();
        assert_eq!(storage.read("HELLO.tjs").unwrap(), b"return 1;");
        assert!(storage.verify("hello.tjs").is_err());
        fs::write(project.path().join("Scripts/hello.tjs"), b"return 2;").unwrap();
        assert!(storage.read("hello.tjs").is_err());
    }
    #[test]
    fn cached_directory_observes_creates_renames_removals_and_content_writes() {
        let project = tempfile::tempdir().unwrap();
        fs::create_dir(project.path().join("Scripts")).unwrap();
        let mut storage = Storage::open(project.path(), None, Limits::default()).unwrap();
        storage.add_search_path("scripts/").unwrap();
        assert!(storage.resolve("new.tjs").is_err());
        let file = project.path().join("Scripts/New.TJS");
        fs::write(&file, b"first").unwrap();
        assert_eq!(storage.read("new.tjs").unwrap(), b"first");
        fs::write(&file, b"updated").unwrap();
        assert_eq!(storage.read("new.tjs").unwrap(), b"updated");
        let renamed = project.path().join("Scripts/Renamed.TJS");
        fs::rename(&file, &renamed).unwrap();
        assert!(storage.resolve("new.tjs").is_err());
        assert_eq!(storage.read("renamed.tjs").unwrap(), b"updated");
        fs::remove_file(renamed).unwrap();
        assert!(storage.resolve("renamed.tjs").is_err());
    }

    #[test]
    fn resolution_cache_evicts_old_entries_and_refreshes_hits() {
        let project = tempfile::tempdir().unwrap();
        let storage = Storage::open(project.path(), None, Limits::default()).unwrap();
        storage
            .resolutions
            .borrow_mut()
            .resize(NonZeroUsize::new(2).unwrap());
        for name in ["old", "recent", "old", "new"] {
            assert!(storage.resolve(name).is_err());
        }
        let cache = storage.resolutions.borrow();
        assert_eq!(cache.len(), 2);
        assert!(cache.contains("old"));
        assert!(cache.contains("new"));
        assert!(!cache.contains("recent"));
    }

    #[cfg(unix)]
    #[test]
    fn resolution_cache_rechecks_symlink_targets_and_file_types() {
        let project = tempfile::tempdir().unwrap();
        let target = project.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("item"), b"value").unwrap();
        std::os::unix::fs::symlink(&target, project.path().join("alias")).unwrap();
        std::os::unix::fs::symlink(target.join("item"), project.path().join("file")).unwrap();
        let mut storage = Storage::open(project.path(), None, Limits::default()).unwrap();
        assert!(storage.resolve("alias/new").is_err());
        fs::write(target.join("new"), b"new").unwrap();
        assert_eq!(storage.read("alias/new").unwrap(), b"new");
        assert_eq!(storage.read("file").unwrap(), b"value");
        fs::remove_file(target.join("item")).unwrap();
        fs::create_dir(target.join("item")).unwrap();
        assert!(storage.resolve("file").is_err());
        fs::remove_dir(target.join("item")).unwrap();
        fs::write(target.join("item"), b"replacement").unwrap();
        assert_eq!(storage.read("file").unwrap(), b"replacement");
    }

    #[test]
    fn directory_cache_still_enforces_entry_limits_after_a_change() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join("a"), b"a").unwrap();
        let mut storage = Storage::open(
            project.path(),
            None,
            Limits {
                entries: 1,
                ..Limits::default()
            },
        )
        .unwrap();
        assert_eq!(storage.read("a").unwrap(), b"a");
        fs::write(project.path().join("b"), b"b").unwrap();
        assert!(
            storage
                .read("a")
                .unwrap_err()
                .to_string()
                .contains("entry limit")
        );
    }

    #[cfg(unix)]
    #[test]
    fn cached_directory_rechecks_retargeted_symlinks() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(project.path().join("inside.tjs"), b"inside").unwrap();
        fs::write(outside.path().join("secret.tjs"), b"outside").unwrap();
        let link = project.path().join("alias.tjs");
        std::os::unix::fs::symlink(project.path().join("inside.tjs"), &link).unwrap();
        let mut storage = Storage::open(project.path(), None, Limits::default()).unwrap();
        assert_eq!(storage.read("alias.tjs").unwrap(), b"inside");
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.tjs"), &link).unwrap();
        assert!(
            storage
                .read("alias.tjs")
                .unwrap_err()
                .to_string()
                .contains("escapes")
        );
    }
    #[cfg(unix)]
    #[test]
    fn loose_symlinks_cannot_escape_the_installation() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.tjs"), b"outside").unwrap();
        std::os::unix::fs::symlink(outside.path(), project.path().join("scripts")).unwrap();
        let mut storage = Storage::open(project.path(), None, Limits::default()).unwrap();
        assert!(storage.read("scripts/secret.tjs").is_err());
    }
}
