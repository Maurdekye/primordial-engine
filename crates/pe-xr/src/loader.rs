//! Finding and loading the OpenXR runtime, in Rust (spec 2).
//!
//! Windows has no system OpenXR loader: Khronos' loader is C++ that each application ships. What the
//! system does provide is the runtime's registration. So this does the loader's one essential job:
//! 1. find the active runtime's manifest ([`Discovery`]; injected, so tests never see the real one);
//! 2. resolve the library path against the manifest's folder, and open it with `libloading`, but only
//!    once the [`Guard`] allows it, because opening the library already runs the runtime's code;
//! 3. negotiate the loader-runtime interface (version 1) for any API version 1.x;
//! 4. build an `openxr::Entry` from the `xrGetInstanceProcAddr` the runtime returns.
//!
//! API layers are not loaded. Ported from @ballpit-viz's M0 check (`feasibility/xr-wgpu/src/loader.rs`
//! at f8e9c776), with Linux's lookup, the manifest's `functions` map, version checks and injection added.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use openxr::sys;

use crate::guard::{Guard, Refused};

/// The loader-runtime interface version this loader speaks.
pub const INTERFACE_VERSION: u32 = 1;
/// The lowest OpenXR API version accepted.
pub const MIN_API: sys::Version = sys::Version::new(1, 0, 0);
/// The highest offered: any 1.x, as Khronos' loader offers. Virtual Desktop's runtime refuses a maximum
/// of openxr-sys's own 1.1.58, because it is built against 1.1.62 [V: M0 report].
pub const MAX_API: sys::Version = sys::Version::new(1, 0x3ff, 0xfff);
/// The name of the negotiation entry point, unless the manifest's `functions` map renames it.
pub const NEGOTIATE_SYMBOL: &str = "xrNegotiateLoaderRuntimeInterface";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// No runtime is registered (no `XR_RUNTIME_JSON`, no registry value, no XDG file).
    NoRuntimeRegistered(String),
    /// A registration names a manifest that does not exist.
    ManifestMissing(PathBuf),
    ManifestInvalid {
        path: PathBuf,
        why: String,
    },
    LibraryMissing(PathBuf),
    /// The headset guard refused to open the library (spec 10.3).
    Refused(Refused),
    LibraryLoad {
        path: PathBuf,
        why: String,
    },
    NoNegotiateSymbol {
        library: PathBuf,
        symbol: String,
    },
    NegotiationFailed(String),
    VersionOutOfRange {
        interface: u32,
        api: String,
    },
    Entry(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::NoRuntimeRegistered(why) => {
                write!(f, "no OpenXR runtime is registered: {why}")
            }
            LoadError::ManifestMissing(p) => write!(f, "the registered OpenXR manifest {} does not exist", p.display()),
            LoadError::ManifestInvalid { path, why } => {
                write!(f, "the OpenXR manifest {} is invalid: {why}", path.display())
            }
            LoadError::LibraryMissing(p) => write!(f, "the OpenXR runtime library {} does not exist", p.display()),
            LoadError::Refused(r) => write!(f, "{r}"),
            LoadError::LibraryLoad { path, why } => write!(f, "loading {}: {why}", path.display()),
            LoadError::NoNegotiateSymbol { library, symbol } => {
                write!(f, "{} has no {symbol}", library.display())
            }
            LoadError::NegotiationFailed(why) => {
                write!(f, "negotiation with the runtime failed: {why}")
            }
            LoadError::VersionOutOfRange { interface, api } => {
                write!(
                    f,
                    "the runtime negotiated interface {interface} and API {api}, outside what this loader accepts"
                )
            }
            LoadError::Entry(why) => write!(f, "building the OpenXR entry: {why}"),
        }
    }
}

impl std::error::Error for LoadError {}

/// Where the active runtime's manifest is. Injected: tests use [`FixedManifest`] or [`NoRuntime`], never
/// [`SystemDiscovery`], because a runtime is registered on the machines we test on.
pub trait Discovery {
    fn active_manifest(&self) -> Result<PathBuf, LoadError>;
}

/// The real lookup: `XR_RUNTIME_JSON`, else the registry (Windows) or the XDG paths (Linux).
pub struct SystemDiscovery;

impl Discovery for SystemDiscovery {
    fn active_manifest(&self) -> Result<PathBuf, LoadError> {
        if let Some(p) = std::env::var_os("XR_RUNTIME_JSON") {
            return Ok(PathBuf::from(p));
        }
        platform_active_manifest()
    }
}

