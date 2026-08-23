//! Microsoft Edge integration.
//!
//! Edge exposes DoH configuration through both the per-profile `Preferences`
//! JSON file and policy values in the Windows registry.  The Preferences path
//! is preferred because it affects one profile and does not require elevation;
//! registry policy helpers are provided as an explicit fallback.

use std::env;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

pub const EDGE_USER_DATA_DIRECTORY: &str = "Microsoft\\Edge\\User Data";
pub const EDGE_PREFERENCES_FILE: &str = "Preferences";
pub const DOH_PREFERENCE_KEY: &str = "dns_over_https";
pub const DOH_MODE_KEY: &str = "mode";
pub const DOH_TEMPLATES_KEY: &str = "templates";
pub const DOH_SECURE_MODE: &str = "secure";
pub const EDGE_POLICY_SUBKEY: &str = "Software\\Policies\\Microsoft\\Edge";
pub const EDGE_POLICY_MODE_VALUE: &str = "DnsOverHttpsMode";
pub const EDGE_POLICY_TEMPLATES_VALUE: &str = "DnsOverHttpsTemplates";

static NEXT_TEMP_FILE_ID: AtomicU64 = AtomicU64::new(1);

/// The registry hive used by [`set_edge_doh_registry_policy_in`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistryHive {
    /// Per-user policy.  This is the default and does not normally require
    /// administrator privileges.
    CurrentUser,
    /// Machine-wide policy.  Writing this hive generally requires elevation.
    LocalMachine,
}

impl RegistryHive {
    fn root_name(self) -> &'static str {
        match self {
            Self::CurrentUser => "HKCU",
            Self::LocalMachine => "HKLM",
        }
    }
}

/// Which Edge configuration mechanism should be used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EdgeDohMethod {
    /// Update one profile's `Preferences` file.
    Preferences { profile: PathBuf },
    /// Write per-user registry policy values.
    RegistryPolicy,
    /// Write registry policy values in an explicitly selected hive.
    RegistryPolicyIn { hive: RegistryHive },
}

/// Result of applying an Edge DoH setting.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EdgeApplyResult {
    Preferences { path: PathBuf },
    RegistryPolicy { hive: RegistryHive },
}

/// Current values read from an Edge profile's DoH preference object.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EdgeDohSettings {
    pub mode: Option<String>,
    pub templates: Option<String>,
}

/// Errors returned by Edge integration helpers.
#[derive(Debug)]
pub enum EdgeError {
    Io(io::Error),
    Json(serde_json::Error),
    Invalid(String),
    UnsupportedPlatform(&'static str),
    RegistryCommand {
        args: Vec<String>,
        code: Option<i32>,
        stderr: String,
    },
    PreferencesAndRegistry {
        preferences: String,
        registry: String,
    },
}

impl EdgeError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

impl fmt::Display for EdgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "Edge integration I/O error: {error}"),
            Self::Json(error) => write!(f, "Edge Preferences JSON error: {error}"),
            Self::Invalid(message) => write!(f, "invalid Edge DoH configuration: {message}"),
            Self::UnsupportedPlatform(message) => write!(f, "{message}"),
            Self::RegistryCommand { args, code, stderr } => {
                let command = if args.is_empty() {
                    "reg.exe".to_owned()
                } else {
                    format!("reg.exe {}", args.join(" "))
                };
                if stderr.is_empty() {
                    write!(f, "{command} failed with exit code {code:?}")
                } else {
                    write!(f, "{command} failed with exit code {code:?}: {stderr}")
                }
            }
            Self::PreferencesAndRegistry {
                preferences,
                registry,
            } => write!(
                f,
                "Edge Preferences update failed ({preferences}); registry fallback failed ({registry})"
            ),
        }
    }
}

impl std::error::Error for EdgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Invalid(_)
            | Self::UnsupportedPlatform(_)
            | Self::RegistryCommand { .. }
            | Self::PreferencesAndRegistry { .. } => None,
        }
    }
}

impl From<io::Error> for EdgeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for EdgeError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// Return the standard Edge user-data directory on this operating system.
pub fn edge_user_data_dir() -> Result<PathBuf, EdgeError> {
    #[cfg(windows)]
    {
        let local_app_data = env::var_os("LOCALAPPDATA").ok_or_else(|| {
            EdgeError::invalid("LOCALAPPDATA is not set; cannot locate Edge user data")
        })?;
        Ok(PathBuf::from(local_app_data).join(EDGE_USER_DATA_DIRECTORY))
    }

    #[cfg(not(windows))]
    {
        Err(EdgeError::UnsupportedPlatform(
            "Edge user-data discovery is only supported on Windows",
        ))
    }
}

