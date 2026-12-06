//! GUI selection and loading coordination. MIDI callback never touches the filesystem.
use nord_engine::{Engine, SampleBank, load_bank_with_sf2_preset, sf2};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak, mpsc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PianoKind {
    // IDs 0..5 are persisted in existing DAW sessions. Never renumber them.
    Astoria = 0,
    Royal = 1,
    Soft = 2,
    Felt = 3,
    Black = 4,
    Italian = 5,
    Ep8Nefertiti = 6,
    Dx7FullTines = 7,
}

impl PianoKind {
    pub(crate) const ALL: [Self; 8] = [
        Self::Astoria,
        Self::Royal,
        Self::Soft,
        Self::Felt,
        Self::Black,
        Self::Italian,
        Self::Ep8Nefertiti,
        Self::Dx7FullTines,
    ];

    pub(crate) fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Astoria,
            1 => Self::Royal,
            2 => Self::Soft,
            4 => Self::Black,
            5 => Self::Italian,
            6 => Self::Ep8Nefertiti,
            7 => Self::Dx7FullTines,
            _ => Self::Felt,
        }
    }

    pub(crate) fn from_filename(filename: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|piano| piano.filename() == filename)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Astoria => "Astoria Grand XL",
            Self::Royal => "Royal Grand 3D XL",
            Self::Soft => "Soft Grand XL",
            Self::Felt => "Felt Upright XL",
            Self::Black => "Black Upright Lrg",
            Self::Italian => "Italian Grand XL",
            Self::Ep8Nefertiti => "EP8 Nefertiti XL",
            Self::Dx7FullTines => "DX7 FullTines Lrg",
        }
    }

    pub(crate) fn filename(self) -> &'static str {
        match self {
            Self::Astoria => "Astoria Grand XL 6.1.npno",
            Self::Royal => "Royal Grand 3D XL 6.1.npno",
            Self::Soft => "Soft Grand XL 6.2.npno",
            Self::Felt => "Felt Upright XL 6.2.npno",
            Self::Black => "Black Upright Lrg 6.1.npno",
            Self::Italian => "Italian Grand XL 6.1.npno",
            Self::Ep8Nefertiti => "EP8 Nefertiti XL 6.2.npno",
            Self::Dx7FullTines => "DX7 FullTines Lrg 6.0.npno",
        }
    }
}

fn environment_path(get_env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    get_env(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn absolute_instrument_path(path: PathBuf, source: &str) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!(
            "{source} must contain an absolute sample bank (.sf2, .sfz, or .npno) file path: {}",
            path.display()
        ))
    }
}

#[cfg(windows)]
fn config_file_path(get_env: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let app_data = environment_path(get_env, "APPDATA")
        .ok_or("Set NORD_BANK_PATH / NORD_NPNO_PATH or NORD_BANK_DIR / NORD_NPNO_DIR, or configure APPDATA\\Nord\\instrument.path (APPDATA is missing)")?;
    Ok(app_data.join("Nord").join("instrument.path"))
}

#[cfg(not(windows))]
fn config_file_path(get_env: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let config_home = environment_path(get_env, "XDG_CONFIG_HOME")
        .or_else(|| environment_path(get_env, "HOME").map(|home| home.join(".config")))
        .ok_or("Set NORD_BANK_PATH / NORD_NPNO_PATH or NORD_BANK_DIR / NORD_NPNO_DIR, or configure HOME/XDG_CONFIG_HOME for nord-vst3/instrument.path")?;
    Ok(config_home.join("nord-vst3").join("instrument.path"))
}

fn configured_file_with(
    get_env: &impl Fn(&str) -> Option<OsString>,
    read_config: &impl Fn(&Path) -> io::Result<String>,
) -> Result<PathBuf, String> {
    if let Some(path) = environment_path(get_env, "NORD_BANK_PATH") {
        return absolute_instrument_path(path, "NORD_BANK_PATH");
    }
    if let Some(path) = environment_path(get_env, "NORD_NPNO_PATH") {
        return absolute_instrument_path(path, "NORD_NPNO_PATH");
    }
    let config = config_file_path(get_env)?;
    let contents = read_config(&config).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            format!(
                "No sample bank configured: {} is missing. Point NORD_BANK_PATH (or NORD_NPNO_PATH) to a .sf2/.sfz/.npno file, or NORD_BANK_DIR (or NORD_NPNO_DIR) to a bank folder",
                config.display()
            )
        } else {
            format!("Could not read {}: {error}", config.display())
        }
    })?;
    let trimmed = contents.trim().trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(format!(
            "Empty instrument path in {}. Set an absolute .sf2, .sfz, or .npno file path",
            config.display()
        ));
    }
    absolute_instrument_path(PathBuf::from(trimmed), &config.display().to_string())
}

pub(crate) fn configured_file() -> Result<PathBuf, String> {
    configured_file_with(&|key| std::env::var_os(key), &|path| read_config_file(path))
}

// Windows PowerShell 5 commonly writes instrument.path as UTF-16 LE. Support
// those text files as well as ordinary UTF-8 (including a UTF-8 BOM).
#[cfg(windows)]
fn read_config_file(path: &Path) -> io::Result<String> {
    let bytes = std::fs::read(path)?;
    if bytes.starts_with(&[0xff, 0xfe]) {
        let (chunks, remainder) = bytes[2..].as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "odd number of bytes in UTF-16 instrument.path",
            ));
        }
        let wide: Vec<u16> = chunks.iter().copied().map(u16::from_le_bytes).collect();
        return String::from_utf16(&wide)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err));
    }
    String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

