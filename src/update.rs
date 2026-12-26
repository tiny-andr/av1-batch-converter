//! Static-feed updater: read one HTTPS JSON manifest, download the Windows
//! installer it points at, verify size + SHA-256, then launch that verified
//! installer silently and exit through the normal window-close path. The
//! installer waits for this process, updates the installed files and relaunches
//! the new version with a one-time localized result report.
//!
//! The installer is the only update carrier. The app never swaps its own exe.
//! No forge API (GitHub or otherwise) is called: the manifest can live on any
//! static HTTPS host (raw.githubusercontent.com, GitHub Pages, S3, nginx…).

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use semver::Version;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::{Host, Url};

use crate::i18n::Lang;

/// Filled by Cargo from Cargo.toml: one source of truth for the title bar.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// A static file in this repository's `main` branch. It is served by a plain
/// CDN, not the GitHub REST API, so there is no API rate limit to hit.
pub const DEFAULT_MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/tiny-andr/anque-video-converter/main/update.json";

/// `ANQUE_UPDATE_URL` overrides the feed at runtime (portable/enterprise
/// mirrors and the local integration test); `ANQUE_UPDATE_MANIFEST_URL` baked
/// in at compile time changes the default for custom builds.
pub fn manifest_url() -> String {
    if let Ok(url) = std::env::var("ANQUE_UPDATE_URL") {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(url) = option_env!("ANQUE_UPDATE_MANIFEST_URL") {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_MANIFEST_URL.to_string()
}

pub fn user_agent() -> String {
    format!(
        "AnqueVideoConverter/{} (Windows NT 10.0; x86_64)",
        CURRENT_VERSION
    )
}

const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_NOTE_BYTES: usize = 48 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const WINDOWS_TARGET: &str = "windows-x86_64";

/// Release artifact identity: `<product>-v<version>-<platform>-<arch>.exe`.
/// The Inno script (`OutputBaseFilename`), `build.bat`'s expected output,
/// `update.json` and this validator all have to name the same artifact;
/// `tests/docs_contract.rs` locks the four places together.
pub const INSTALLER_PRODUCT_NAME: &str = "AnqueVideoConverter";
pub const INSTALLER_PLATFORM_TAG: &str = "win-x64";

/// The one legal installer file name for a release version. The `v` belongs to
/// the file name only; the manifest's `version` field stays plain `x.y.z`.
pub fn installer_file_name(version: &Version) -> String {
    format!("{INSTALLER_PRODUCT_NAME}-v{version}-{INSTALLER_PLATFORM_TAG}.exe")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalizedNotes {
    pub zh: String,
    pub ja: String,
    pub en: String,
}

impl LocalizedNotes {
    /// Pick the active interface language, falling back to English and then to
    /// whichever translation the manifest actually provides.
    pub fn for_lang(&self, lang: Lang) -> &str {
        let preferred = match lang {
            Lang::Zh => &self.zh,
            Lang::Ja => &self.ja,
            Lang::En => &self.en,
        };
        if !preferred.trim().is_empty() {
            preferred
        } else if !self.en.trim().is_empty() {
            &self.en
        } else if !self.zh.trim().is_empty() {
            &self.zh
        } else {
            &self.ja
        }
    }

    fn from_value(value: &Value) -> Result<Self, UpdateError> {
        let obj = value
            .as_object()
            .ok_or_else(|| UpdateError::InvalidManifest("`notes` must be an object with zh / ja / en strings".into()))?;
        let get = |key: &str| -> Result<String, UpdateError> {
            match obj.get(key) {
                None | Some(Value::Null) => Ok(String::new()),
                Some(Value::String(s)) => {
                    if s.len() > MAX_NOTE_BYTES {
                        Err(UpdateError::InvalidManifest(format!("release notes `{key}` are too long")))
                    } else {
                        Ok(s.clone())
                    }
                }
                Some(_) => Err(UpdateError::InvalidManifest(format!("release notes `{key}` must be a string"))),
            }
        };
        let notes = LocalizedNotes { zh: get("zh")?, ja: get("ja")?, en: get("en")? };
        if notes.zh.trim().is_empty() && notes.ja.trim().is_empty() && notes.en.trim().is_empty() {
            return Err(UpdateError::InvalidManifest("the manifest carries no release notes".into()));
        }
        Ok(notes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateAsset {
    /// Bare installer file name, validated against the release naming rule.
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub version: Version,
    pub channel: String,
    pub published_at: Option<String>,
    pub notes: LocalizedNotes,
    pub asset: UpdateAsset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    InvalidUrl(String),
    Network(String),
    Http(u16),
    ManifestTooLarge,
    InvalidManifest(String),
    InvalidBinary,
    Io(String),
    SizeMismatch { expected: u64, actual: u64 },
    ChecksumMismatch { expected: String, actual: String },
    Install(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdateError::InvalidUrl(u) => write!(f, "update URL must use https (plain http is only allowed for loopback tests): {u}"),
            UpdateError::Network(e) => write!(f, "network error: {e}"),
            UpdateError::Http(code) => write!(f, "the update server answered HTTP {code}"),
            UpdateError::ManifestTooLarge => write!(f, "the version manifest is larger than {} KiB", MAX_MANIFEST_BYTES / 1024),
            UpdateError::InvalidManifest(e) => write!(f, "invalid version manifest: {e}"),
            UpdateError::InvalidBinary => write!(f, "the downloaded file is not a Windows executable"),
            UpdateError::Io(e) => write!(f, "file error: {e}"),
            UpdateError::SizeMismatch { expected, actual } => write!(f, "size mismatch: expected {expected} bytes, received {actual}"),
            UpdateError::ChecksumMismatch { expected, actual } => {
                // One full 64-character digest per line: it fits the dialog's
                // detail panel without breaking a hash across three rows.
                write!(f, "SHA-256 checksum mismatch\nexpected:   {expected}\nactual:     {actual}")
            }
            UpdateError::Install(e) => write!(f, "could not replace the running executable: {e}"),
        }
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Only HTTPS is accepted for real hosts. HTTP is tolerated for loopback so
/// the complete upgrade path can be exercised against a local static server.
pub fn validate_transport_url(raw: &str) -> Result<Url, UpdateError> {
    let url = Url::parse(raw.trim()).map_err(|_| UpdateError::InvalidUrl(raw.to_string()))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UpdateError::InvalidUrl(raw.to_string()));
    }
    match url.scheme() {
        "https" if url.host().is_some() => Ok(url),
        "http" if is_loopback(&url) => Ok(url),
        _ => Err(UpdateError::InvalidUrl(raw.to_string())),
    }
}

fn valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parse and validate schema v1 of the static manifest.
pub fn parse_manifest(text: &str) -> Result<ReleaseManifest, UpdateError> {
    let value: Value = serde_json::from_str(text).map_err(|e| UpdateError::InvalidManifest(format!("not valid JSON: {e}")))?;
    let obj = value.as_object().ok_or_else(|| UpdateError::InvalidManifest("the root must be a JSON object".into()))?;
    let schema = obj.get("schema").and_then(Value::as_u64).ok_or_else(|| UpdateError::InvalidManifest("missing numeric `schema`".into()))?;
    if schema != 1 {
        return Err(UpdateError::InvalidManifest(format!("unsupported manifest schema {schema}; this build understands schema 1")));
    }
    let version_text = obj
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| UpdateError::InvalidManifest("missing string `version`".into()))?;
    let version = Version::parse(version_text.trim()).map_err(|e| UpdateError::InvalidManifest(format!("`version` is not semantic versioning: {e}")))?;
    let channel = match obj.get("channel") {
        None | Some(Value::Null) => "stable".to_string(),
        Some(Value::String(s)) if s == "stable" => s.clone(),
        Some(Value::String(other)) => return Err(UpdateError::InvalidManifest(format!("unsupported channel `{other}`; this build follows stable"))),
        Some(_) => return Err(UpdateError::InvalidManifest("`channel` must be a string".into())),
    };
    let published_at = match obj.get("published_at") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.len() <= 64 => Some(s.clone()),
        Some(_) => return Err(UpdateError::InvalidManifest("`published_at` must be a short ISO-8601 string".into())),
    };
    let notes = match obj.get("notes") {
        Some(v) => LocalizedNotes::from_value(v)?,
        None => return Err(UpdateError::InvalidManifest("missing localized `notes`".into())),
    };
    let downloads = obj.get("downloads").and_then(Value::as_object).ok_or_else(|| UpdateError::InvalidManifest("missing `downloads` object".into()))?;
    let asset_value = downloads
        .get(WINDOWS_TARGET)
        .ok_or_else(|| UpdateError::InvalidManifest(format!("no `{WINDOWS_TARGET}` download in the manifest")))?;
    let asset = asset_value.as_object().ok_or_else(|| UpdateError::InvalidManifest("download entry must be an object".into()))?;
    let name = asset
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| UpdateError::InvalidManifest("download `name` is missing".into()))?;
    let expected_name = installer_file_name(&version);
    if name != expected_name {
        return Err(UpdateError::InvalidManifest(format!(
            "download `name` must be the release installer `{expected_name}` for version {version} on {INSTALLER_PLATFORM_TAG}, got `{name}`"
        )));
    }
    let url_text = asset.get("url").and_then(Value::as_str).ok_or_else(|| UpdateError::InvalidManifest("download `url` is missing".into()))?;
    let download_url = validate_transport_url(url_text).map_err(|_| UpdateError::InvalidManifest(format!("download `url` is not an accepted https URL: {url_text}")))?;
    if download_url.path_segments().and_then(|mut segments| segments.next_back()) != Some(name) {
        return Err(UpdateError::InvalidManifest(format!("download `url` must end with the validated asset name `{name}`: {url_text}")));
    }
    let sha_raw = asset.get("sha256").and_then(Value::as_str).ok_or_else(|| UpdateError::InvalidManifest("download `sha256` is missing".into()))?;
    let sha256 = sha_raw.trim().to_ascii_lowercase();
    if !valid_sha256(&sha256) {
        return Err(UpdateError::InvalidManifest("`sha256` must be exactly 64 hexadecimal characters".into()));
    }
    let size = asset.get("size").and_then(Value::as_u64).ok_or_else(|| UpdateError::InvalidManifest("download `size` must be a positive integer".into()))?;
    if size == 0 || size > MAX_DOWNLOAD_BYTES {
        return Err(UpdateError::InvalidManifest(format!("download `size` is outside the accepted range 1..={MAX_DOWNLOAD_BYTES}")));
    }
    Ok(ReleaseManifest {
        version,
        channel,
        published_at,
        notes,
        asset: UpdateAsset { name: name.to_string(), url: url_text.trim().to_string(), sha256, size },
    })
}

/// Semantic-versioning precedence: a stable release outranks its release
/// candidates, build metadata never changes precedence.
pub fn is_newer(candidate: &Version, current: &str) -> bool {
    match Version::parse(current.trim()) {
        // `Ord` on semver::Version breaks ties with build metadata for a total
        // order; update precedence follows SemVer 2.0.0, which ignores it.
        Ok(cur) => candidate.cmp_precedence(&cur) == std::cmp::Ordering::Greater,
        Err(_) => false,
    }
}

pub fn update_available(manifest: &ReleaseManifest) -> bool {
    is_newer(&manifest.version, CURRENT_VERSION)
}

fn agent(overall: Option<Duration>) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .user_agent(&user_agent())
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(20))
        // Redirects are followed by get_response so every hop is re-checked
        // for HTTPS (ureq would otherwise follow a downgrade to plain HTTP).
        .redirects(0);
    if let Some(t) = overall {
        b = b.timeout(t);
    }
    b.build()
}