/// A discovered Edge profile and the corresponding Preferences file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EdgeProfile {
    pub name: String,
    pub path: PathBuf,
    pub preferences_path: PathBuf,
}

impl EdgeProfile {
    pub fn preferences(&self) -> &Path {
        &self.preferences_path
    }
}

/// Find profiles under the standard Edge user-data directory.
pub fn discover_edge_profiles() -> Result<Vec<EdgeProfile>, EdgeError> {
    let root = edge_user_data_dir()?;
    discover_edge_profiles_in(&root)
}

/// Find profiles under a caller-provided Edge user-data directory.
///
/// This is useful for profile selection UIs and keeps discovery testable
/// without changing the process's `LOCALAPPDATA` value.
pub fn discover_edge_profiles_in(root: impl AsRef<Path>) -> Result<Vec<EdgeProfile>, EdgeError> {
    let root = root.as_ref();
    if !root.is_dir() {
        return Err(EdgeError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Edge user-data directory does not exist: {}",
                root.display()
            ),
        )));
    }

    let mut profiles = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_dir() {
            continue;
        }

        let preferences_path = path.join(EDGE_PREFERENCES_FILE);
        if !preferences_path.is_file() {
            continue;
        }

        let name = entry.file_name().to_string_lossy().into_owned();
        profiles.push(EdgeProfile {
            name,
            path,
            preferences_path,
        });
    }

    profiles.sort_by(|left, right| {
        profile_sort_key(&left.name)
            .cmp(&profile_sort_key(&right.name))
            .then_with(|| left.name.cmp(&right.name))
    });

    if profiles.is_empty() {
        return Err(EdgeError::Invalid(format!(
            "no Edge profiles with a Preferences file were found under {}",
            root.display()
        )));
    }
    Ok(profiles)
}

fn profile_sort_key(name: &str) -> (u8, u32) {
    if name.eq_ignore_ascii_case("Default") {
        return (0, 0);
    }
    name.strip_prefix("Profile ")
        .or_else(|| name.strip_prefix("Profile"))
        .and_then(|suffix| suffix.trim().parse::<u32>().ok())
        .map(|number| (1, number))
        .unwrap_or((2, u32::MAX))
}

/// Resolve either a profile directory or a direct `Preferences` file path.
pub fn preferences_path(profile_or_preferences: impl AsRef<Path>) -> Result<PathBuf, EdgeError> {
    let path = profile_or_preferences.as_ref();
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(EDGE_PREFERENCES_FILE))
    {
        return Ok(path.to_path_buf());
    }
    if path.exists() && !path.is_dir() {
        return Err(EdgeError::invalid(format!(
            "expected an Edge profile directory or Preferences file, got {}",
            path.display()
        )));
    }
    Ok(path.join(EDGE_PREFERENCES_FILE))
}

/// Resolve the default Edge profile's Preferences file.
pub fn default_preferences_path() -> Result<PathBuf, EdgeError> {
    let root = edge_user_data_dir()?;
    let default_path = root.join("Default").join(EDGE_PREFERENCES_FILE);
    if default_path.is_file() {
        return Ok(default_path);
    }
    Ok(discover_edge_profiles_in(root)?[0].preferences_path.clone())
}