#[cfg(not(windows))]
fn read_config_file(path: &Path) -> io::Result<String> {
    std::fs::read_to_string(path)
}

fn initial_kind_with(
    get_env: &impl Fn(&str) -> Option<OsString>,
    read_config: &impl Fn(&Path) -> io::Result<String>,
) -> PianoKind {
    // An explicit NORD_BANK_DIR populates slots starting at index 0 (Astoria).
    if environment_path(get_env, "NORD_BANK_DIR").is_some() {
        return PianoKind::Astoria;
    }
    configured_file_with(get_env, read_config)
        .ok()
        .and_then(|p| {
            if let Some(known) = p
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(PianoKind::from_filename)
            {
                return Some(known);
            }
            if is_open_bank_path(&p) {
                return Some(PianoKind::Astoria);
            }
            None
        })
        .unwrap_or(PianoKind::Felt)
}

pub(crate) fn initial_kind() -> PianoKind {
    initial_kind_with(&|key| std::env::var_os(key), &|path| read_config_file(path))
}

fn is_open_bank_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sf2") || ext.eq_ignore_ascii_case("sfz"))
}

pub(crate) fn has_explicit_directory() -> bool {
    std::env::var_os("NORD_BANK_DIR").is_some_and(|value| !value.is_empty())
        || std::env::var_os("NORD_NPNO_DIR").is_some_and(|value| !value.is_empty())
}

fn sample_directory_with(
    get_env: &impl Fn(&str) -> Option<OsString>,
    read_config: &impl Fn(&Path) -> io::Result<String>,
) -> Result<PathBuf, String> {
    for key in ["NORD_BANK_DIR", "NORD_NPNO_DIR"] {
        if let Some(dir) = environment_path(get_env, key) {
            if dir.is_absolute() {
                return Ok(dir);
            }
            return Err(format!(
                "{key} must be an absolute directory: {}",
                dir.display()
            ));
        }
    }
    let path = configured_file_with(get_env, read_config)?;
    Ok(path
        .parent()
        .ok_or("No directory in configured path")?
        .to_path_buf())
}

pub(crate) fn sample_directory() -> Result<PathBuf, String> {
    sample_directory_with(&|key| std::env::var_os(key), &|path| read_config_file(path))
}

// The host calls prepare_engine(root.join(kind.filename())), including on the
// first load. Allow a configured instrument to have a custom filename: its
// exact path wins for the initial kind, while other selections still use the
// standard filenames beside it. An explicit NORD_BANK_DIR / NORD_NPNO_DIR
// takes precedence.
fn resolve_instrument_path(
    requested: &Path,
    configured: Option<&Path>,
    explicit_directory: bool,
) -> PathBuf {
    if !explicit_directory
        && let (Some(kind), Some(configured)) = (
            requested
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(PianoKind::from_filename),
            configured,
        )
    {
        let initial = configured
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(PianoKind::from_filename)
            .unwrap_or(PianoKind::Felt);
        if kind == initial && configured.parent() == requested.parent() {
            return configured.to_path_buf();
        }
    }
    requested.to_path_buf()
}

fn effective_instrument_path(requested: &Path) -> PathBuf {
    if has_explicit_directory() {
        return requested.to_path_buf();
    }
    resolve_instrument_path(requested, configured_file().ok().as_deref(), false)
}

/// Resolved bank target for one of the 8 rack buttons (`.npno`, `.sf2`, or `.sfz`).
/// Stored off the RT thread and queried only by `initialize()`, loader workers, and GUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BankTarget {
    pub(crate) path: PathBuf,
    pub(crate) sf2_preset: Option<(u16, u16)>,
    pub(crate) label: String,
    pub(crate) format_tag: &'static str,
}

/// 8-slot rack library catalog supporting both proprietary `.npno` directories
/// and open-source `.sf2`/`.sfz` banks without changing saved DAW parameter IDs.
#[derive(Debug, Clone)]
pub(crate) struct SlotCatalog {
    slots: [Option<BankTarget>; 8],
    pub(crate) is_open_source_mode: bool,
}

impl SlotCatalog {
    pub(crate) fn default_npno(root: &Path) -> Self {
        let slots = std::array::from_fn(|index| {
            let kind = PianoKind::ALL[index];
            Some(BankTarget {
                path: root.join(kind.filename()),
                sf2_preset: None,
                label: kind.label().to_owned(),
                format_tag: "NPNO",
            })
        });
        Self {
            slots,
            is_open_source_mode: false,
        }
    }