fn describe_transport(e: ureq::Transport) -> UpdateError {
    UpdateError::Network(e.to_string())
}

/// GET with at most five redirects, validating each hop's transport and never
/// forwarding credentials. Only a final 200 response is returned.
fn get_response(agent: &ureq::Agent, url: &str, accept: &str) -> Result<ureq::Response, UpdateError> {
    let mut current = validate_transport_url(url)?.to_string();
    for _hop in 0..=5 {
        let response = match agent.get(&current).set("Accept", accept).set("Cache-Control", "no-cache").call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => return Err(UpdateError::Http(code)),
            Err(ureq::Error::Transport(t)) => return Err(describe_transport(t)),
        };
        let status = response.status();
        if !(300..400).contains(&status) {
            return Ok(response);
        }
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err(UpdateError::Http(status));
        }
        let Some(location) = response.header("Location") else { return Err(UpdateError::Http(status)) };
        let base = Url::parse(&current).map_err(|_| UpdateError::InvalidUrl(current.clone()))?;
        let next = base.join(location.trim()).map_err(|_| UpdateError::InvalidUrl(location.to_string()))?;
        // Rejects https -> http (except loopback used by local tests) and any
        // non-http scheme a hostile server might try to redirect to.
        current = validate_transport_url(next.as_str()).map_err(|_| UpdateError::InvalidUrl(next.to_string()))?.to_string();
    }
    Err(UpdateError::Http(310))
}