#[cfg(windows)]
fn platform_active_manifest() -> Result<PathBuf, LoadError> {
    let key = windows_registry::LOCAL_MACHINE
        .open(r"SOFTWARE\Khronos\OpenXR\1")
        .map_err(|e| LoadError::NoRuntimeRegistered(format!("HKLM\\SOFTWARE\\Khronos\\OpenXR\\1: {e}")))?;
    let value =
        key.get_string("ActiveRuntime").map_err(|e| LoadError::NoRuntimeRegistered(format!("ActiveRuntime: {e}")))?;
    Ok(PathBuf::from(value))
}

#[cfg(not(windows))]
fn platform_active_manifest() -> Result<PathBuf, LoadError> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let config_home =
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| home.map(|h| h.join(".config")));
    let config_dirs = std::env::var("XDG_CONFIG_DIRS").unwrap_or_else(|_| "/etc/xdg".into());
    let mut dirs: Vec<PathBuf> = config_home.into_iter().collect();
    dirs.extend(config_dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    xdg_candidates(&dirs, std::env::consts::ARCH)
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| LoadError::NoRuntimeRegistered("no active_runtime.json under the XDG config paths".into()))
}

/// The XDG candidates in order: for each config dir, the per-architecture file first, then the plain one.
#[cfg_attr(windows, allow(dead_code))]
fn xdg_candidates(dirs: &[PathBuf], arch: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for d in dirs {
        let base = d.join("openxr").join("1");
        out.push(base.join(format!("active_runtime.{arch}.json")));
        out.push(base.join("active_runtime.json"));
    }
    out
}

/// A fixed manifest path: for tests on fixture files, and for an explicit `--xr-manifest` setting.
pub struct FixedManifest(pub PathBuf);

impl Discovery for FixedManifest {
    fn active_manifest(&self) -> Result<PathBuf, LoadError> {
        Ok(self.0.clone())
    }
}

/// No runtime registered.
pub struct NoRuntime;

impl Discovery for NoRuntime {
    fn active_manifest(&self) -> Result<PathBuf, LoadError> {
        Err(LoadError::NoRuntimeRegistered("none registered".into()))
    }
}

/// The runtimes on this machine that can be opened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Installed {
    /// Those whose manifest reads and whose library is there, each once, the default first.
    pub runtimes: Vec<Manifest>,
    /// The manifest, among them, of the machine's own default.
    pub default: Option<PathBuf>,
}

/// The runtimes installed on this machine. Reads files and the registry only: no runtime is opened, so it needs no
/// guard.
pub fn installed() -> Installed {
    installed_from(platform_manifests(), platform_active_manifest().ok())
}

/// Whether the manifest at `path` names the runtime this machine opens by default.
pub fn is_default(path: &Path) -> bool {
    let library = |p: &Path| read_manifest(p).ok().map(|m| m.library);
    platform_active_manifest().ok().and_then(|p| library(&p)).is_some_and(|l| library(path) == Some(l))
}

/// [`installed`], from the runtimes' own manifests and the default's registration. The own manifest goes first, so a
/// library named by both keeps the path that stays the same: the default's can name another runtime later, or go (WiVRn
/// takes it away with the headset; @xr-eng).
fn installed_from(own: Vec<PathBuf>, active: Option<PathBuf>) -> Installed {
    let active = active.map(|p| real_path(&p).unwrap_or(p));
    let library = active.as_deref().and_then(|p| read_manifest(p).ok()).map(|m| m.library);
    let mut runtimes: Vec<Manifest> = Vec::new();
    for m in own.into_iter().chain(active).filter_map(|p| read_manifest(&p).ok()) {
        if m.library.is_file() && !runtimes.iter().any(|o| o.library == m.library) {
            runtimes.push(m);
        }
    }
    runtimes.sort_by_key(|m| Some(&m.library) != library.as_ref());
    let default = runtimes.first().filter(|m| Some(&m.library) == library.as_ref()).map(|m| m.path.clone());
    Installed { runtimes, default }
}