    /// Discover banks in `root` (and optional `configured_file`) on setup threads.
    ///
    /// - If standard `.npno` libraries exist (or `configured_file` is `.npno`),
    ///   uses the classic 8 Nord slots identically to previous releases.
    /// - Otherwise, if a single `.sf2` is configured (or sole `.sf2` in `root`),
    ///   populates up to 8 slots from its melodic presets (e.g. GM Piano 0..7).
    /// - Otherwise populates up to 8 slots from discovered `.sf2` / `.sfz` files.
    pub(crate) fn discover(
        root: &Path,
        configured_file: Option<&Path>,
        explicit_directory: bool,
    ) -> Self {
        let configured_is_npno = !explicit_directory
            && configured_file
                .and_then(|p| p.extension())
                .is_some_and(|e| e.eq_ignore_ascii_case("npno"));
        let has_known_npno = PianoKind::ALL
            .iter()
            .any(|kind| root.join(kind.filename()).is_file());
        if configured_is_npno || has_known_npno {
            let slots = std::array::from_fn(|index| {
                let kind = PianoKind::ALL[index];
                let requested = root.join(kind.filename());
                let resolved =
                    resolve_instrument_path(&requested, configured_file, explicit_directory);
                let label = if resolved != requested {
                    pretty_stem(&resolved).unwrap_or_else(|| kind.label().to_owned())
                } else {
                    kind.label().to_owned()
                };
                Some(BankTarget {
                    path: resolved,
                    sf2_preset: None,
                    label,
                    format_tag: "NPNO",
                })
            });
            return Self {
                slots,
                is_open_source_mode: false,
            };
        }

        // Single explicitly configured .sf2 file -> expose up to 8 melodic presets.
        if !explicit_directory
            && let Some(file) = configured_file
            && file.is_file()
            && file
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("sf2"))
            && let Some(catalog) = Self::from_single_sf2(file)
        {
            return catalog;
        }

        // Scan directory for open-source .sf2 / .sfz files.
        let mut discovered = scan_open_banks(root);
        if !explicit_directory {
            if let Some(file) = configured_file
                && file.is_file()
                && is_open_bank_path(file)
                && !discovered.iter().any(|existing| existing == file)
            {
                discovered.insert(0, file.to_path_buf());
            } else if let Some(file) = configured_file
                && let Some(pos) = discovered.iter().position(|existing| existing == file)
            {
                let chosen = discovered.remove(pos);
                discovered.insert(0, chosen);
            }
        }

        if discovered.len() == 1
            && discovered[0]
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("sf2"))
            && let Some(catalog) = Self::from_single_sf2(&discovered[0])
        {
            return catalog;
        }

        if !discovered.is_empty() {
            let mut slots: [Option<BankTarget>; 8] = std::array::from_fn(|_| None);
            for (slot, path) in slots.iter_mut().zip(discovered.into_iter().take(8)) {
                let format_tag = if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("sf2"))
                {
                    "SF2"
                } else {
                    "SFZ"
                };
                let label = pretty_stem(&path).unwrap_or_else(|| format_tag.to_owned());
                *slot = Some(BankTarget {
                    path,
                    sf2_preset: None,
                    label,
                    format_tag,
                });
            }
            return Self {
                slots,
                is_open_source_mode: true,
            };
        }

        Self::default_npno(root)
    }

    fn from_single_sf2(path: &Path) -> Option<Self> {
        let presets = sf2::list_presets(path).ok()?;
        let mut melodic: Vec<_> = presets.iter().filter(|p| p.bank < 128).cloned().collect();
        if melodic.is_empty() {
            melodic = presets;
        }
        melodic.sort_by_key(|p| (p.bank, p.program));
        if melodic.is_empty() {
            return None;
        }
        let mut slots: [Option<BankTarget>; 8] = std::array::from_fn(|_| None);
        if melodic.len() == 1 {
            let only = &melodic[0];
            let label = if only.name.is_empty() {
                pretty_stem(path).unwrap_or_else(|| "SoundFont 2".to_owned())
            } else {
                only.name.clone()
            };
            slots[0] = Some(BankTarget {
                path: path.to_path_buf(),
                sf2_preset: Some((only.bank, only.program)),
                label,
                format_tag: "SF2",
            });
        } else {
            for (slot, preset) in slots.iter_mut().zip(melodic.into_iter().take(8)) {
                let label = if preset.name.is_empty() {
                    format!("Preset {}:{}", preset.bank, preset.program)
                } else {
                    preset.name
                };
                *slot = Some(BankTarget {
                    path: path.to_path_buf(),
                    sf2_preset: Some((preset.bank, preset.program)),
                    label,
                    format_tag: "SF2",
                });
            }
        }
        Some(Self {
            slots,
            is_open_source_mode: true,
        })
    }

    pub(crate) fn slot(&self, kind: PianoKind) -> Option<&BankTarget> {
        self.slots.get(kind as usize)?.as_ref()
    }

    /// Resolve the target to load for `kind`, falling back to slot 0 if an
    /// open-source catalog has fewer than 8 populated slots.
    pub(crate) fn target_for(&self, kind: PianoKind) -> Option<&BankTarget> {
        self.slot(kind)
            .or_else(|| self.slots.iter().flatten().next())
    }

    pub(crate) fn slot_label(&self, kind: PianoKind) -> String {
        if let Some(target) = self.slot(kind) {
            if self.is_open_source_mode {
                format!("{} [{}]", target.label, target.format_tag)
            } else {
                target.label.clone()
            }
        } else if self.is_open_source_mode {
            "—".to_owned()
        } else {
            kind.label().to_owned()
        }
    }
}

fn pretty_stem(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?.trim();
    if stem.is_empty() {
        return None;
    }
    Some(stem.replace(['_', '-'], " "))
}

fn scan_open_banks(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && is_open_bank_path(&path) {
            found.push(path);
        } else if path.is_dir() {
            subdirs.push(path);
        }
    }
    // If top-level folder has no .sf2/.sfz directly, look one level deeper
    // (common when extracting Salamander Grand Piano SFZ folders).
    if found.is_empty() {
        subdirs.sort();
        for dir in subdirs {
            if let Ok(sub_entries) = std::fs::read_dir(dir) {
                for entry in sub_entries.flatten() {
                    let path = entry.path();
                    if path.is_file() && is_open_bank_path(&path) {
                        found.push(path);
                    }
                }
            }
        }
    }
    found.sort_by(|a, b| {
        let a_name = a
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let b_name = b
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        a_name.cmp(&b_name)
    });
    found
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BankCacheKey {
    path: PathBuf,
    sf2_preset: Option<(u16, u16)>,
}