/// Fetch and validate the static manifest. `Ok(None)` means the feed is valid
/// but this build is already current (or newer than the feed).
pub fn check_for_update(url: &str) -> Result<Option<ReleaseManifest>, UpdateError> {
    validate_transport_url(url)?;
    let agent = agent(Some(Duration::from_secs(10)));
    let response = get_response(&agent, url.trim(), "application/json")?;
    if response.status() != 200 {
        return Err(UpdateError::Http(response.status()));
    }
    if let Some(len) = response.header("Content-Length").and_then(|v| v.trim().parse::<u64>().ok()) {
        if len > MAX_MANIFEST_BYTES {
            return Err(UpdateError::ManifestTooLarge);
        }
    }
    let mut buf = Vec::new();
    response
        .into_reader()
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    if buf.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(UpdateError::ManifestTooLarge);
    }
    let text = String::from_utf8(buf).map_err(|_| UpdateError::InvalidManifest("the manifest is not UTF-8".into()))?;
    let manifest = parse_manifest(&text)?;
    if update_available(&manifest) {
        Ok(Some(manifest))
    } else {
        Ok(None)
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn hash_file(path: &Path) -> Result<String, UpdateError> {
    let mut f = File::open(path).map_err(|e| UpdateError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| UpdateError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Per-user staging area. Falls back to the system temp folder only when
/// LOCALAPPDATA is unavailable.
pub fn updates_root() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join("anque-video-converter").join("updates"),
        _ => std::env::temp_dir().join("anque-video-converter-updates"),
    }
}

fn staging_path(version: &Version, root: &Path) -> PathBuf {
    root.join(version.to_string()).join(installer_file_name(version))
}

fn remove_quiet(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Download to `<dest>.part`, hashing while streaming. The final staging name
/// only appears after byte count, SHA-256 and the `MZ` header all agree.
fn download_verified(asset: &UpdateAsset, dest: &Path, mut progress: impl FnMut(u64, u64)) -> Result<(), UpdateError> {
    validate_transport_url(&asset.url).map_err(|_| UpdateError::InvalidUrl(asset.url.clone()))?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| UpdateError::Io(e.to_string()))?;
    }
    let part = with_suffix(dest, ".part");
    remove_quiet(&part);
    let agent = agent(None);
    let response = get_response(&agent, &asset.url, "application/octet-stream")?;
    if response.status() != 200 {
        return Err(UpdateError::Http(response.status()));
    }
    if let Some(len) = response.header("Content-Length").and_then(|v| v.trim().parse::<u64>().ok()) {
        if len != asset.size {
            return Err(UpdateError::SizeMismatch { expected: asset.size, actual: len });
        }
    }
    let mut reader = response.into_reader();
    let mut file = File::create(&part).map_err(|e| UpdateError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut magic = [0u8; 2];
    let mut magic_len = 0usize;
    let mut buf = [0u8; 64 * 1024];
    progress(0, asset.size);
    let result: Result<(), UpdateError> = (|| {
        loop {
            let n = reader.read(&mut buf).map_err(|e| UpdateError::Network(e.to_string()))?;
            if n == 0 {
                break;
            }
            received += n as u64;
            if received > asset.size || received > MAX_DOWNLOAD_BYTES {
                return Err(UpdateError::SizeMismatch { expected: asset.size, actual: received });
            }
            if magic_len < 2 {
                let take = (2 - magic_len).min(n);
                magic[magic_len..magic_len + take].copy_from_slice(&buf[..take]);
                magic_len += take;
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(|e| UpdateError::Io(e.to_string()))?;
            progress(received, asset.size);
        }
        file.flush().map_err(|e| UpdateError::Io(e.to_string()))?;
        file.sync_all().map_err(|e| UpdateError::Io(e.to_string()))?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = result {
        remove_quiet(&part);
        return Err(err);
    }
    if received != asset.size {
        remove_quiet(&part);
        return Err(UpdateError::SizeMismatch { expected: asset.size, actual: received });
    }
    let actual = hasher.finalize();
    let mut actual_hex = String::with_capacity(64);
    for b in actual {
        use std::fmt::Write as _;
        let _ = write!(&mut actual_hex, "{b:02x}");
    }
    if actual_hex != asset.sha256 {
        remove_quiet(&part);
        return Err(UpdateError::ChecksumMismatch { expected: asset.sha256.clone(), actual: actual_hex });
    }
    if magic_len < 2 || &magic != b"MZ" {
        remove_quiet(&part);
        return Err(UpdateError::InvalidBinary);
    }
    remove_quiet(dest);
    fs::rename(&part, dest).map_err(|e| {
        remove_quiet(&part);
        UpdateError::Install(e.to_string())
    })?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStage {
    Check,
    Download,
    Install,
}

#[derive(Debug)]
pub enum UpdaterEvent {
    /// A background feed refresh finished. `Ok(None)` means up to date.
    Checked(Result<Option<ReleaseManifest>, UpdateError>),
    Progress { received: u64, total: u64 },
    Installing { version: Version },
    Installed { version: Version, report_path: PathBuf },
    Failed { stage: UpdateStage, version: Option<Version>, error: UpdateError },
}

/// Startup / manual feed check on a worker thread; never blocks painting.
pub fn spawn_check(url: String) -> Receiver<UpdaterEvent> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let res = check_for_update(&url);
        let _ = tx.send(UpdaterEvent::Checked(res));
    });
    rx
}

/// Download the installer, verify it, hand off to it and exit. Progress
/// messages are best-effort; the UI keeps polling independently.
pub fn spawn_install(manifest: ReleaseManifest, from_version: String) -> Receiver<UpdaterEvent> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let version = manifest.version.clone();
        let dest = staging_path(&version, &updates_root());
        let dl_tx = tx.clone();
        let downloaded = download_verified(&manifest.asset, &dest, |received, total| {
            let _ = dl_tx.send(UpdaterEvent::Progress { received, total });
        });
        if let Err(error) = downloaded {
            let _ = tx.send(UpdaterEvent::Failed { stage: UpdateStage::Download, version: Some(version), error });
            return;
        }
        let _ = tx.send(UpdaterEvent::Installing { version: version.clone() });
        let report = report_path(&version);
        match launch_installer(&dest, &manifest, &from_version, std::process::id(), &report, |exe, args| {
            Command::new(exe)
                .args(args)
                .current_dir(exe.parent().unwrap_or_else(|| Path::new(".")))
                .spawn()
                .map(|_| ())
                .map_err(|e| UpdateError::Install(format!("cannot start the verified installer: {e}")))
        }) {
            Ok(()) => {
                // The installer owns the staged file now and may still be
                // mapped by it; the next launch removes the staging folder.
                let _ = tx.send(UpdaterEvent::Installed { version, report_path: report });
            }
            Err(error) => {
                // Nothing ran (hash/size refused or spawn failed): the staged
                // bytes are not needed, and a retry downloads them afresh.
                remove_quiet(&dest);
                if let Some(dir) = dest.parent() {
                    let _ = fs::remove_dir(dir);
                }
                let _ = tx.send(UpdaterEvent::Failed { stage: UpdateStage::Install, version: Some(version), error });
            }
        }
    });
    rx
}

fn iso_like_timestamp() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn report_path(version: &Version) -> PathBuf {
    updates_root().join(format!("installed-{version}.json"))
}

fn write_report(path: &Path, from: &str, manifest: &ReleaseManifest) -> Result<(), UpdateError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| UpdateError::Install(e.to_string()))?;
    }
    let value = json!({
        "schema": 1,
        "status": "success",
        "from": from,
        "to": manifest.version.to_string(),
        "installed_at_unix": iso_like_timestamp(),
        "notes": { "zh": manifest.notes.zh, "ja": manifest.notes.ja, "en": manifest.notes.en }
    });
    let text = serde_json::to_string_pretty(&value).map_err(|e| UpdateError::Install(e.to_string()))?;
    fs::write(path, text).map_err(|e| UpdateError::Install(e.to_string()))
}

