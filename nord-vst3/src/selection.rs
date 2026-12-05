//! GUI selection and loading coordination. MIDI callback never touches the filesystem.
use nord_engine::{Engine, Instrument};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};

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
            "{source} must contain an absolute .npno file path: {}",
            path.display()
        ))
    }
}

#[cfg(windows)]
fn config_file_path(get_env: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let app_data = environment_path(get_env, "APPDATA")
        .ok_or("Set NORD_NPNO_PATH or NORD_NPNO_DIR, or configure APPDATA\\Nord\\instrument.path (APPDATA is missing)")?;
    Ok(app_data.join("Nord").join("instrument.path"))
}

#[cfg(not(windows))]
fn config_file_path(get_env: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let config_home = environment_path(get_env, "XDG_CONFIG_HOME")
        .or_else(|| environment_path(get_env, "HOME").map(|home| home.join(".config")))
        .ok_or("Set NORD_NPNO_PATH or NORD_NPNO_DIR, or configure HOME/XDG_CONFIG_HOME for nord-vst3/instrument.path")?;
    Ok(config_home.join("nord-vst3").join("instrument.path"))
}

fn configured_file_with(
    get_env: &impl Fn(&str) -> Option<OsString>,
    read_config: &impl Fn(&Path) -> io::Result<String>,
) -> Result<PathBuf, String> {
    if let Some(path) = environment_path(get_env, "NORD_NPNO_PATH") {
        return absolute_instrument_path(path, "NORD_NPNO_PATH");
    }
    let config = config_file_path(get_env)?;
    let contents = read_config(&config).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            format!(
                "No NPNO instrument configured: {} is missing. Set NORD_NPNO_PATH to an absolute .npno file, or NORD_NPNO_DIR to the sample directory",
                config.display()
            )
        } else {
            format!("Could not read {}: {error}", config.display())
        }
    })?;
    let trimmed = contents.trim().trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(format!(
            "Empty instrument path in {}. Set an absolute .npno file path",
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
        let mut chunks = bytes[2..].chunks_exact(2);
        let wide: Vec<u16> = chunks
            .by_ref()
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        if !chunks.remainder().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "odd number of bytes in UTF-16 instrument.path",
            ));
        }
        return String::from_utf16(&wide)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err));
    }
    String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

#[cfg(not(windows))]
fn read_config_file(path: &Path) -> io::Result<String> {
    std::fs::read_to_string(path)
}

pub(crate) fn initial_kind() -> PianoKind {
    configured_file()
        .ok()
        .and_then(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .and_then(PianoKind::from_filename)
        })
        .unwrap_or(PianoKind::Felt)
}

fn sample_directory_with(
    get_env: &impl Fn(&str) -> Option<OsString>,
    read_config: &impl Fn(&Path) -> io::Result<String>,
) -> Result<PathBuf, String> {
    if let Some(dir) = environment_path(get_env, "NORD_NPNO_DIR") {
        if dir.is_absolute() {
            return Ok(dir);
        }
        return Err(format!(
            "NORD_NPNO_DIR must be an absolute directory: {}",
            dir.display()
        ));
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
// standard filenames beside it. An explicit NORD_NPNO_DIR takes precedence.
fn resolve_instrument_path(
    requested: &Path,
    configured: Option<&Path>,
    explicit_directory: bool,
) -> PathBuf {
    if !explicit_directory {
        if let (Some(kind), Some(configured)) = (
            requested
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(PianoKind::from_filename),
            configured,
        ) {
            let initial = configured
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(PianoKind::from_filename)
                .unwrap_or(PianoKind::Felt);
            if kind == initial && configured.parent() == requested.parent() {
                return configured.to_path_buf();
            }
        }
    }
    requested.to_path_buf()
}

fn effective_instrument_path(requested: &Path) -> PathBuf {
    if std::env::var_os("NORD_NPNO_DIR").is_some_and(|value| !value.is_empty()) {
        return requested.to_path_buf();
    }
    resolve_instrument_path(requested, configured_file().ok().as_deref(), false)
}

// Cache only weak references. A strong reference here used to pin *every*
// decoded 200 MB NPNO for the whole lifetime of REAPER, even after all racks
// switched away from it. Active rack engines already own Arc<Instrument>, so
// the cache can still share their PCM without retaining unused gigabytes.
static CACHE: OnceLock<Mutex<HashMap<PathBuf, Weak<Instrument>>>> = OnceLock::new();
// One large decode at a time across Rack A, Rack B and plugin instances.
// Keep this separate from CACHE so a corrupt decoder panic does not poison
// access to otherwise healthy cached instruments.
static DECODE_SERIALIZER: Mutex<()> = Mutex::new(());

fn cache_insert<T>(cache: &mut HashMap<PathBuf, Weak<T>>, path: PathBuf, value: &Arc<T>) {
    cache.retain(|_, entry| entry.strong_count() > 0);
    cache.insert(path, Arc::downgrade(value));
}

pub(crate) fn prepare_engine(path: &Path, rate: f64) -> Result<Engine, String> {
    if !path.is_absolute() {
        return Err(format!("NPNO path must be absolute: {}", path.display()));
    }
    let path = effective_instrument_path(path);
    let serial = DECODE_SERIALIZER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    // Serialize expensive NPNO decoding across both loader workers. Keep the
    // mutex until the new instrument is ready to avoid parallel peak-memory
    // spikes; weak cache entries share audio only while at least one rack is
    // actively using that library.
    let cached = cache
        .lock()
        .map_err(|_| "NPNO cache mutex poisoned".to_string())?
        .get(&path)
        .and_then(Weak::upgrade);
    let instrument = if let Some(instrument) = cached {
        instrument
    } else {
        if !path.is_file() {
            return Err(format!(
                "NPNO instrument missing or inaccessible: {}. Check NORD_NPNO_DIR, NORD_NPNO_PATH or instrument.path",
                path.display()
            ));
        }
        let instrument = Arc::new(
            Instrument::load(&path).map_err(|error| format!("{}: {error}", path.display()))?,
        );
        let mut instruments = cache
            .lock()
            .map_err(|_| "NPNO cache mutex poisoned".to_string())?;
        cache_insert(&mut instruments, path, &instrument);
        instrument
    };
    drop(serial);
    Ok(Engine::new(instrument, rate))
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
}

impl Status {
    pub(crate) fn new(selected: PianoKind) -> Self {
        Self {
            phase: AtomicU8::new(LOADING),
            active: AtomicU8::new(selected as u8),
            requested: AtomicU8::new(selected as u8),
            generation: AtomicU64::new(0),
            error: Mutex::new(String::new()),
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
        let file = root.join(request.kind.filename());
        // A malformed sample decoder must not silently kill the loader and
        // leave the editor stuck at LOADING for the remainder of the session.
        let preparation = std::panic::catch_unwind(|| prepare_engine(&file, request.sample_rate))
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
        let dir = std::env::temp_dir().join(format!(
            "nord-config-utf16-{}-{}.path",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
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