/// The registered runtimes' manifests: `AvailableRuntimes`, whose values are named by a manifest's path and 0 while it
/// is on.
#[cfg(windows)]
fn platform_manifests() -> Vec<PathBuf> {
    let Ok(key) = windows_registry::LOCAL_MACHINE.open(r"SOFTWARE\Khronos\OpenXR\1\AvailableRuntimes") else {
        return Vec::new();
    };
    let Ok(values) = key.values() else { return Vec::new() };
    values.filter_map(|(name, off)| (u32::try_from(off).ok()? == 0).then(|| name.into())).collect()
}

/// Linux registers only the active runtime, so this looks where the others put their manifests: the data folders'
/// `openxr/1`, WiVRn's Flatpak, and SteamVR where OpenVR's own list or the player's Steam library has it (@xr-eng).
#[cfg(not(windows))]
fn platform_manifests() -> Vec<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let home = var("HOME").map(PathBuf::from);
    let data_home = var("XDG_DATA_HOME").map(PathBuf::from).or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let data_dirs = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut dirs: Vec<PathBuf> = data_home.iter().cloned().collect();
    dirs.extend(std::env::split_paths(&data_dirs));
    let wivrn = "flatpak/app/io.github.wivrn.wivrn/current/active/files/share";
    dirs.push(Path::new("/var/lib").join(wivrn));
    dirs.extend(data_home.iter().map(|d| d.join(wivrn)));
    let mut out = Vec::new();
    for dir in dirs {
        let files = std::fs::read_dir(dir.join("openxr/1")).into_iter().flatten().filter_map(|e| Some(e.ok()?.path()));
        let mut found: Vec<PathBuf> = files.filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
        found.sort();
        out.extend(found);
    }
    if let Some(home) = home {
        let listed = std::fs::read_to_string(home.join(".config/openvr/openvrpaths.vrpath")).unwrap_or_default();
        let steamvr = openvr_runtimes(&listed).into_iter();
        let usual = [".steam/steam", ".local/share/Steam"].map(|s| home.join(s).join("steamapps/common/SteamVR"));
        out.extend(steamvr.chain(usual).map(|d| d.join("steamxr_linux64.json")));
    }
    out
}

/// The folders OpenVR's `openvrpaths.vrpath` lists as SteamVR's (its `runtime` array).
#[cfg_attr(windows, allow(dead_code))]
fn openvr_runtimes(text: &str) -> Vec<PathBuf> {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let list = v.get("runtime").and_then(|r| r.as_array()).into_iter().flatten();
    list.filter_map(|p| p.as_str()).map(PathBuf::from).collect()
}

/// A runtime manifest, parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub path: PathBuf,
    pub name: String,
    /// The runtime library, resolved against the manifest's folder when the manifest gives it relative.
    pub library: PathBuf,
    /// The negotiation entry point's name: the `functions` map's, or [`NEGOTIATE_SYMBOL`].
    pub negotiate_symbol: String,
}

/// Parse a manifest's text. `path` is where it was read from: a relative library path resolves against its folder.
pub fn parse_manifest(path: &Path, text: &str) -> Result<Manifest, LoadError> {
    parse_manifest_in(path, path.parent().unwrap_or(Path::new(".")), text)
}

/// [`parse_manifest`], with a relative library path resolved against `folder`.
fn parse_manifest_in(path: &Path, folder: &Path, text: &str) -> Result<Manifest, LoadError> {
    let invalid = |why: String| LoadError::ManifestInvalid { path: path.to_path_buf(), why };
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| invalid(e.to_string()))?;
    let rt = v.get("runtime").ok_or_else(|| invalid("no \"runtime\" object".into()))?;
    let lib = rt
        .get("library_path")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("no \"runtime.library_path\"".into()))?;
    let name = rt.get("name").and_then(|s| s.as_str()).unwrap_or("(unnamed)").to_string();
    let negotiate_symbol = match rt.get("functions") {
        None => NEGOTIATE_SYMBOL.to_string(),
        Some(map) => {
            let map = map.as_object().ok_or_else(|| invalid("\"runtime.functions\" is not an object".into()))?;
            match map.get(NEGOTIATE_SYMBOL) {
                None => NEGOTIATE_SYMBOL.to_string(),
                Some(alt) => alt
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid(format!("\"runtime.functions.{NEGOTIATE_SYMBOL}\" is not a name")))?
                    .to_string(),
            }
        }
    };
    let lib = PathBuf::from(lib);
    let library = if lib.is_relative() { folder.join(lib) } else { lib };
    Ok(Manifest { path: path.to_path_buf(), name, library, negotiate_symbol })
}