/// Read DoH fields from a profile's Preferences file.
pub fn read_edge_doh_preferences(
    profile_or_preferences: impl AsRef<Path>,
) -> Result<EdgeDohSettings, EdgeError> {
    let path = preferences_path(profile_or_preferences)?;
    let root = read_json_object(&path)?;
    let Some(doh) = root.get(DOH_PREFERENCE_KEY).and_then(Value::as_object) else {
        return Ok(EdgeDohSettings::default());
    };
    Ok(EdgeDohSettings {
        mode: doh
            .get(DOH_MODE_KEY)
            .and_then(Value::as_str)
            .map(str::to_owned),
        templates: doh
            .get(DOH_TEMPLATES_KEY)
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// Set secure DoH for one Edge profile and return the updated Preferences path.
pub fn set_edge_doh_preferences(
    profile_or_preferences: impl AsRef<Path>,
    endpoint: &str,
) -> Result<PathBuf, EdgeError> {
    let endpoint = validate_endpoint(endpoint)?;
    let path = preferences_path(profile_or_preferences)?;
    let mut root = read_json_object(&path)?;
    let doh = root
        .entry(DOH_PREFERENCE_KEY.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let doh = doh.as_object_mut().ok_or_else(|| {
        EdgeError::invalid(format!(
            "the '{}' preference is not a JSON object in {}",
            DOH_PREFERENCE_KEY,
            path.display()
        ))
    })?;
    doh.insert(
        DOH_MODE_KEY.to_owned(),
        Value::String(DOH_SECURE_MODE.to_owned()),
    );
    doh.insert(
        DOH_TEMPLATES_KEY.to_owned(),
        Value::String(endpoint.to_owned()),
    );
    write_json_atomically(&path, &Value::Object(root))?;
    Ok(path)
}

/// Set secure DoH in the default Edge profile.
pub fn set_edge_doh_preferences_default(endpoint: &str) -> Result<PathBuf, EdgeError> {
    set_edge_doh_preferences(default_preferences_path()?, endpoint)
}

/// Apply DoH to Edge using Preferences first and the current-user registry
/// policy as a fallback when the profile file cannot be updated.
pub fn set_edge_doh(endpoint: &str, profile: Option<&Path>) -> Result<EdgeApplyResult, EdgeError> {
    let preferences_attempt = match profile {
        Some(profile) => preferences_path(profile),
        None => default_preferences_path(),
    };

    match preferences_attempt.and_then(|path| {
        set_edge_doh_preferences(&path, endpoint).map(|path| EdgeApplyResult::Preferences { path })
    }) {
        Ok(result) => Ok(result),
        Err(preferences_error) => match set_edge_doh_registry_policy(endpoint) {
            Ok(()) => Ok(EdgeApplyResult::RegistryPolicy {
                hive: RegistryHive::CurrentUser,
            }),
            Err(registry_error) => Err(EdgeError::PreferencesAndRegistry {
                preferences: preferences_error.to_string(),
                registry: registry_error.to_string(),
            }),
        },
    }
}

/// Set secure DoH through Edge registry policy in `HKCU`.
pub fn set_edge_doh_registry_policy(endpoint: &str) -> Result<(), EdgeError> {
    set_edge_doh_registry_policy_in(RegistryHive::CurrentUser, endpoint)
}

/// Set secure DoH through Edge registry policy in the selected hive.
pub fn set_edge_doh_registry_policy_in(
    hive: RegistryHive,
    endpoint: &str,
) -> Result<(), EdgeError> {
    let endpoint = validate_endpoint(endpoint)?;

    #[cfg(windows)]
    {
        let key = format!(r"{}\{}", hive.root_name(), EDGE_POLICY_SUBKEY);
        run_reg(&[
            "ADD",
            key.as_str(),
            "/v",
            EDGE_POLICY_MODE_VALUE,
            "/t",
            "REG_SZ",
            "/d",
            DOH_SECURE_MODE,
            "/f",
        ])?;
        run_reg(&[
            "ADD",
            key.as_str(),
            "/v",
            EDGE_POLICY_TEMPLATES_VALUE,
            "/t",
            "REG_SZ",
            "/d",
            endpoint,
            "/f",
        ])?;
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = (hive, endpoint);
        Err(EdgeError::UnsupportedPlatform(
            "Edge registry policy integration is only supported on Windows",
        ))
    }
}

/// Apply one of the supported Edge DoH configuration methods.
pub fn apply_edge_doh(endpoint: &str, method: EdgeDohMethod) -> Result<EdgeApplyResult, EdgeError> {
    match method {
        EdgeDohMethod::Preferences { profile } => Ok(EdgeApplyResult::Preferences {
            path: set_edge_doh_preferences(profile, endpoint)?,
        }),
        EdgeDohMethod::RegistryPolicy => {
            set_edge_doh_registry_policy(endpoint)?;
            Ok(EdgeApplyResult::RegistryPolicy {
                hive: RegistryHive::CurrentUser,
            })
        }
        EdgeDohMethod::RegistryPolicyIn { hive } => {
            set_edge_doh_registry_policy_in(hive, endpoint)?;
            Ok(EdgeApplyResult::RegistryPolicy { hive })
        }
    }
}

fn validate_endpoint(endpoint: &str) -> Result<&str, EdgeError> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return Err(EdgeError::invalid("DoH endpoint cannot be empty"));
    }
    if endpoint.chars().any(|character| character.is_whitespace()) {
        return Err(EdgeError::invalid("DoH endpoint cannot contain whitespace"));
    }
    if !endpoint
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
    {
        return Err(EdgeError::invalid(
            "DoH endpoint must use the https:// scheme",
        ));
    }
    if endpoint.len() <= "https://".len() {
        return Err(EdgeError::invalid("DoH endpoint is missing a host"));
    }
    Ok(endpoint)
}

fn read_json_object(path: &Path) -> Result<Map<String, Value>, EdgeError> {
    let mut file = File::open(path).map_err(|error| {
        EdgeError::Io(io::Error::new(
            error.kind(),
            format!("cannot read Edge Preferences {}: {error}", path.display()),
        ))
    })?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let value: Value = serde_json::from_str(&text)?;
    value.as_object().cloned().ok_or_else(|| {
        EdgeError::invalid(format!(
            "Edge Preferences root must be a JSON object: {}",
            path.display()
        ))
    })
}

fn write_json_atomically(path: &Path, value: &Value) -> Result<(), EdgeError> {
    let parent = path.parent().ok_or_else(|| {
        EdgeError::invalid(format!(
            "Preferences path has no parent: {}",
            path.display()
        ))
    })?;
    if !parent.is_dir() {
        return Err(EdgeError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Preferences parent directory does not exist: {}",
                parent.display()
            ),
        )));
    }

    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    let temporary = temporary_path(path);
    let result = (|| -> Result<(), EdgeError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);

        match fs::rename(&temporary, path) {
            Ok(()) => Ok(()),
            Err(rename_error) if path.exists() => {
                // `rename` cannot replace an existing file on Windows.  The
                // fallback keeps the temporary file in the same directory so
                // the replacement remains as close to atomic as that API
                // permits on the target platform.
                fs::remove_file(path)?;
                fs::rename(&temporary, path).map_err(|_| rename_error.into())
            }
            Err(error) => Err(error.into()),
        }
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn temporary_path(path: &Path) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_TEMP_FILE_ID.fetch_add(1, Ordering::Relaxed);
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(EDGE_PREFERENCES_FILE);
    path.with_file_name(format!(
        ".{filename}.doh-pilot-{timestamp:x}-{sequence:x}.tmp"
    ))
}