// Cache only weak references. A strong reference here used to pin *every*
// decoded library for the whole lifetime of the DAW, even after all racks
// switched away from it. Active rack engines already own Arc<dyn SampleBank>,
// so the cache can still share their PCM without retaining unused gigabytes.
static CACHE: OnceLock<Mutex<HashMap<BankCacheKey, Weak<dyn SampleBank>>>> = OnceLock::new();
// One large decode at a time across Rack A, Rack B and plugin instances.
// Keep this separate from CACHE so a corrupt decoder panic does not poison
// access to otherwise healthy cached instruments.
static DECODE_SERIALIZER: Mutex<()> = Mutex::new(());

fn cache_insert<K: Eq + std::hash::Hash, T: ?Sized>(
    cache: &mut HashMap<K, Weak<T>>,
    key: K,
    value: &Arc<T>,
) {
    cache.retain(|_, entry| entry.strong_count() > 0);
    cache.insert(key, Arc::downgrade(value));
}

pub(crate) fn prepare_engine(path: &Path, rate: f64) -> Result<Engine, String> {
    let resolved = effective_instrument_path(path);
    prepare_engine_with_preset(&resolved, None, rate)
}

pub(crate) fn prepare_engine_target(target: &BankTarget, rate: f64) -> Result<Engine, String> {
    prepare_engine_with_preset(&target.path, target.sf2_preset, rate)
}

fn prepare_engine_with_preset(
    path: &Path,
    sf2_preset: Option<(u16, u16)>,
    rate: f64,
) -> Result<Engine, String> {
    if !path.is_absolute() {
        return Err(format!(
            "Sample bank path must be absolute: {}",
            path.display()
        ));
    }
    let key = BankCacheKey {
        path: path.to_path_buf(),
        sf2_preset,
    };
    let serial = DECODE_SERIALIZER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    // Serialize expensive decoding across both loader workers. Keep the mutex
    // until the new bank is ready to avoid parallel peak-memory spikes.
    let cached = cache
        .lock()
        .map_err(|_| "Sample bank cache mutex poisoned".to_string())?
        .get(&key)
        .and_then(Weak::upgrade);
    let bank: Arc<dyn SampleBank> = if let Some(bank) = cached {
        bank
    } else {
        if !path.is_file() {
            return Err(format!(
                "Sample bank missing or inaccessible: {}. Set NORD_BANK_PATH / NORD_BANK_DIR (or NORD_NPNO_DIR / instrument.path) to a valid .sf2, .sfz, or .npno file",
                path.display()
            ));
        }
        let bank = load_bank_with_sf2_preset(path, sf2_preset)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let mut banks = cache
            .lock()
            .map_err(|_| "Sample bank cache mutex poisoned".to_string())?;
        cache_insert(&mut banks, key, &bank);
        bank
    };
    drop(serial);
    Ok(Engine::from_bank(bank, rate))
}

pub(crate) const UNLOADED: u8 = 0;
pub(crate) const LOADING: u8 = 1;
pub(crate) const READY: u8 = 2;
pub(crate) const FAILED: u8 = 3;

pub(crate) struct Status {
    pub(crate) phase: AtomicU8,
    pub(crate) active: AtomicU8,
    pub(crate) requested: AtomicU8,
    pub(crate) generation: AtomicU64,
    pub(crate) error: Mutex<String>,
    /// Human-readable active bank name (e.g. `"Acoustic Grand [SF2]"`).
    /// Written only by `initialize()` / loader threads and read only by the GUI.
    pub(crate) active_label: Mutex<String>,
    /// Discovered 8-slot catalog. Never touched on the real-time audio thread.
    pub(crate) catalog: RwLock<SlotCatalog>,
}

impl Status {
    pub(crate) fn new(selected: PianoKind) -> Self {
        Self {
            phase: AtomicU8::new(LOADING),
            active: AtomicU8::new(selected as u8),
            requested: AtomicU8::new(selected as u8),
            generation: AtomicU64::new(0),
            error: Mutex::new(String::new()),
            active_label: Mutex::new(String::new()),
            catalog: RwLock::new(SlotCatalog::default_npno(Path::new(""))),
        }
    }

    pub(crate) fn set_active_label(&self, engine: &Engine) {
        if let Ok(mut guard) = self.active_label.lock() {
            *guard = format!("{} [{}]", engine.bank().name(), engine.bank().format());
        }
    }