/// Private switches understood by `installer/anque-video-converter.iss`.
/// `/WAITPID` lets Setup wait for this process to leave before replacing files;
/// `/RELAUNCH=1` starts the newly installed version after a silent upgrade.
fn installer_arguments(launcher_pid: u32) -> Vec<String> {
    vec![
        "/SILENT".to_string(),
        "/NORESTART".to_string(),
        format!("/WAITPID={launcher_pid}"),
        "/RELAUNCH=1".to_string(),
    ]
}

/// Re-hash the staged installer, write the one-time result report, then start
/// the installer. The app itself is never renamed, replaced or modified: only
/// bytes that still match the manifest's size and SHA-256 are ever executed.
fn launch_installer<F>(staged: &Path, manifest: &ReleaseManifest, from_version: &str, launcher_pid: u32, report: &Path, spawn: F) -> Result<(), UpdateError>
where
    F: FnOnce(&Path, &[String]) -> Result<(), UpdateError>,
{
    let length = fs::metadata(staged).map_err(|e| UpdateError::Io(e.to_string()))?.len();
    if length != manifest.asset.size {
        return Err(UpdateError::SizeMismatch { expected: manifest.asset.size, actual: length });
    }
    let actual_hash = hash_file(staged)?;
    if actual_hash != manifest.asset.sha256 {
        return Err(UpdateError::ChecksumMismatch { expected: manifest.asset.sha256.clone(), actual: actual_hash });
    }
    write_report(report, from_version, manifest)?;
    let args = installer_arguments(launcher_pid);
    if let Err(err) = spawn(staged, &args) {
        // The installer never started, so no relaunched process can consume
        // the report; the current version keeps running untouched.
        remove_quiet(report);
        return Err(err);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateReport {
    pub from: String,
    pub to: String,
    pub installed_at_unix: u64,
    pub notes: LocalizedNotes,
}

/// Read the hand-off written by the previous version. The report is removed
/// once accepted so the success dialog appears exactly once.
pub fn take_update_report(path: &Path) -> Option<UpdateReport> {
    take_update_report_in(path, &updates_root())
}

fn take_update_report_in(path: &Path, allowed_root: &Path) -> Option<UpdateReport> {
    // Only accept the hand-off file inside our own per-user updates folder;
    // a stray `--update-result` pointing elsewhere must never delete a file.
    let report_file = fs::canonicalize(path).ok()?;
    let root = fs::canonicalize(allowed_root).ok()?;
    if !report_file.starts_with(&root) {
        return None;
    }
    let text = fs::read_to_string(&report_file).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let obj = value.as_object()?;
    if obj.get("schema").and_then(Value::as_u64) != Some(1) || obj.get("status").and_then(Value::as_str) != Some("success") {
        return None;
    }
    let from = obj.get("from")?.as_str()?.to_string();
    let to = obj.get("to")?.as_str()?.to_string();
    let installed_at_unix = obj.get("installed_at_unix").and_then(Value::as_u64).unwrap_or(0);
    let notes = LocalizedNotes::from_value(obj.get("notes")?).ok()?;
    let _ = fs::remove_file(&report_file);
    Some(UpdateReport { from, to, installed_at_unix, notes })
}

/// One cleanup pass over `updates_root()/.\<version\>/`. Only the validated
/// installer name, its `.part` and the now-empty version folder are removed;
/// report JSON files and anything unrecognised stay. Returns how many folders
/// could not be removed yet (for example because the installer that launched
/// this process is still mapped).
fn cleanup_staging_in(root: &Path) -> usize {
    let Ok(entries) = fs::read_dir(root) else { return 0 };
    let mut remaining = 0usize;
    for entry in entries.flatten() {
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let Ok(version) = entry.file_name().to_string_lossy().parse::<Version>() else { continue };
        let dir = entry.path();
        let installer = dir.join(installer_file_name(&version));
        let part = with_suffix(&installer, ".part");
        if part.exists() && fs::remove_file(&part).is_err() {
            remaining += 1;
            continue;
        }
        if installer.exists() && fs::remove_file(&installer).is_err() {
            remaining += 1;
            continue;
        }
        if fs::remove_dir(&dir).is_err() {
            remaining += 1;
        }
    }
    remaining
}

/// Remove verified installers staged by earlier upgrades. A just-finished
/// installer can stay mapped for a moment after relaunching the app, so retry
/// briefly off-thread and otherwise leave the leftovers for the next launch.
pub fn cleanup_stale_staging() {
    let root = updates_root();
    thread::spawn(move || {
        for attempt in 0..20 {
            if cleanup_staging_in(&root) == 0 {
                return;
            }
            if attempt < 19 {
                thread::sleep(Duration::from_millis(250));
            }
        }
    });
}

/// Remove `.old-<pid>` images left beside the app by updater versions that
/// still replaced the running exe. The previous process may need a moment to
/// finish unloading, so retry briefly off-thread. Current updates never create
/// these files.
pub fn cleanup_old_binaries() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(parent) = exe.parent().map(Path::to_path_buf) else { return };
    let Some(name) = exe.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
    let prefix = format!("{name}.old-");
    thread::spawn(move || {
        for attempt in 0..20 {
            let Ok(entries) = fs::read_dir(&parent) else { return };
            let mut remaining = 0usize;
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(pid) = name.strip_prefix(&prefix) {
                    let ours = !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && entry.file_type().map(|t| t.is_file()).unwrap_or(false);
                    if ours && fs::remove_file(entry.path()).is_err() {
                        remaining += 1;
                    }
                }
            }
            if remaining == 0 {
                return;
            }
            if attempt < 19 {
                thread::sleep(Duration::from_millis(250));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "schema": 1,
            "version": "1.1.0",
            "channel": "stable",
            "published_at": "2026-12-20T10:00:00Z",
            "notes": { "zh": "中文说明", "ja": "日本語", "en": "English notes" },
            "downloads": { "windows-x86_64": {
                "name": "AnqueVideoConverter-v1.1.0-win-x64.exe",
                "url": "https://example.test/v1.1.0/AnqueVideoConverter-v1.1.0-win-x64.exe",
                "sha256": "ab".repeat(32),
                "size": 1234
            } }
        })
    }

    const SAMPLE_NAME: &str = "AnqueVideoConverter-v1.1.0-win-x64.exe";
    const SAMPLE_URL: &str = "https://example.test/v1.1.0/AnqueVideoConverter-v1.1.0-win-x64.exe";

    #[test]
    fn parses_schema_v1_and_localizes_notes() {
        let m = parse_manifest(&sample().to_string()).unwrap();
        assert_eq!(m.version, Version::new(1, 1, 0));
        assert_eq!(m.notes.for_lang(Lang::Zh), "中文说明");
        assert_eq!(m.notes.for_lang(Lang::Ja), "日本語");
        assert_eq!(m.notes.for_lang(Lang::En), "English notes");
        assert_eq!(m.asset.name, SAMPLE_NAME);
        assert_eq!(m.asset.url, SAMPLE_URL);
        assert_eq!(m.asset.size, 1234);
        assert_eq!(m.asset.sha256, "ab".repeat(32));
    }

    #[test]
    fn installer_names_derive_only_from_the_release_version() {
        assert_eq!(installer_file_name(&Version::new(1, 1, 2)), "AnqueVideoConverter-v1.1.2-win-x64.exe");
        assert_eq!(installer_file_name(&Version::new(2, 0, 10)), "AnqueVideoConverter-v2.0.10-win-x64.exe");
        // The manifest version stays plain x.y.z; only the asset name gets the v.
        let mut v = sample();
        v["version"] = json!("1.1.2");
        v["downloads"]["windows-x86_64"]["name"] = json!("AnqueVideoConverter-v1.1.2-win-x64.exe");
        v["downloads"]["windows-x86_64"]["url"] = json!("https://github.com/tiny-andr/anque-video-converter/releases/download/v1.1.2/AnqueVideoConverter-v1.1.2-win-x64.exe");
        let m = parse_manifest(&v.to_string()).expect("release installer manifest");
        assert_eq!(m.version.to_string(), "1.1.2");
        assert_eq!(m.asset.name, "AnqueVideoConverter-v1.1.2-win-x64.exe");
    }

    #[test]
    fn notes_fall_back_to_a_language_that_is_present() {
        let mut v = sample();
        v["notes"] = json!({"en": "Only English"});
        let m = parse_manifest(&v.to_string()).unwrap();
        assert_eq!(m.notes.for_lang(Lang::Zh), "Only English");
        assert_eq!(m.notes.for_lang(Lang::Ja), "Only English");
    }

    #[test]
    fn semver_precedence_and_update_decision() {
        assert!(is_newer(&Version::parse("2.0.1").unwrap(), "2.0.0"));
        assert!(is_newer(&Version::parse("2.1.0").unwrap(), "2.0.0"));
        assert!(is_newer(&Version::parse("3.0.0").unwrap(), "2.99.99"));
        assert!(!is_newer(&Version::parse("2.0.0").unwrap(), "2.0.0"));
        assert!(!is_newer(&Version::parse("1.9.9").unwrap(), "2.0.0"));
        assert!(!is_newer(&Version::parse("2.1.0-rc.1").unwrap(), "2.1.0"));
        assert!(is_newer(&Version::parse("2.1.0-rc.2").unwrap(), "2.1.0-rc.1"));
        assert!(!is_newer(&Version::parse("2.1.0+build.5").unwrap(), "2.1.0"));
        assert!(!is_newer(&Version::parse("junk").unwrap_or(Version::new(9, 0, 0)), "not-semver"));
    }

    #[test]
    fn rejects_malformed_or_unsafe_manifests() {
        let parse = |v: &Value| parse_manifest(&v.to_string());
        let mut v = sample(); v["schema"] = json!(2); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        let mut v = sample(); v["version"] = json!("latest"); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        let mut v = sample(); v["downloads"]["windows-x86_64"]["url"] = json!("http://evil.example/v1.1.0/AnqueVideoConverter-v1.1.0-win-x64.exe"); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        let mut v = sample(); v["downloads"]["windows-x86_64"]["url"] = json!("file:///C:/AnqueVideoConverter-v1.1.0-win-x64.exe"); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        let mut v = sample(); v["downloads"]["windows-x86_64"]["sha256"] = json!("abc"); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        let mut v = sample(); v["downloads"]["windows-x86_64"]["size"] = json!(0); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        let mut v = sample(); v["notes"] = json!({}); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        let mut v = sample(); v["channel"] = json!("beta"); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        let mut v = sample(); v.as_object_mut().unwrap().remove("downloads"); assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))));
        assert!(matches!(parse_manifest("{not json"), Err(UpdateError::InvalidManifest(_))));
    }

    #[test]
    fn rejects_asset_names_or_urls_that_break_the_installer_naming_rule() {
        let parse = |v: &Value| parse_manifest(&v.to_string());
        // Missing, legacy `-Setup-` names, a missing `v`, missing platform/arch,
        // wrong platform spelling and a version that disagrees with the release
        // are all refused instead of being downloaded and executed.
        let mut v = sample();
        v["downloads"]["windows-x86_64"].as_object_mut().unwrap().remove("name");
        assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))), "name is required");
        for bad_name in [
            "AnqueVideoConverter-Setup-1.1.0.exe",
            "AnqueVideoConverter-1.1.0-win-x64.exe",
            "AnqueVideoConverter-v1.1.0.exe",
            "AnqueVideoConverter-v1.1.0-win64.exe",
            "AnqueVideoConverter-v1.1.0-windows-x64.exe",
            "AnqueVideoConverter-v1.1.0-win-x86_64.exe",
            "AnqueVideoConverter-v1.1.1-win-x64.exe",
            "AnqueVideoConverter-v1.1.0-win-x64.EXE",
            "AnqueVideoConverter-v1.1.0-win-x64.exe.part",
            "../AnqueVideoConverter-v1.1.0-win-x64.exe",
            "sub/AnqueVideoConverter-v1.1.0-win-x64.exe",
            "AnqueVideoConverter-v1.1.0-win-x64 (1).exe",
            "anquevideoconverter-v1.1.0-win-x64.exe",
            " AnqueVideoConverter-v1.1.0-win-x64.exe",
            "AnqueVideoConverter-v1.1.0-win-x64.exe ",
            "AnqueVideoConverter-v1.1.0-win-x64",
        ] {
            let mut v = sample();
            v["downloads"]["windows-x86_64"]["name"] = json!(bad_name);
            v["downloads"]["windows-x86_64"]["url"] = json!(format!("https://example.test/v1.1.0/{bad_name}"));
            assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))), "asset name must be rejected: {bad_name}");
        }
        // A valid bare name is not enough: the URL has to point at that name.
        for bad_url in [
            "https://example.test/v1.1.0/app.exe".to_string(),
            "https://example.test/v1.1.0/AnqueVideoConverter-Setup-1.1.0.exe".to_string(),
            "https://example.test/v1.1.0/anquevideoconverter-v1.1.0-win-x64.exe".to_string(),
            "https://example.test/v1.1.0/AnqueVideoConverter-v1.1.0-win-x64.exe.part".to_string(),
            "https://example.test/v1.1.0/AnqueVideoConverter-v1.1.0-win-x64.exe/extra".to_string(),
        ] {
            let mut v = sample();
            v["downloads"]["windows-x86_64"]["url"] = json!(bad_url);
            assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))), "asset URL must end in the validated name: {bad_url}");
        }
        let mut v = sample();
        v["downloads"]["windows-x86_64"]["name"] = json!(42);
        assert!(matches!(parse(&v), Err(UpdateError::InvalidManifest(_))), "name must be a string");
    }

    #[test]
    fn transport_requires_https_except_loopback() {
        assert!(validate_transport_url("https://updates.example.com/update.json").is_ok());
        assert!(validate_transport_url("http://127.0.0.1:8765/update.json").is_ok());
        assert!(validate_transport_url("http://localhost:8765/update.json").is_ok());
        assert!(validate_transport_url("http://updates.example.com/update.json").is_err());
        assert!(validate_transport_url("https://user:secret@updates.example.com/update.json").is_err());
        assert!(validate_transport_url("not a url").is_err());
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(valid_sha256(&"ab".repeat(32)));
    }

    // ---------------------------------------------------------------- test fixtures

    use std::net::{SocketAddr, TcpListener};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    struct Raw {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
    }

    impl Raw {
        fn ok(body: impl Into<Vec<u8>>) -> Self {
            Raw { status: 200, headers: Vec::new(), body: body.into() }
        }
        fn status(status: u16) -> Self {
            Raw { status, headers: Vec::new(), body: Vec::new() }
        }
        fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
            self.headers.push((name, value.into()));
            self
        }
    }

    /// Minimal single-purpose static file server on 127.0.0.1, used only to
    /// exercise the real socket/HTTP client without external network access.
    struct TestServer {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        join: Option<thread::JoinHandle<()>>,
    }

    impl TestServer {
        fn new<F>(mut handler: F) -> Self
        where
            F: FnMut(&str) -> Raw + Send + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = stop.clone();
            let join = thread::spawn(move || {
                while !stop_thread.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            // The wake-up connection from Drop only checks the flag.
                            if stop_thread.load(Ordering::SeqCst) {
                                break;
                            }
                            // A non-blocking listener can hand out a socket with
                            // the same mode on Windows; force blocking I/O for
                            // the short request/response exchange on this worker.
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0u8; 4096];
                            let mut len = 0usize;
                            while len < buf.len() {
                                match stream.read(&mut buf[len..]) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => {
                                        len += n;
                                        if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                                            break;
                                        }
                                    }
                                }
                            }
                            let text = String::from_utf8_lossy(&buf[..len]);
                            let path = text.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/").to_string();
                            let raw = handler(&path);
                            let reason = match raw.status {
                                200 => "OK",
                                302 => "Found",
                                404 => "Not Found",
                                _ => "Status",
                            };
                            let mut head = format!("HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n", raw.status, reason, raw.body.len());
                            for (k, v) in &raw.headers {
                                head.push_str(&format!("{k}: {v}\r\n"));
                            }
                            head.push_str("\r\n");
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(&raw.body);
                            let _ = stream.flush();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(1)),
                        Err(_) => break,
                    }
                }
            });
            TestServer { addr, stop, join: Some(join) }
        }

        fn base(&self) -> String {
            format!("http://{}", self.addr)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(self.addr);
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    static NEXT_TMP: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = NEXT_TMP.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!("anque-updater-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            TempDir { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn future_manifest_json(version: &str, asset_url: &str) -> String {
        let mut v = sample();
        v["version"] = json!(version);
        v["downloads"]["windows-x86_64"]["name"] = json!(installer_file_name(&Version::parse(version).unwrap()));
        v["downloads"]["windows-x86_64"]["url"] = json!(asset_url);
        v.to_string()
    }

    fn manifest_for(version: &str, bytes: &[u8]) -> ReleaseManifest {
        let parsed = Version::parse(version).unwrap();
        let name = installer_file_name(&parsed);
        let mut v = sample();
        v["version"] = json!(version);
        v["downloads"]["windows-x86_64"] = json!({
            "name": name,
            "url": format!("https://example.test/v{parsed}/{name}"),
            "sha256": sha256_hex(bytes),
            "size": bytes.len(),
        });
        parse_manifest(&v.to_string()).unwrap()
    }

    fn test_asset(url: String, sha256: String, size: u64) -> UpdateAsset {
        UpdateAsset { name: "AnqueVideoConverter-v99.4.0-win-x64.exe".to_string(), url, sha256, size }
    }

    // ---------------------------------------------------------------- feed over HTTP

    #[test]
    fn checks_static_manifest_over_http_and_follows_safe_redirect() {
        // The manifest points at a different host; checking only fetches JSON.
        let future = future_manifest_json("99.4.0", "https://cdn.example.test/v99/AnqueVideoConverter-v99.4.0-win-x64.exe");
        let server = TestServer::new(move |path| match path {
            "/update.json" => Raw::ok(future.clone()),
            "/latest" => Raw::status(302).header("Location", "/update.json"),
            _ => Raw::status(404),
        });
        let base = server.base();
        let m = check_for_update(&format!("{base}/update.json")).expect("check").expect("newer release");
        assert_eq!(m.version, Version::new(99, 4, 0));
        assert_eq!(m.notes.for_lang(Lang::Zh), "中文说明");
        assert_eq!(m.asset.name, "AnqueVideoConverter-v99.4.0-win-x64.exe");
        assert_eq!(m.asset.sha256, "ab".repeat(32));
        let via_redirect = check_for_update(&format!("{base}/latest")).expect("redirected check").expect("newer release");
        assert_eq!(via_redirect, m);
        assert!(matches!(check_for_update(&format!("{base}/missing")), Err(UpdateError::Http(404))));
    }

    #[test]
    fn feed_never_offers_same_or_prerelease_as_an_update() {
        let same = future_manifest_json(CURRENT_VERSION, &format!("https://cdn.example.test/v{CURRENT_VERSION}/{}", installer_file_name(&Version::parse(CURRENT_VERSION).unwrap())));
        let older = future_manifest_json("0.0.1", "https://cdn.example.test/v0.0.1/AnqueVideoConverter-v0.0.1-win-x64.exe");
        let server = TestServer::new(move |path| match path {
            "/same.json" => Raw::ok(same.clone()),
            "/older.json" => Raw::ok(older.clone()),
            _ => Raw::status(404),
        });
        let base = server.base();
        assert_eq!(check_for_update(&format!("{base}/same.json")).unwrap(), None);
        assert_eq!(check_for_update(&format!("{base}/older.json")).unwrap(), None);
        // A pre-release of the installed version has lower precedence.
        assert!(!is_newer(&Version::parse(&format!("{CURRENT_VERSION}-rc.1")).unwrap(), CURRENT_VERSION));
    }

    #[test]
    fn manifest_fetch_refuses_downgrade_redirect_and_oversize_body() {
        let server = TestServer::new(|path| match path {
            "/downgrade" => Raw::status(302).header("Location", "http://updates.example.test/update.json"),
            "/loop" => Raw::status(302).header("Location", "/loop"),
            "/huge" => Raw::ok(vec![b' '; MAX_MANIFEST_BYTES as usize + 1]),
            "/garbage" => Raw::ok("{not json"),
            _ => Raw::status(500),
        });
        let base = server.base();
        assert!(matches!(check_for_update(&format!("{base}/downgrade")), Err(UpdateError::InvalidUrl(_))));
        assert!(matches!(check_for_update(&format!("{base}/loop")), Err(UpdateError::Http(310))));
        assert!(matches!(check_for_update(&format!("{base}/huge")), Err(UpdateError::ManifestTooLarge)));
        assert!(matches!(check_for_update(&format!("{base}/garbage")), Err(UpdateError::InvalidManifest(_))));
        assert!(matches!(check_for_update(&format!("{base}/boom")), Err(UpdateError::Http(500))));
        assert!(matches!(check_for_update("http://updates.example.test/update.json"), Err(UpdateError::InvalidUrl(_))));
    }

    // ---------------------------------------------------------------- verified download

    #[test]
    fn streaming_download_reports_progress_and_stages_only_verified_bytes() {
        let mut payload = vec![b'M', b'Z'];
        payload.extend((0..300_000u32).map(|i| (i % 251) as u8));
        let served = payload.clone();
        let server = TestServer::new(move |path| if path == "/app.exe" { Raw::ok(served.clone()) } else { Raw::status(404) });
        let dir = TempDir::new("download-ok");
        let dest = staging_path(&Version::new(99, 4, 0), &dir.path);
        assert_eq!(dest.file_name().unwrap(), "AnqueVideoConverter-v99.4.0-win-x64.exe");
        let asset = test_asset(format!("{}/app.exe", server.base()), sha256_hex(&payload), payload.len() as u64);
        let mut calls: Vec<(u64, u64)> = Vec::new();
        download_verified(&asset, &dest, |received, total| calls.push((received, total))).expect("download");
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(!with_suffix(&dest, ".part").exists());
        assert_eq!(calls.first(), Some(&(0, payload.len() as u64)));
        assert_eq!(calls.last(), Some(&(payload.len() as u64, payload.len() as u64)));
        assert!(calls.windows(2).all(|w| w[1].0 >= w[0].0 && w[0].0 <= payload.len() as u64));
        assert!(calls.iter().all(|(_, total)| *total == payload.len() as u64));
        assert!(calls.len() >= 2, "progress callback must fire during and after transfer");

        // A fresh verified download replaces a previous staging file atomically.
        let replacement = b"MZ replacement payload".to_vec();
        let served = replacement.clone();
        let server2 = TestServer::new(move |_| Raw::ok(served.clone()));
        let asset2 = test_asset(format!("{}/next.exe", server2.base()), sha256_hex(&replacement), replacement.len() as u64);
        download_verified(&asset2, &dest, |_, _| {}).expect("replace staged file");
        assert_eq!(fs::read(&dest).unwrap(), replacement);
    }

    #[test]
    fn download_rejects_bad_hash_size_binary_and_http_status_without_staging() {
        let payload = b"MZ genuine update payload with enough bytes".to_vec();
        let checksum_server = TestServer::new({
            let mut wrong = payload.clone();
            *wrong.last_mut().unwrap() ^= 0x5A;
            move |_| Raw::ok(wrong.clone())
        });
        let dir = TempDir::new("download-bad");
        let dest = dir.path.join("stage").join("app.exe");
        let good_sha = sha256_hex(&payload);
        let good_size = payload.len() as u64;
        let good_asset = move |url: String| test_asset(url, good_sha.clone(), good_size);

        let err = download_verified(&good_asset(format!("{}/app.exe", checksum_server.base())), &dest, |_, _| {}).unwrap_err();
        match err {
            UpdateError::ChecksumMismatch { expected, actual } => {
                assert_eq!(expected, sha256_hex(&payload));
                assert_eq!(actual.len(), 64);
                assert_ne!(actual, expected);
            }
            other => panic!("expected checksum mismatch, got {other}"),
        }
        assert!(!dest.exists());
        assert!(!with_suffix(&dest, ".part").exists());

        let not_exe_server = TestServer::new(|_| Raw::ok(b"NZ definitely not a windows executable".to_vec()));
        let not_exe = b"NZ definitely not a windows executable";
        let asset = test_asset(format!("{}/app.exe", not_exe_server.base()), sha256_hex(not_exe), not_exe.len() as u64);
        assert!(matches!(download_verified(&asset, &dest, |_, _| {}), Err(UpdateError::InvalidBinary)));
        assert!(!dest.exists());
        assert!(!with_suffix(&dest, ".part").exists());

        // Content-Length disagrees with the size promised by the manifest:
        // rejected before writing a single byte to disk.
        let size_server = TestServer::new(move |_| Raw::ok(payload.clone()));
        let mut wrong_size = good_asset(format!("{}/app.exe", size_server.base()));
        wrong_size.size -= 1;
        assert!(matches!(download_verified(&wrong_size, &dest, |_, _| {}), Err(UpdateError::SizeMismatch { .. })));
        assert!(!dest.exists());
        assert!(!with_suffix(&dest, ".part").exists());

        let status_server = TestServer::new(|_| Raw::status(404));
        assert!(matches!(download_verified(&good_asset(format!("{}/gone.exe", status_server.base())), &dest, |_, _| {}), Err(UpdateError::Http(404))));
        assert!(!dest.exists());
    }

    #[test]
    fn download_follows_https_style_redirect_but_refuses_insecure_hop() {
        let payload = b"MZ redirected payload".to_vec();
        let served = payload.clone();
        let server = TestServer::new(move |path| match path {
            "/download" => Raw::status(302).header("Location", "/files/app.exe"),
            "/files/app.exe" => Raw::ok(served.clone()),
            "/insecure" => Raw::status(302).header("Location", "http://mirror.example.test/app.exe"),
            _ => Raw::status(404),
        });
        let dir = TempDir::new("download-redirect");
        let dest = dir.path.join("app.exe");
        let base = server.base();
        let mut asset = test_asset(format!("{base}/download"), sha256_hex(&payload), payload.len() as u64);
        download_verified(&asset, &dest, |_, _| {}).expect("safe redirect");
        assert_eq!(fs::read(&dest).unwrap(), payload);
        asset.url = format!("{base}/insecure");
        assert!(matches!(download_verified(&asset, &dest, |_, _| {}), Err(UpdateError::InvalidUrl(_))));
    }

    #[test]
    fn cleanup_removes_only_stale_verified_staging_and_keeps_reports() {
        let dir = TempDir::new("staging-cleanup");
        let root = dir.path.join("updates");
        let version = Version::new(9, 8, 7);
        let staged = staging_path(&version, &root);
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(&staged, b"MZ stale installer").unwrap();
        fs::write(with_suffix(&staged, ".part"), b"partial").unwrap();
        let report = root.join("installed-9.8.7.json");
        fs::write(&report, b"{}").unwrap();
        let notes = root.join("notes").join("keep.txt");
        fs::create_dir_all(notes.parent().unwrap()).unwrap();
        fs::write(&notes, b"not ours").unwrap();
        assert_eq!(cleanup_staging_in(&root), 0);
        assert!(!staged.exists());
        assert!(!with_suffix(&staged, ".part").exists());
        assert!(!staged.parent().unwrap().exists(), "empty version folder is removed");
        assert!(report.exists(), "hand-off reports are not staging leftovers");
        assert!(notes.exists(), "unrecognised folders are never touched");
    }

    // ---------------------------------------------------------------- installer handoff / report

    #[test]
    fn updater_hands_off_to_the_rehashed_installer_with_private_switches() {
        let dir = TempDir::new("installer-handoff");
        let bytes = b"MZ verified installer payload".to_vec();
        let manifest = manifest_for("9.4.0", &bytes);
        let staged = staging_path(&manifest.version, &dir.path);
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(&staged, &bytes).unwrap();
        // The installed main exe belongs to Setup from here on; the updater
        // itself must never rename, replace or modify it.
        let installed = dir.path.join("app").join("anque_video_converter.exe");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        let original = b"MZ installed previous version".to_vec();
        fs::write(&installed, &original).unwrap();
        let report_dir = dir.path.join("updates");
        fs::create_dir_all(&report_dir).unwrap();
        let report = report_dir.join("installed-9.4.0.json");
        let pid = std::process::id();
        let mut launched = false;
        launch_installer(&staged, &manifest, "1.0.2", pid, &report, |exe, args| {
            launched = true;
            assert_eq!(exe, staged.as_path());
            assert_eq!(args, ["/SILENT".to_string(), "/NORESTART".to_string(), format!("/WAITPID={pid}"), "/RELAUNCH=1".to_string()]);
            // The report the relaunched app will read is already on disk, and
            // Setup is pointed at the re-hashed staging file.
            assert!(report.exists());
            assert_eq!(fs::read(exe).unwrap(), bytes);
            Ok(())
        })
        .expect("handoff");
        assert!(launched);
        assert_eq!(fs::read(&installed).unwrap(), original, "updater must not replace the running app exe");
        assert_eq!(fs::read(&staged).unwrap(), bytes, "the installer owns its staged file after handoff");

        let parsed = take_update_report_in(&report, &report_dir).expect("valid report inside updates folder");
        assert_eq!(parsed.from, "1.0.2");
        assert_eq!(parsed.to, "9.4.0");
        assert_eq!(parsed.notes.for_lang(Lang::En), "English notes");
        assert_eq!(parsed.notes.for_lang(Lang::Zh), "中文说明");
        assert_eq!(parsed.notes.for_lang(Lang::Ja), "日本語");
        assert!(parsed.installed_at_unix > 0);
        // Shown exactly once: reading consumes the hand-off file.
        assert!(!report.exists());
        assert!(take_update_report_in(&report, &report_dir).is_none());
    }

    #[test]
    fn installer_launch_failure_removes_the_report_and_keeps_the_current_version() {
        let dir = TempDir::new("installer-spawn-fail");
        let bytes = b"MZ installer that cannot be spawned".to_vec();
        let manifest = manifest_for("9.5.0", &bytes);
        let staged = staging_path(&manifest.version, &dir.path);
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(&staged, &bytes).unwrap();
        let report = dir.path.join("updates").join("installed-9.5.0.json");
        let err = launch_installer(&staged, &manifest, "1.0.2", std::process::id(), &report, |_, _| Err(UpdateError::Install("simulated launch failure".into()))).unwrap_err();
        assert!(matches!(err, UpdateError::Install(ref m) if m.contains("simulated launch failure")), "{err}");
        assert!(!report.exists(), "a failed spawn must not leave a success report behind");
        assert!(staged.exists(), "the caller decides how to clean up the unexecuted download");
    }

    #[test]
    fn tampered_or_truncated_staged_installer_is_never_executed() {
        let dir = TempDir::new("installer-tamper");
        let bytes = b"MZ installer bytes verified at download time".to_vec();
        let manifest = manifest_for("9.6.0", &bytes);
        let staged = staging_path(&manifest.version, &dir.path);
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(&staged, &bytes).unwrap();
        let report = dir.path.join("updates").join("installed-9.6.0.json");
        fn never(_: &Path, _: &[String]) -> Result<(), UpdateError> {
            panic!("must not launch an unverified installer")
        }

        // The manifest hash disagrees with the staged bytes.
        let mut bad_hash = manifest.clone();
        bad_hash.asset.sha256 = "0".repeat(64);
        let err = launch_installer(&staged, &bad_hash, "1.0.2", std::process::id(), &report, never).unwrap_err();
        assert!(matches!(err, UpdateError::ChecksumMismatch { .. }), "{err}");
        assert!(!report.exists());

        // The staged file was altered after download (same length, new hash).
        let mut altered = bytes.clone();
        *altered.last_mut().unwrap() ^= 0x5A;
        fs::write(&staged, &altered).unwrap();
        let err = launch_installer(&staged, &manifest, "1.0.2", std::process::id(), &report, never).unwrap_err();
        assert!(matches!(err, UpdateError::ChecksumMismatch { .. }), "{err}");
        assert!(!report.exists());

        // The staged file is shorter or longer than the manifest says.
        fs::write(&staged, &bytes[..bytes.len() - 1]).unwrap();
        let err = launch_installer(&staged, &manifest, "1.0.2", std::process::id(), &report, never).unwrap_err();
        assert!(matches!(err, UpdateError::SizeMismatch { .. }), "{err}");
        assert!(!report.exists());
        fs::write(&staged, [bytes.as_slice(), b"extra"].concat()).unwrap();
        let err = launch_installer(&staged, &manifest, "1.0.2", std::process::id(), &report, never).unwrap_err();
        assert!(matches!(err, UpdateError::SizeMismatch { .. }), "{err}");
        assert!(!report.exists());
    }

    #[test]
    fn report_outside_the_updates_directory_is_ignored_and_never_deleted() {
        let dir = TempDir::new("report-path");
        let root = dir.path.join("updates");
        fs::create_dir_all(&root).unwrap();
        let outside = dir.path.join("elsewhere.json");
        let manifest = manifest_for("9.7.0", b"MZ payload");
        write_report(&outside, "1.0.2", &manifest).unwrap();
        assert!(take_update_report_in(&outside, &root).is_none());
        assert!(outside.exists(), "foreign file must not be removed");
        // A malformed report inside the folder is also refused.
        let broken = root.join("broken.json");
        fs::write(&broken, r#"{"schema":1,"status":"success"}"#).unwrap();
        assert!(take_update_report_in(&broken, &root).is_none());
    }

    #[test]
    fn update_copy_is_complete_in_all_three_languages() {
        use crate::i18n::{tr, STRINGS};
        for key in [
            "version_current", "version_tip_checking", "version_tip_uptodate", "version_tip_unavailable",
            "update_badge_available", "update_badge_downloading", "update_badge_installing", "update_badge_restarting",
            "update_tip_available", "update_tip_running", "update_wait_title", "update_wait_msg", "update_running_title",
            "update_running_msg", "update_success_title", "update_success_body", "update_notes_heading", "update_get_started",
            "update_failed_title", "update_failed_body", "update_failed_download", "update_failed_install", "update_retry", "update_close",
        ] {
            let row = STRINGS.iter().find(|(k, ..)| *k == key).unwrap_or_else(|| panic!("missing update string {key}"));
            for lang in [Lang::En, Lang::Zh, Lang::Ja] {
                assert_ne!(tr(lang, key), "?", "{key}");
            }
            assert!(row.1.contains("{version}") == row.2.contains("{version}") && row.1.contains("{version}") == row.3.contains("{version}"), "{key}");
        }
        assert_eq!(CURRENT_VERSION, "1.1.2");
    }
}