#[cfg(windows)]
fn run_reg(args: &[&str]) -> Result<(), EdgeError> {
    use std::process::Command;

    let output = Command::new("reg.exe").args(args).output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(EdgeError::RegistryCommand {
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preferences_fixture() -> (PathBuf, PathBuf) {
        let root = env::temp_dir().join(format!(
            "doh-pilot-edge-{}",
            NEXT_TEMP_FILE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let profile = root.join("Default");
        fs::create_dir_all(&profile).expect("fixture directory should be created");
        let preferences = profile.join(EDGE_PREFERENCES_FILE);
        fs::write(
            &preferences,
            r#"{"profile":{"name":"keep"},"dns_over_https":{"mode":"automatic","templates":"https://old.example/dns-query"}}"#,
        )
        .expect("fixture should be written");
        (root, preferences)
    }

    #[test]
    fn preferences_update_preserves_unrelated_values() {
        let (root, preferences) = preferences_fixture();
        let updated = set_edge_doh_preferences(&preferences, "https://127.0.0.1:5053/dns-query")
            .expect("Preferences should update");
        assert_eq!(updated, preferences);
        let value: Value = serde_json::from_str(
            &fs::read_to_string(&preferences).expect("Preferences should be readable"),
        )
        .expect("Preferences should remain JSON");
        assert_eq!(value["profile"]["name"], "keep");
        assert_eq!(value[DOH_PREFERENCE_KEY][DOH_MODE_KEY], DOH_SECURE_MODE);
        assert_eq!(
            value[DOH_PREFERENCE_KEY][DOH_TEMPLATES_KEY],
            "https://127.0.0.1:5053/dns-query"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn profile_discovery_orders_default_first() {
        let (root, _) = preferences_fixture();
        let profile_two = root.join("Profile 2");
        let profile_one = root.join("Profile 1");
        fs::create_dir_all(&profile_two).expect("profile should be created");
        fs::create_dir_all(&profile_one).expect("profile should be created");
        fs::write(profile_two.join(EDGE_PREFERENCES_FILE), "{}")
            .expect("fixture should be written");
        fs::write(profile_one.join(EDGE_PREFERENCES_FILE), "{}")
            .expect("fixture should be written");

        let profiles = discover_edge_profiles_in(&root).expect("profiles should be discovered");
        assert_eq!(
            profiles
                .iter()
                .map(|profile| profile.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Default", "Profile 1", "Profile 2"]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn endpoint_validation_rejects_non_https() {
        assert!(validate_endpoint("http://127.0.0.1/dns-query").is_err());
        assert!(validate_endpoint("https://127.0.0.1/dns-query").is_ok());
    }

    #[test]
    fn automatic_apply_prefers_preferences_file() {
        let (root, preferences) = preferences_fixture();
        let result = set_edge_doh("https://127.0.0.1:5053/dns-query", Some(&preferences))
            .expect("Preferences should be preferred when writable");
        assert_eq!(result, EdgeApplyResult::Preferences { path: preferences });
        let _ = fs::remove_dir_all(root);
    }
}