    pub(crate) fn set_catalog(&self, catalog: SlotCatalog) {
        if let Ok(mut guard) = self.catalog.write() {
            *guard = catalog;
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Request {
    pub(crate) kind: PianoKind,
    pub(crate) generation: u64,
    pub(crate) sample_rate: f64,
}

pub(crate) struct Loaded {
    pub(crate) request: Request,
    pub(crate) engine: Engine,
}

pub(crate) struct UiBridge {
    pub(crate) status: Arc<Status>,
    pub(crate) sender: mpsc::SyncSender<Request>,
    pub(crate) sample_rate_bits: AtomicU64,
}

impl UiBridge {
    pub(crate) fn request(&self, target: PianoKind) {
        let rate = f64::from_bits(self.sample_rate_bits.load(Ordering::Acquire));
        if rate < 8_000.0 {
            return; // The host still has to initialize the instrument.
        }
        let previous = self.status.requested.load(Ordering::Acquire);
        if previous == target as u8
            && !matches!(self.status.phase.load(Ordering::Acquire), FAILED | UNLOADED)
        {
            return;
        }
        let generation = self.status.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.status.requested.store(target as u8, Ordering::Release);
        self.status.phase.store(LOADING, Ordering::Release);
        let request = Request {
            kind: target,
            generation,
            sample_rate: rate,
        };
        if self.sender.try_send(request).is_err() {
            self.status.requested.store(previous, Ordering::Release);
            self.status.phase.store(FAILED, Ordering::Release);
            // Error text for a saturated channel is static in the editor, no
            // locks or allocations required when called by the audio thread.
        }
    }
}

/// This worker owns all decoding, construction and failed-load error strings.
pub(crate) fn loader_loop(
    receiver: mpsc::Receiver<Request>,
    sender: mpsc::SyncSender<Loaded>,
    root: PathBuf,
    status: Arc<Status>,
) {
    while let Ok(request) = receiver.recv() {
        if request.generation != status.generation.load(Ordering::Acquire) {
            continue;
        }
        let target = status
            .catalog
            .read()
            .ok()
            .and_then(|catalog| catalog.target_for(request.kind).cloned())
            .filter(|target| target.path.is_absolute());
        // A malformed sample decoder must not silently kill the loader and
        // leave the editor stuck at LOADING for the remainder of the session.
        let preparation = std::panic::catch_unwind(|| match &target {
            Some(resolved) => prepare_engine_target(resolved, request.sample_rate),
            None => {
                let file = root.join(request.kind.filename());
                prepare_engine(&file, request.sample_rate)
            }
        })
        .unwrap_or_else(|payload| {
            let details = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("unknown decoder panic");
            Err(format!("Piano loading failed unexpectedly: {details}"))
        });
        match preparation {
            Ok(engine) => {
                if request.generation != status.generation.load(Ordering::Acquire) {
                    continue; // Drop stale engine here on background thread.
                }
                status.set_active_label(&engine);
                if sender.send(Loaded { request, engine }).is_err() {
                    break;
                }
            }
            Err(message) => {
                if request.generation == status.generation.load(Ordering::Acquire) {
                    if let Ok(mut error) = status.error.lock() {
                        *error = message;
                    }
                    status.phase.store(FAILED, Ordering::Release);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cache_reuses_live_instruments_but_releases_inactive_libraries() {
        let path_a = PathBuf::from("piano-a.npno");
        let path_b = PathBuf::from("piano-b.npno");
        let mut cache: HashMap<PathBuf, Weak<usize>> = HashMap::new();
        let playing_a = Arc::new(42);
        cache_insert(&mut cache, path_a.clone(), &playing_a);
        let playing_a_second_rack = cache.get(&path_a).unwrap().upgrade().unwrap();
        assert!(Arc::ptr_eq(&playing_a, &playing_a_second_rack));

        drop(playing_a);
        assert!(cache.get(&path_a).unwrap().upgrade().is_some());
        drop(playing_a_second_rack);
        assert!(cache.get(&path_a).unwrap().upgrade().is_none());

        let playing_b = Arc::new(7);
        cache_insert(&mut cache, path_b.clone(), &playing_b);
        assert!(!cache.contains_key(&path_a), "expired piano must be pruned");
        assert!(Arc::ptr_eq(
            &cache.get(&path_b).unwrap().upgrade().unwrap(),
            &playing_b
        ));
    }

    #[test]
    fn unloaded_second_rack_can_request_its_initial_library_once() {
        let (sender, receiver) = mpsc::sync_channel(4);
        let status = Arc::new(Status::new(PianoKind::Royal));
        status.phase.store(UNLOADED, Ordering::Release);
        let bridge = UiBridge {
            status: Arc::clone(&status),
            sender,
            sample_rate_bits: AtomicU64::new(48_000_f64.to_bits()),
        };
        bridge.request(PianoKind::Royal);
        let first = receiver.try_recv().expect("initial B load is requested");
        assert_eq!(first.kind, PianoKind::Royal);
        assert_eq!(status.phase.load(Ordering::Acquire), LOADING);
        bridge.request(PianoKind::Royal);
        assert!(
            matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "a loading rack must not enqueue duplicate library decodes"
        );
    }

    #[cfg(windows)]
    const TEST_DIR: &str = r"C:\Nord Samples";
    #[cfg(not(windows))]
    const TEST_DIR: &str = "/tmp/nord-samples";

    #[test]
    fn explicit_directory_has_priority_and_must_be_absolute() {
        let root = PathBuf::from(TEST_DIR);
        let dir_env = |key: &str| match key {
            "NORD_NPNO_DIR" => Some(root.clone().into_os_string()),
            "NORD_NPNO_PATH" => Some(OsString::from("relative/instrument.npno")),
            _ => None,
        };
        assert_eq!(
            sample_directory_with(&dir_env, &|_| panic!("config must not be read")),
            Ok(root)
        );

        let invalid_env = |key: &str| match key {
            "NORD_NPNO_DIR" => Some(OsString::from("samples")),
            _ => None,
        };
        let error =
            sample_directory_with(&invalid_env, &|_| panic!("must not read config")).unwrap_err();
        assert!(error.contains("NORD_NPNO_DIR"));
        assert!(error.contains("absolute"));
    }

    #[test]
    fn explicit_instrument_path_skips_config_and_chooses_parent() {
        let file = PathBuf::from(TEST_DIR).join("my recorded piano.npno");
        let env = |key: &str| (key == "NORD_NPNO_PATH").then(|| file.clone().into_os_string());
        assert_eq!(
            configured_file_with(&env, &|_| panic!("NORD_NPNO_PATH overrides config")),
            Ok(file.clone())
        );
        assert_eq!(
            sample_directory_with(&env, &|_| panic!("NORD_NPNO_PATH overrides config")),
            Ok(PathBuf::from(TEST_DIR))
        );

        let relative =
            |key: &str| (key == "NORD_NPNO_PATH").then(|| OsString::from("samples/my-piano.npno"));
        let error =
            configured_file_with(&relative, &|_| panic!("config must not be read")).unwrap_err();
        assert!(error.contains("NORD_NPNO_PATH"));
        assert!(error.contains("absolute"));
    }

    #[test]
    fn chosen_instrument_path_can_have_custom_filename() {
        let root = PathBuf::from(TEST_DIR);
        let felt = root.join(PianoKind::Felt.filename());
        let royal = root.join(PianoKind::Royal.filename());
        let custom = root.join("Special Recorded Grand.npno");

        assert_eq!(resolve_instrument_path(&felt, Some(&custom), false), custom);
        assert_eq!(resolve_instrument_path(&royal, Some(&custom), false), royal);
        assert_eq!(resolve_instrument_path(&felt, Some(&custom), true), felt);
        let unrelated_dir = PathBuf::from(TEST_DIR).join("other").join("Custom.npno");
        assert_eq!(
            resolve_instrument_path(&felt, Some(&unrelated_dir), false),
            felt
        );
        let known = root.join(PianoKind::Dx7FullTines.filename());
        assert_eq!(resolve_instrument_path(&known, Some(&known), false), known);
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_config_prefers_xdg_and_falls_back_to_home() {
        let instrument = format!("{TEST_DIR}/Felt Upright XL 6.2.npno\n");
        let get_env = |key: &str| match key {
            "XDG_CONFIG_HOME" => Some(OsString::from("/tmp/custom-config")),
            "HOME" => Some(OsString::from("/home/musician")),
            _ => None,
        };
        let read = |path: &Path| {
            assert_eq!(
                path,
                Path::new("/tmp/custom-config/nord-vst3/instrument.path")
            );
            Ok(instrument.clone())
        };
        assert_eq!(
            configured_file_with(&get_env, &read).unwrap(),
            PathBuf::from(TEST_DIR).join(PianoKind::Felt.filename())
        );

        let only_home = |key: &str| (key == "HOME").then(|| OsString::from("/home/musician"));
        let read = |path: &Path| {
            assert_eq!(
                path,
                Path::new("/home/musician/.config/nord-vst3/instrument.path")
            );
            Ok(instrument.clone())
        };
        assert!(configured_file_with(&only_home, &read).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn windows_uses_appdata_nord_config_and_absolute_drive_paths() {
        let get_env = |key: &str| {
            (key == "APPDATA").then(|| OsString::from(r"C:\Users\Musician\AppData\Roaming"))
        };
        let read = |path: &Path| {
            assert_eq!(
                path,
                Path::new(r"C:\Users\Musician\AppData\Roaming\Nord\instrument.path")
            );
            Ok(format!(r"C:\Nord Samples\{}", PianoKind::Royal.filename()))
        };
        assert_eq!(
            configured_file_with(&get_env, &read).unwrap(),
            PathBuf::from(TEST_DIR).join(PianoKind::Royal.filename())
        );
        assert!(Path::new(r"\\server\share\pianos\Piano.npno").is_absolute());
        assert!(!Path::new(r"C:pianos\Piano.npno").is_absolute());
    }

    #[cfg(windows)]
    #[test]
    fn windows_accepts_powershell_utf16_config_file() {
        let mut bytes = vec![0xff, 0xfe];
        for unit in r"C:\Nord Samples\Felt Upright XL 6.2.npno".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("test")
            .replace([':', '/', '\\'], "_");
        let dir = std::env::temp_dir().join(format!(
            "nord-config-utf16-{}-{thread_name}.path",
            std::process::id(),
        ));
        std::fs::write(&dir, bytes).unwrap();
        let result = read_config_file(&dir);
        std::fs::remove_file(&dir).unwrap();
        assert_eq!(result.unwrap(), r"C:\Nord Samples\Felt Upright XL 6.2.npno");
    }

    #[test]
    fn configuration_errors_are_actionable() {
        let get_env = |key: &str| match key {
            #[cfg(windows)]
            "APPDATA" => Some(PathBuf::from(TEST_DIR).into_os_string()),
            #[cfg(not(windows))]
            "HOME" => Some(OsString::from("/home/musician")),
            _ => None,
        };
        let missing =
            configured_file_with(&get_env, &|_| Err(io::Error::from(io::ErrorKind::NotFound)))
                .unwrap_err();
        assert!(missing.contains("instrument.path"));
        assert!(missing.contains("NORD_NPNO_PATH"));
        assert!(missing.contains("NORD_NPNO_DIR"));
        assert!(
            configured_file_with(&get_env, &|_| Ok(" \r\n".into()))
                .unwrap_err()
                .contains("Empty")
        );
        assert!(
            configured_file_with(&get_env, &|_| Ok("relative/file.npno".into()))
                .unwrap_err()
                .contains("absolute")
        );
    }

    #[test]
    fn open_source_env_vars_take_priority_over_legacy_npno_vars() {
        let dir = PathBuf::from(TEST_DIR);
        let bank_file = dir.join("SalamanderGrand.sf2");
        let env = |key: &str| match key {
            "NORD_BANK_PATH" => Some(bank_file.clone().into_os_string()),
            "NORD_NPNO_PATH" => Some(OsString::from("/ignored/legacy.npno")),
            _ => None,
        };
        assert_eq!(
            configured_file_with(&env, &|_| panic!("must not read config")),
            Ok(bank_file)
        );
        let dir_env = |key: &str| match key {
            "NORD_BANK_DIR" => Some(dir.clone().into_os_string()),
            "NORD_NPNO_DIR" => Some(OsString::from("/ignored/dir")),
            _ => None,
        };
        assert_eq!(
            sample_directory_with(&dir_env, &|_| panic!("must not read config")),
            Ok(dir)
        );
    }

    #[test]
    fn slot_catalog_discovers_sfz_and_sf2_files_in_directory() {
        let dir = std::env::temp_dir().join(format!(
            "nord-catalog-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sfz_a = dir.join("01_Grand_Piano.sfz");
        let sfz_b = dir.join("02_Electric_Piano.sfz");
        std::fs::write(&sfz_a, "<region> sample=a.wav\n").unwrap();
        std::fs::write(&sfz_b, "<region> sample=b.wav\n").unwrap();

        let catalog = SlotCatalog::discover(&dir, Some(&sfz_b), false);
        assert!(catalog.is_open_source_mode);
        // Explicitly configured file moves to slot 0!
        assert_eq!(catalog.slot(PianoKind::Astoria).unwrap().path, sfz_b);
        assert_eq!(catalog.slot(PianoKind::Royal).unwrap().path, sfz_a);
        assert!(catalog.slot(PianoKind::Soft).is_none());
        // Unpopulated slots fall back cleanly to slot 0 so saved projects still play.
        assert_eq!(catalog.target_for(PianoKind::Felt).unwrap().path, sfz_b);
        assert!(catalog.slot_label(PianoKind::Astoria).contains("[SFZ]"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nord_bank_dir_starts_at_slot_zero_instead_of_felt() {
        let dir = PathBuf::from(TEST_DIR);

        // 1. NORD_BANK_DIR alone starts at slot 0 (PianoKind::Astoria, index 0), not Felt (slot 3).
        let bank_dir_only = |key: &str| {
            (key == "NORD_BANK_DIR").then(|| dir.clone().into_os_string())
        };
        let kind = initial_kind_with(&bank_dir_only, &|_| {
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert_eq!(kind, PianoKind::Astoria);
        assert_eq!(kind as usize, 0);

        // 2. NORD_BANK_DIR takes precedence even if an older instrument.path points to Felt.npno.
        let bank_dir_with_legacy_config = |key: &str| match key {
            "NORD_BANK_DIR" => Some(dir.clone().into_os_string()),
            #[cfg(windows)]
            "APPDATA" => Some(dir.clone().into_os_string()),
            #[cfg(not(windows))]
            "HOME" => Some(OsString::from("/home/musician")),
            _ => None,
        };
        let legacy_felt_config =
            |_: &Path| Ok(dir.join(PianoKind::Felt.filename()).display().to_string());
        assert_eq!(
            initial_kind_with(&bank_dir_with_legacy_config, &legacy_felt_config),
            PianoKind::Astoria
        );

        // 3. Legacy NORD_NPNO_DIR without NORD_BANK_DIR preserves Felt (slot 3) default.
        let legacy_npno_dir = |key: &str| {
            (key == "NORD_NPNO_DIR").then(|| dir.clone().into_os_string())
        };
        assert_eq!(
            initial_kind_with(&legacy_npno_dir, &|_| {
                Err(io::Error::from(io::ErrorKind::NotFound))
            }),
            PianoKind::Felt
        );

        // 4. End-to-end discovery with explicit_directory=true populates slot 0 first and ignores
        //    an unrelated legacy .npno configured_file.
        let temp = std::env::temp_dir().join(format!(
            "nord-bank-dir-slot0-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp).unwrap();
        let sfz_0 = temp.join("01_First_Grand.sfz");
        let sfz_1 = temp.join("02_Second_Upright.sfz");
        let sfz_2 = temp.join("03_Third_Soft.sfz");
        let sfz_3 = temp.join("04_Fourth_Electric.sfz");
        for p in [&sfz_0, &sfz_1, &sfz_2, &sfz_3] {
            std::fs::write(p, "<region> sample=a.wav\n").unwrap();
        }
        let unrelated_npno = dir.join(PianoKind::Felt.filename());
        let catalog = SlotCatalog::discover(&temp, Some(&unrelated_npno), true);
        assert!(catalog.is_open_source_mode);
        assert_eq!(catalog.target_for(kind).unwrap().path, sfz_0);
        assert_eq!(catalog.slot(PianoKind::Astoria).unwrap().path, sfz_0);
        assert_eq!(catalog.slot(PianoKind::Felt).unwrap().path, sfz_3);

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn eight_pianos_map_to_real_files_without_changing_existing_ids() {
        let actual = PianoKind::ALL.map(|item| item.filename());
        assert_eq!(
            actual,
            [
                "Astoria Grand XL 6.1.npno",
                "Royal Grand 3D XL 6.1.npno",
                "Soft Grand XL 6.2.npno",
                "Felt Upright XL 6.2.npno",
                "Black Upright Lrg 6.1.npno",
                "Italian Grand XL 6.1.npno",
                "EP8 Nefertiti XL 6.2.npno",
                "DX7 FullTines Lrg 6.0.npno",
            ]
        );
        for (id, kind) in PianoKind::ALL.into_iter().enumerate() {
            assert_eq!(kind as i32, id as i32, "saved Piano ID changed");
            assert_eq!(PianoKind::from_index(id as i32), kind);
            assert_eq!(PianoKind::from_filename(kind.filename()), Some(kind));
        }
        assert_eq!(PianoKind::from_index(-1), PianoKind::Felt);
        assert_eq!(PianoKind::from_index(6), PianoKind::Ep8Nefertiti);
        assert_eq!(PianoKind::from_index(7), PianoKind::Dx7FullTines);
        assert_eq!(PianoKind::from_index(8), PianoKind::Felt);
        assert_eq!(
            PianoKind::from_filename("Felt Upright XL 6.2 (1).npno"),
            None
        );
    }

    #[test]
    fn optional_real_hot_swap_delivers_audio_from_eight_distinct_pianos() {
        let Some(root) = std::env::var_os("NORD_TEST_SWITCH_DIR") else {
            return;
        };
        let root = PathBuf::from(root);
        assert!(root.is_absolute());
        let (requests, incoming) = mpsc::sync_channel(8);
        let (outgoing, loaded) = mpsc::sync_channel(8);
        let status = Arc::new(Status::new(PianoKind::Felt));
        let worker_status = Arc::clone(&status);
        let worker =
            std::thread::spawn(move || loader_loop(incoming, outgoing, root, worker_status));
        let mut signatures = Vec::new();

        for (index, piano) in PianoKind::ALL.into_iter().enumerate() {
            let generation = (index + 1) as u64;
            status.generation.store(generation, Ordering::Release);
            status.requested.store(piano as u8, Ordering::Release);
            status.phase.store(LOADING, Ordering::Release);
            requests
                .send(Request {
                    kind: piano,
                    generation,
                    sample_rate: 48_000.0,
                })
                .unwrap();
            let mut ready = loaded
                .recv_timeout(Duration::from_secs(90))
                .unwrap_or_else(|err| panic!("failed to prepare {}: {err}", piano.label()));
            assert_eq!(ready.request.kind, piano);
            ready.engine.note_on(60, 100);
            let mut peak = 0.0_f32;
            let mut energy = 0.0_f64;
            for _ in 0..16_000 {
                let audio = ready.engine.render_frame();
                peak = peak.max(audio[0].abs()).max(audio[1].abs());
                energy += f64::from(audio[0].abs() + audio[1].abs());
            }
            assert!(peak > 0.01, "{} produced silence", piano.label());
            signatures.push(energy);
            // The engine is dropped by the test worker, not in an audio callback.
        }

        for a in 0..signatures.len() {
            for b in a + 1..signatures.len() {
                assert!(
                    (signatures[a] - signatures[b]).abs() > 0.001,
                    "two different pianos unexpectedly produced identical signatures"
                );
            }
        }
        drop(requests);
        worker.join().unwrap();
    }

    #[test]
    fn optional_electric_pianos_load_and_hot_swap_without_daw() {
        let Some(root) = std::env::var_os("NORD_TEST_ELECTRIC_DIR") else {
            return;
        };
        let root = PathBuf::from(root);
        assert!(root.is_absolute());
        let (requests, incoming) = mpsc::sync_channel(2);
        let (outgoing, loaded) = mpsc::sync_channel(2);
        let status = Arc::new(Status::new(PianoKind::Felt));
        let worker_status = Arc::clone(&status);
        let worker =
            std::thread::spawn(move || loader_loop(incoming, outgoing, root, worker_status));

        let mut energies = [0.0_f64; 2];
        for (index, kind) in [PianoKind::Ep8Nefertiti, PianoKind::Dx7FullTines]
            .into_iter()
            .enumerate()
        {
            let generation = (index + 1) as u64;
            status.generation.store(generation, Ordering::Release);
            status.requested.store(kind as u8, Ordering::Release);
            status.phase.store(LOADING, Ordering::Release);
            requests
                .send(Request {
                    kind,
                    generation,
                    sample_rate: 48_000.0,
                })
                .unwrap();
            let mut result = loaded
                .recv_timeout(Duration::from_secs(90))
                .unwrap_or_else(|err| panic!("failed loading {}: {err}", kind.label()));
            assert_eq!(result.request.kind, kind);
            result.engine.note_on(60, 100);
            let mut peak = 0.0_f32;
            for _ in 0..16_000 {
                let [left, right] = result.engine.render_frame();
                assert!(left.is_finite() && right.is_finite());
                peak = peak.max(left.abs()).max(right.abs());
                energies[index] += f64::from(left.abs() + right.abs());
            }
            assert!(peak > 0.001, "{} produced silence", kind.label());
        }
        assert!((energies[0] - energies[1]).abs() > 0.001);
        drop(requests);
        worker.join().unwrap();
    }
}