/// Read and parse the manifest at `path`, which must exist: a registration is never trusted on its own.
///
/// A relative library path resolves against the folder of the real file, with every symlink on the way followed, as
/// Khronos' loader does. WiVRn's manifest names `../../../lib/wivrn/libopenxr_wivrn.so` and is registered as a
/// symlink at `~/.config/openxr/1/active_runtime.json`, so the link's own folder would name a library that isn't
/// there (the likely cause of the friend test's first Linux run,
/// @ticket:primordial-engine/pe-xr-resolve-a-manifest-s-relative-library-path). `Manifest::path` stays the path as
/// registered, for the reports.
pub fn read_manifest(path: &Path) -> Result<Manifest, LoadError> {
    if !path.is_file() {
        return Err(LoadError::ManifestMissing(path.to_path_buf()));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| LoadError::ManifestInvalid { path: path.to_path_buf(), why: e.to_string() })?;
    let real = real_path(path).map_err(|e| LoadError::ManifestInvalid {
        path: path.to_path_buf(),
        why: format!("resolving its path: {e}"),
    })?;
    parse_manifest_in(path, real.parent().unwrap_or(Path::new(".")), &text)
}

/// The manifest's real path, with every symlink followed.
#[cfg(unix)]
fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path)
}

/// On Windows the registry names the manifest itself, and `canonicalize` would hand `LoadLibrary` a `\\?\` path: the
/// path as given, as before (Virtual Desktop and SteamVR load this way [V]).
#[cfg(not(unix))]
fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    Ok(path.to_path_buf())
}

/// Whether a negotiated interface and API version are ones this loader accepts.
pub fn versions_acceptable(interface: u32, api: sys::Version) -> bool {
    interface == INTERFACE_VERSION && api.major() == 1 && api >= MIN_API && api <= MAX_API
}

/// The API version to ask `xrCreateInstance` for: the negotiated one, capped at 1.1, because a 1.0-only
/// runtime refuses an instance that asks for 1.1 (spec 2). The patch number is left at 0.
pub fn instance_api_version(negotiated: sys::Version) -> sys::Version {
    if negotiated.minor() >= 1 { sys::Version::new(1, 1, 0) } else { sys::Version::new(1, 0, 0) }
}

/// The API version to ask `xrCreateInstance` for once more when the runtime refuses `asked` as unsupported
/// (`XR_ERROR_API_VERSION_UNSUPPORTED`): 1.0 after 1.1, and nothing after 1.0. A negotiated version is only an
/// upper bound: SteamVR negotiates 1.1 or later, then refuses an instance that asks for 1.1 (M1's solo check on
/// SteamVR, 2026-11-19; spec 2). Nothing pe-xr uses is core only in 1.1.
pub fn fallback_api_version(asked: sys::Version) -> Option<sys::Version> {
    (asked.major() == 1 && asked.minor() >= 1).then(|| sys::Version::new(1, 0, 0))
}

/// The runtime's library, kept loaded for as long as anything made through it lives: the entry, every
/// instance, and every GPU context made through the runtime, since the runtime may have hooked the Vulkan
/// dispatch (spec 4.1). Clone the `Arc` into whatever must outlive the instance.
pub struct RuntimeLibrary {
    pub path: PathBuf,
    _lib: libloading::Library,
}

/// A loaded runtime.
pub struct Runtime {
    pub manifest: Manifest,
    pub entry: openxr::Entry,
    pub interface_version: u32,
    pub api_version: sys::Version,
    pub library: Arc<RuntimeLibrary>,
}

impl Runtime {
    pub fn instance_api_version(&self) -> sys::Version {
        instance_api_version(self.api_version)
    }
}

/// Find, check and load the active runtime. Everything before opening the library runs without the
/// guard; opening it needs the guard's permit.
pub fn load(discovery: &dyn Discovery, guard: &Guard) -> Result<Runtime, LoadError> {
    let manifest = read_manifest(&discovery.active_manifest()?)?;
    if !manifest.library.is_file() {
        return Err(LoadError::LibraryMissing(manifest.library.clone()));
    }
    guard.check().map_err(LoadError::Refused)?;

    // SAFETY: opening the runtime's library runs its initialisers. That is the boundary the user's ruling
    // allows (the runtime is an operating-system component), and the guard has permitted it.
    let lib = unsafe { libloading::Library::new(&manifest.library) }
        .map_err(|e| LoadError::LibraryLoad { path: manifest.library.clone(), why: e.to_string() })?;
    let mut symbol = manifest.negotiate_symbol.clone().into_bytes();
    symbol.push(0);
    // SAFETY: the symbol has the signature the loader-runtime interface defines.
    let negotiate: libloading::Symbol<sys::pfn::NegotiateLoaderRuntimeInterface> = unsafe { lib.get(&symbol) }
        .map_err(|_| LoadError::NoNegotiateSymbol {
            library: manifest.library.clone(),
            symbol: manifest.negotiate_symbol.clone(),
        })?;
    let info = sys::NegotiateLoaderInfo {
        struct_type: sys::NegotiateLoaderInfo::TYPE,
        struct_version: sys::NegotiateLoaderInfo::VERSION,
        struct_size: std::mem::size_of::<sys::NegotiateLoaderInfo>(),
        min_interface_version: INTERFACE_VERSION,
        max_interface_version: INTERFACE_VERSION,
        min_api_version: MIN_API,
        max_api_version: MAX_API,
    };
    let mut request = sys::NegotiateRuntimeRequest {
        struct_type: sys::NegotiateRuntimeRequest::TYPE,
        struct_version: sys::NegotiateRuntimeRequest::VERSION,
        struct_size: std::mem::size_of::<sys::NegotiateRuntimeRequest>(),
        runtime_interface_version: 0,
        runtime_api_version: sys::Version::new(0, 0, 0),
        get_instance_proc_addr: None,
    };
    // SAFETY: both structs are fully initialised with their types, versions and sizes.
    let r = unsafe { negotiate(&info, &mut request) };
    if r != sys::Result::SUCCESS {
        return Err(LoadError::NegotiationFailed(format!("{r:?}")));
    }
    let (interface_version, api_version) = (request.runtime_interface_version, request.runtime_api_version);
    if !versions_acceptable(interface_version, api_version) {
        return Err(LoadError::VersionOutOfRange { interface: interface_version, api: format!("{api_version}") });
    }
    let gipa = request
        .get_instance_proc_addr
        .ok_or_else(|| LoadError::NegotiationFailed("the runtime returned no xrGetInstanceProcAddr".into()))?;
    // SAFETY: `gipa` comes from the runtime's own negotiation, and the library stays loaded (below).
    let entry = unsafe { openxr::Entry::from_get_instance_proc_addr(gipa, &()) }
        .map_err(|e| LoadError::Entry(e.to_string()))?;
    let library = Arc::new(RuntimeLibrary { path: manifest.library.clone(), _lib: lib });
    Ok(Runtime { manifest, entry, interface_version, api_version, library })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder for one test's fixture files.
    fn fixture_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-xr-loader-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(dir: &Path, file: &str, text: &str) -> PathBuf {
        let p = dir.join(file);
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn relative_library_path_resolves_against_the_manifest_folder() {
        // The host's own absolute folder and separator (Virtual Desktop's manifest says `.\\vd.dll` on Windows), so the
        // test means the same on every platform (tier 2, @provenance-eng).
        let folder = std::env::temp_dir().join("VD").join("OpenXR");
        let relative = format!(".{}vd.dll", std::path::MAIN_SEPARATOR);
        let text = format!(
            r#"{{"file_format_version":"1.0.0","runtime":{{"library_path":{},"name":"VD"}}}}"#,
            serde_json::to_string(&relative).unwrap()
        );
        let m = parse_manifest(&folder.join("vd.json"), &text).unwrap();
        assert!(m.library.is_absolute(), "{:?}", m.library);
        assert_eq!(m.library, folder.join(&relative));
        assert_eq!(m.name, "VD");
        assert_eq!(m.negotiate_symbol, NEGOTIATE_SYMBOL);
    }

    /// The menu's list holds only runtimes that are there, each once, the default first and under its own manifest's path,
    /// not its registration's.
    #[test]
    fn only_runtimes_that_are_there_are_listed_the_default_first_under_its_own_manifest() {
        let d = std::env::temp_dir().join(format!("pe-xr-installed-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let d = real_path(&d).unwrap();
        let manifest = |file: &str, name: &str, lib: &str| {
            let text = format!(r#"{{"runtime": {{"name": "{name}", "library_path": "{lib}"}}}}"#);
            std::fs::write(d.join(file), text).unwrap();
            d.join(file)
        };
        std::fs::write(d.join("a.dll"), "").unwrap();
        std::fs::write(d.join("b.dll"), "").unwrap();
        let (a, b) = (manifest("a.json", "A", "a.dll"), manifest("b.json", "B", "b.dll"));
        let own = vec![a.clone(), d.join("missing.json"), b.clone(), manifest("gone.json", "Gone", "gone.dll")];
        let active = manifest("active.json", "B as registered", "b.dll");
        let got = installed_from(own.clone(), Some(active.clone()));
        assert_eq!(got.runtimes.iter().map(|m| m.path.clone()).collect::<Vec<_>>(), [b.clone(), a.clone()]);
        assert_eq!(got.default, Some(b));
        // A default no manifest of its own names is still listed, and without a default nothing is called one.
        assert_eq!(installed_from(vec![a.clone()], Some(active.clone())).default, Some(active));
        assert_eq!(installed_from(own, None).default, None);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(openvr_runtimes(r#"{"runtime": ["/x/SteamVR", 3], "version": 1}"#), [PathBuf::from("/x/SteamVR")]);
        assert!(openvr_runtimes("").is_empty());
    }

    /// A manifest registered through a symlink in another folder (WiVRn's `active_runtime.json`): a relative library
    /// path resolves against the real file's folder, not the link's, and the reported path is the link.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_manifest_resolves_its_library_against_the_real_file() {
        let d = fixture_dir("symlink");
        let share = d.join("usr/share/openxr/1");
        let lib_dir = d.join("usr/lib/wivrn");
        let config = d.join("home/.config/openxr/1");
        for f in [&share, &lib_dir, &config] {
            std::fs::create_dir_all(f).unwrap();
        }
        let lib = write(&lib_dir, "libopenxr_wivrn.so", "not a library");
        let real = write(
            &share,
            "openxr_wivrn.json",
            r#"{"runtime":{"library_path":"../../../lib/wivrn/libopenxr_wivrn.so","name":"WiVRn"}}"#,
        );
        let link = config.join("active_runtime.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let m = read_manifest(&link).unwrap();
        assert_eq!(m.path, link);
        assert_eq!(std::fs::canonicalize(&m.library).unwrap(), std::fs::canonicalize(&lib).unwrap());
        // Through the link's own folder the library isn't there: what the old resolution named.
        assert!(!config.join("../../../lib/wivrn/libopenxr_wivrn.so").exists());
        // A link to the link resolves the same way.
        let link2 = d.join("active_runtime.json");
        std::os::unix::fs::symlink(&link, &link2).unwrap();
        assert!(read_manifest(&link2).unwrap().library.is_file());
        // A plain file still resolves against its own folder.
        assert!(read_manifest(&real).unwrap().library.is_file());
    }

    #[test]
    fn absolute_library_path_is_kept() {
        let abs = std::env::temp_dir().join("rt.so");
        let text =
            format!(r#"{{"runtime":{{"library_path":{}}}}}"#, serde_json::to_string(abs.to_str().unwrap()).unwrap());
        let m = parse_manifest(Path::new("/etc/xdg/openxr/1/active_runtime.json"), &text).unwrap();
        assert_eq!(m.library, abs);
        assert_eq!(m.name, "(unnamed)");
    }

    #[test]
    fn functions_map_renames_the_entry_point() {
        let m = parse_manifest(
            Path::new("m.json"),
            r#"{"runtime":{"library_path":"rt.dll","functions":{"xrNegotiateLoaderRuntimeInterface":"myNegotiate"}}}"#,
        )
        .unwrap();
        assert_eq!(m.negotiate_symbol, "myNegotiate");
        let m = parse_manifest(Path::new("m.json"), r#"{"runtime":{"library_path":"rt.dll","functions":{}}}"#).unwrap();
        assert_eq!(m.negotiate_symbol, NEGOTIATE_SYMBOL);
    }

    #[test]
    fn invalid_manifests_say_why() {
        for text in [
            "not json",
            r#"{}"#,
            r#"{"runtime":{}}"#,
            r#"{"runtime":{"library_path":""}}"#,
            r#"{"runtime":{"library_path":"a.dll","functions":[]}}"#,
            r#"{"runtime":{"library_path":"a.dll","functions":{"xrNegotiateLoaderRuntimeInterface":7}}}"#,
        ] {
            match parse_manifest(Path::new("m.json"), text) {
                Err(LoadError::ManifestInvalid { why, .. }) => assert!(!why.is_empty()),
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn no_runtime_registered_is_reported_not_panicked() {
        let e = load(&NoRuntime, &Guard::CLOSED).err().unwrap();
        assert!(matches!(e, LoadError::NoRuntimeRegistered(_)), "{e}");
    }

    #[test]
    fn a_registered_manifest_that_does_not_exist_is_refused() {
        // The shape of this PC's stale Meta registration.
        let gone = fixture_dir("gone").join("oculus_openxr_64.json");
        let e = load(&FixedManifest(gone.clone()), &Guard::CLOSED).err().unwrap();
        assert_eq!(e, LoadError::ManifestMissing(gone));
    }

    #[test]
    fn a_library_that_does_not_exist_is_refused_before_the_guard() {
        let d = fixture_dir("nolib");
        let m = write(&d, "rt.json", r#"{"runtime":{"library_path":"./missing-runtime.dll"}}"#);
        let e = load(&FixedManifest(m), &Guard::CLOSED).err().unwrap();
        assert!(matches!(e, LoadError::LibraryMissing(_)), "{e}");
    }

    #[test]
    fn the_guard_refuses_before_any_library_is_opened() {
        // The "library" exists (it is the manifest itself), so the only thing between it and being opened is
        // the guard. A closed guard must stop it.
        let d = fixture_dir("guard");
        let m = write(&d, "rt.json", r#"{"runtime":{"library_path":"rt.json"}}"#);
        let e = load(&FixedManifest(m), &Guard::CLOSED).err().unwrap();
        assert!(matches!(e, LoadError::Refused(_)), "{e}");
    }

    #[test]
    fn a_file_that_is_not_a_library_fails_to_load_with_a_reason() {
        // With the guard open, a non-library file fails in libloading: no runtime code exists to run.
        let d = fixture_dir("notlib");
        let m = write(&d, "rt.json", r#"{"runtime":{"library_path":"rt.json"}}"#);
        let open = Guard { real_env: None, configured_on: true };
        let e = load(&FixedManifest(m), &open).err().unwrap();
        assert!(matches!(e, LoadError::LibraryLoad { .. }), "{e}");
    }

    #[test]
    fn version_range() {
        assert!(versions_acceptable(1, sys::Version::new(1, 0, 0)));
        assert!(versions_acceptable(1, sys::Version::new(1, 1, 62)));
        assert!(!versions_acceptable(2, sys::Version::new(1, 1, 0)));
        assert!(!versions_acceptable(1, sys::Version::new(2, 0, 0)));
        assert!(!versions_acceptable(1, sys::Version::new(0, 9, 0)));
    }

    #[test]
    fn instance_version_is_capped_at_1_1() {
        assert_eq!(instance_api_version(sys::Version::new(1, 1, 62)), sys::Version::new(1, 1, 0));
        assert_eq!(instance_api_version(sys::Version::new(1, 2, 0)), sys::Version::new(1, 1, 0));
        assert_eq!(instance_api_version(sys::Version::new(1, 0, 34)), sys::Version::new(1, 0, 0));
    }

    /// SteamVR's case (M1's solo check, 2026-11-19): it negotiates 1.1 or later, so the instance first asks for 1.1,
    /// which it refuses as unsupported; the one retry asks for 1.0. A refused 1.0 has nothing lower to try.
    #[test]
    fn a_refused_1_1_is_asked_again_at_1_0_once() {
        let first = instance_api_version(sys::Version::new(1, 1, 49));
        assert_eq!(first, sys::Version::new(1, 1, 0));
        assert_eq!(fallback_api_version(first), Some(sys::Version::new(1, 0, 0)));
        assert_eq!(fallback_api_version(sys::Version::new(1, 0, 0)), None);
    }

    #[test]
    fn xdg_candidates_put_the_arch_file_first() {
        let c = xdg_candidates(&[PathBuf::from("/home/u/.config"), PathBuf::from("/etc/xdg")], "x86_64");
        assert_eq!(c.len(), 4);
        assert!(c[0].ends_with("openxr/1/active_runtime.x86_64.json"));
        assert!(c[1].ends_with("openxr/1/active_runtime.json"));
        assert!(c[2].starts_with("/etc/xdg"));
    }
}
