//! Persistent application and upstream DoH server configuration.
//!
//! The module intentionally keeps filesystem and JSON concerns here so the
//! service and GUI can operate on `AppConfig` without knowing where the file
//! lives.  JSON serialization uses `serde` and `serde_json`; the parent crate
//! should declare those dependencies.

use std::collections::HashSet;
use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const DEFAULT_LOCAL_BIND_ADDRESS: &str = "127.0.0.1";
pub const DEFAULT_LOCAL_PORT: u16 = 5053;
pub const DEFAULT_TARGET_DOMAIN: &str = "linux.do";
pub const DEFAULT_RETEST_INTERVAL_SECS: u64 = 300;
pub const CURRENT_PRESET_CATALOG_VERSION: u32 = 1;
pub const CONFIG_DIRECTORY_NAME: &str = "DoHPilot";
pub const CONFIG_FILE_NAME: &str = "config.json";

static NEXT_SERVER_ID: AtomicU64 = AtomicU64::new(1);

/// Errors returned while reading, writing, or validating configuration.
#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    Json(serde_json::Error),
    Invalid(String),
}

impl ConfigError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "configuration I/O error: {error}"),
            Self::Json(error) => write!(f, "configuration JSON error: {error}"),
            Self::Invalid(message) => write!(f, "invalid configuration: {message}"),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Invalid(_) => None,
        }
    }
}

impl From<io::Error> for ConfigError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ConfigError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// Result of resolving one target domain through an upstream server.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReachabilityResult {
    pub reachable: bool,
    pub latency_ms: Option<u64>,
    pub tested_domain: String,
    pub error: Option<String>,
    pub tested_at_unix_secs: Option<u64>,
}

impl ReachabilityResult {
    pub fn success(domain: impl Into<String>, latency_ms: u64) -> Self {
        Self {
            reachable: true,
            latency_ms: Some(latency_ms),
            tested_domain: domain.into(),
            error: None,
            tested_at_unix_secs: Some(unix_timestamp()),
        }
    }

    pub fn failure(domain: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            reachable: false,
            latency_ms: None,
            tested_domain: domain.into(),
            error: Some(error.into()),
            tested_at_unix_secs: Some(unix_timestamp()),
        }
    }
}

/// An upstream RFC 8484 endpoint and its most recent test statistics.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct UpstreamServer {
    pub id: String,
    pub name: String,
    /// The DoH endpoint, for example `https://cloudflare-dns.com/dns-query`.
    #[serde(alias = "endpoint")]
    pub url: String,
    pub enabled: bool,
    pub last_test: Option<ReachabilityResult>,
    pub test_count: u64,
    pub success_count: u64,
}

impl Default for UpstreamServer {
    fn default() -> Self {
        Self {
            id: new_server_id(),
            name: String::new(),
            url: String::new(),
            enabled: true,
            last_test: None,
            test_count: 0,
            success_count: 0,
        }
    }
}

impl UpstreamServer {
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        let url = url.into().trim().to_owned();
        let mut name = name.into().trim().to_owned();
        if name.is_empty() {
            name = url.clone();
        }

        Self {
            id: new_server_id(),
            name,
            url,
            ..Self::default()
        }
    }

    pub fn with_id(id: impl Into<String>, name: impl Into<String>, url: impl Into<String>) -> Self {
        let mut server = Self::new(name, url);
        server.id = id.into().trim().to_owned();
        if server.id.is_empty() {
            server.id = new_server_id();
        }
        server
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.url.trim().is_empty() {
            return Err(ConfigError::invalid(format!(
                "upstream '{}' has an empty URL",
                self.name
            )));
        }

        let url = self.url.trim().to_ascii_lowercase();
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(ConfigError::invalid(format!(
                "upstream '{}' URL must start with http:// or https://",
                self.name
            )));
        }
        Ok(())
    }

    pub fn endpoint(&self) -> &str {
        &self.url
    }

    pub fn record_test(&mut self, result: ReachabilityResult) {
        self.test_count = self.test_count.saturating_add(1);
        if result.reachable {
            self.success_count = self.success_count.saturating_add(1);
        }
        self.last_test = Some(result);
    }

    pub fn success_rate(&self) -> Option<f64> {
        if self.test_count == 0 {
            None
        } else {
            Some(self.success_count as f64 / self.test_count as f64)
        }
    }
}

/// User configuration persisted as JSON in the platform's user config dir.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct AppConfig {
    pub local_bind_address: String,
    /// Local HTTPS listener port. `5053` is used by default.
    #[serde(rename = "port", alias = "local_port", alias = "listen_port")]
    pub port: u16,
    #[serde(alias = "test_domains")]
    pub target_domains: Vec<String>,
    pub upstreams: Vec<UpstreamServer>,
    #[serde(alias = "selected_upstream")]
    pub selected_upstream_id: Option<String>,
    pub auto_select: bool,
    pub retest_interval_secs: u64,
    pub edge_profile_path: Option<PathBuf>,
    pub start_on_boot: bool,
    /// Tracks one-time additions to the built-in upstream catalog.
    #[serde(default)]
    pub preset_catalog_version: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            local_bind_address: DEFAULT_LOCAL_BIND_ADDRESS.to_owned(),
            port: DEFAULT_LOCAL_PORT,
            target_domains: vec![DEFAULT_TARGET_DOMAIN.to_owned()],
            upstreams: default_upstreams(),
            selected_upstream_id: None,
            auto_select: true,
            retest_interval_secs: DEFAULT_RETEST_INTERVAL_SECS,
            edge_profile_path: None,
            start_on_boot: false,
            preset_catalog_version: CURRENT_PRESET_CATALOG_VERSION,
        }
    }
}

impl AppConfig {
    /// Load the default config file, returning defaults when it does not exist.
    pub fn load() -> Result<Self, ConfigError> {
        let path = Self::config_path()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::load_from(&path)
    }

    pub fn load_or_default() -> Result<Self, ConfigError> {
        Self::load()
    }

    pub fn load_from(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path)?;
        let mut config: Self = serde_json::from_str(&text)?;
        config.normalize();
        Ok(config)
    }

    /// Save to the default config path and create its parent directory.
    pub fn save(&self) -> Result<(), ConfigError> {
        let path = Self::config_path()?;
        self.save_to(&path)
    }

    pub fn save_to(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut normalized = self.clone();
        normalized.normalize();
        let mut json = serde_json::to_string_pretty(&normalized)?;
        json.push('\n');
        fs::write(path, json)?;
        Ok(())
    }

    pub fn from_json(json: &str) -> Result<Self, ConfigError> {
        let mut config: Self = serde_json::from_str(json)?;
        config.normalize();
        Ok(config)
    }

    pub fn export_json(&self) -> Result<String, ConfigError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn add_upstream(&mut self, mut server: UpstreamServer) -> Result<String, ConfigError> {
        server.url = server.url.trim().to_owned();
        server.name = server.name.trim().to_owned();
        if server.name.is_empty() {
            server.name = server.url.clone();
        }
        if server.id.trim().is_empty() {
            server.id = new_server_id();
        }
        server.validate()?;
        if self.upstreams.iter().any(|item| item.id == server.id) {
            return Err(ConfigError::invalid(format!(
                "upstream id '{}' already exists",
                server.id
            )));
        }
        if self.upstreams.iter().any(|item| item.url == server.url) {
            return Err(ConfigError::invalid(format!(
                "upstream URL '{}' already exists",
                server.url
            )));
        }
        let id = server.id.clone();
        self.upstreams.push(server);
        Ok(id)
    }

    pub fn update_upstream(&mut self, mut server: UpstreamServer) -> Result<(), ConfigError> {
        server.id = server.id.trim().to_owned();
        server.url = server.url.trim().to_owned();
        server.name = server.name.trim().to_owned();
        if server.name.is_empty() {
            server.name = server.url.clone();
        }
        server.validate()?;
        let Some(index) = self.upstreams.iter().position(|item| item.id == server.id) else {
            return Err(ConfigError::invalid(format!(
                "upstream id '{}' was not found",
                server.id
            )));
        };
        if self
            .upstreams
            .iter()
            .enumerate()
            .any(|(item_index, item)| item_index != index && item.url == server.url)
        {
            return Err(ConfigError::invalid(format!(
                "upstream URL '{}' already exists",
                server.url
            )));
        }
        self.upstreams[index] = server;
        Ok(())
    }

    pub fn remove_upstream(&mut self, id: &str) -> Option<UpstreamServer> {
        let index = self.upstreams.iter().position(|item| item.id == id)?;
        let removed = self.upstreams.remove(index);
        if self.selected_upstream_id.as_deref() == Some(id) {
            self.selected_upstream_id = None;
        }
        Some(removed)
    }

    pub fn delete_upstream(&mut self, id: &str) -> Option<UpstreamServer> {
        self.remove_upstream(id)
    }

    pub fn set_selected_upstream(&mut self, id: Option<&str>) -> Result<(), ConfigError> {
        match id {
            Some(id) => {
                if !self.upstreams.iter().any(|server| server.id == id) {
                    return Err(ConfigError::invalid(format!(
                        "upstream id '{id}' was not found"
                    )));
                }
                self.selected_upstream_id = Some(id.to_owned());
            }
            None => self.selected_upstream_id = None,
        }
        Ok(())
    }

    pub fn selected_upstream(&self) -> Option<&UpstreamServer> {
        self.selected_upstream_id
            .as_deref()
            .and_then(|id| self.upstreams.iter().find(|server| server.id == id))
    }

    pub fn record_upstream_test(
        &mut self,
        id: &str,
        result: ReachabilityResult,
    ) -> Result<(), ConfigError> {
        let Some(server) = self.upstreams.iter_mut().find(|server| server.id == id) else {
            return Err(ConfigError::invalid(format!(
                "upstream id '{id}' was not found"
            )));
        };
        server.record_test(result);
        Ok(())
    }

    /// Select the enabled server with the lowest successful test latency.
    pub fn select_best_reachable(&mut self) -> Option<String> {
        let best_id = self
            .upstreams
            .iter()
            .filter(|server| server.enabled)
            .filter_map(|server| {
                let test = server.last_test.as_ref()?;
                if !test.reachable {
                    return None;
                }
                Some((test.latency_ms.unwrap_or(u64::MAX), server.id.as_str()))
            })
            .min_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(right.1)))
            .map(|(_, id)| id.to_owned());

        self.selected_upstream_id = best_id.clone();
        best_id
    }

    /// Import either a JSON array or `{ "upstreams": [...] }` payload.
    /// Existing entries with the same id are replaced; with `replace` set,
    /// entries not present in the payload are removed first.
    pub fn import_upstreams_json(
        &mut self,
        json: &str,
        replace: bool,
    ) -> Result<usize, ConfigError> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum ImportPayload {
            List(Vec<UpstreamServer>),
            Object {
                #[serde(alias = "servers", alias = "items")]
                upstreams: Vec<UpstreamServer>,
            },
        }

        let payload: ImportPayload = serde_json::from_str(json)?;
        let incoming = match payload {
            ImportPayload::List(items) => items,
            ImportPayload::Object { upstreams } => upstreams,
        };

        if replace {
            self.upstreams.clear();
            self.selected_upstream_id = None;
        }

        let mut imported = 0;
        for mut server in incoming {
            server.id = server.id.trim().to_owned();
            server.url = server.url.trim().to_owned();
            server.name = server.name.trim().to_owned();
            if server.id.is_empty() {
                server.id = new_server_id();
            }
            if server.name.is_empty() {
                server.name = server.url.clone();
            }
            server.validate()?;

            if let Some(existing) = self
                .upstreams
                .iter_mut()
                .find(|existing| existing.id == server.id)
            {
                *existing = server;
            } else if self
                .upstreams
                .iter()
                .any(|existing| existing.url == server.url)
            {
                continue;
            } else {
                self.upstreams.push(server);
            }
            imported += 1;
        }

        self.normalize();
        Ok(imported)
    }

    pub fn import_servers_json(&mut self, json: &str, replace: bool) -> Result<usize, ConfigError> {
        self.import_upstreams_json(json, replace)
    }

    pub fn export_upstreams_json(&self) -> Result<String, ConfigError> {
        Ok(serde_json::to_string_pretty(&self.upstreams)?)
    }

    pub fn export_servers_json(&self) -> Result<String, ConfigError> {
        self.export_upstreams_json()
    }

    pub fn local_doh_endpoint(&self) -> String {
        let host =
            if self.local_bind_address.contains(':') && !self.local_bind_address.starts_with('[') {
                format!("[{}]", self.local_bind_address)
            } else {
                self.local_bind_address.clone()
            };
        format!("https://{host}:{}/dns-query", self.port)
    }

    pub fn config_dir() -> Result<PathBuf, ConfigError> {
        let base = config_base_dir()?;
        Ok(base.join(CONFIG_DIRECTORY_NAME))
    }

    pub fn config_path() -> Result<PathBuf, ConfigError> {
        Ok(Self::config_dir()?.join(CONFIG_FILE_NAME))
    }

    /// Repair values from older or hand-edited files while preserving user data.
    pub fn normalize(&mut self) {
        if self.local_bind_address.trim().is_empty() {
            self.local_bind_address = DEFAULT_LOCAL_BIND_ADDRESS.to_owned();
        } else {
            self.local_bind_address = self.local_bind_address.trim().to_owned();
        }
        if self.port == 0 {
            self.port = DEFAULT_LOCAL_PORT;
        }
        self.target_domains = self
            .target_domains
            .iter()
            .map(|domain| domain.trim().to_owned())
            .filter(|domain| !domain.is_empty())
            .collect();
        if self.target_domains.is_empty() {
            self.target_domains.push(DEFAULT_TARGET_DOMAIN.to_owned());
        }

        let mut ids = HashSet::new();
        for server in &mut self.upstreams {
            server.id = server.id.trim().to_owned();
            if server.id.is_empty() || !ids.insert(server.id.clone()) {
                loop {
                    server.id = new_server_id();
                    if ids.insert(server.id.clone()) {
                        break;
                    }
                }
            }
            server.name = server.name.trim().to_owned();
            server.url = server.url.trim().to_owned();
            if server.name.is_empty() {
                server.name = server.url.clone();
            }
        }
        if self
            .selected_upstream_id
            .as_deref()
            .is_some_and(|id| !self.upstreams.iter().any(|server| server.id == id))
        {
            self.selected_upstream_id = None;
        }
        if self.retest_interval_secs == 0 {
            self.retest_interval_secs = DEFAULT_RETEST_INTERVAL_SECS;
        }
        if self.preset_catalog_version < CURRENT_PRESET_CATALOG_VERSION {
            self.add_missing_presets();
            self.preset_catalog_version = CURRENT_PRESET_CATALOG_VERSION;
        }
    }

    fn add_missing_presets(&mut self) {
        for preset in default_upstreams() {
            if !self
                .upstreams
                .iter()
                .any(|server| server.url.eq_ignore_ascii_case(&preset.url))
            {
                self.upstreams.push(preset);
            }
        }
    }
}

fn default_upstreams() -> Vec<UpstreamServer> {
    vec![
        preset(
            "cloudflare-public",
            "Cloudflare",
            "https://cloudflare-dns.com/dns-query",
        ),
        preset("google", "Google", "https://dns.google/dns-query"),
        preset("quad9", "Quad9", "https://dns.quad9.net/dns-query"),
        preset(
            "easymosdns-apad-pro",
            "EasyMosdns (apad.pro)",
            "https://doh.apad.pro/dns-query",
        ),
        preset("0ms", "0ms", "https://0ms.dev/dns-query"),
        preset(
            "cira-canadian-shield",
            "CIRA Canadian Shield",
            "https://private.canadianshield.cira.ca/dns-query",
        ),
        preset("ldc", "LDC", "https://nn.booking.zabc.net:29666/dns-query"),
        preset("cn-optimized", "CN优化DOH", "https://v.recipes/dns-cn"),
        preset("hong-kong", "香港DOH", "https://hk.pms.loc.cc/dohgo"),
        preset("us-a", "A美国DOH", "https://runtime.webn.cc:2083/dnsgo"),
        preset("us-b", "B美国DOH", "https://us.pms.loc.cc/dohgo"),
        preset(
            "qin-shi-huang",
            "秦始皇",
            "https://xxx.ddd.oaifree.com/query-dns",
        ),
        preset(
            "zabc",
            "ZABC",
            "https://nc.booking.zabc.net:30066/dns-query",
        ),
        preset(
            "fluxdo-0",
            "fluxdo-0",
            "https://child.joindns4.eu/dns-query",
        ),
        preset(
            "fluxdo-1",
            "fluxdo-1",
            "https://dns.digitale-gesellschaft.ch/dns-query",
        ),
        preset(
            "fluxdo-2",
            "fluxdo-2",
            "https://resolver1.absolight.net/dns-query",
        ),
        preset(
            "fluxdo-3",
            "fluxdo-3",
            "https://github.com/curl/curl/wiki/DNS-over-HTTPS",
        ),
        preset(
            "cloudflare-gateway",
            "cloudflare",
            "https://i4cm5lqxfu.cloudflare-gateway.com/dns-query",
        ),
    ]
}

fn preset(id: &str, name: &str, url: &str) -> UpstreamServer {
    UpstreamServer::with_id(format!("preset-{id}"), name, url)
}

fn new_server_id() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_SERVER_ID.fetch_add(1, Ordering::Relaxed);
    format!("upstream-{timestamp:x}-{sequence:x}")
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(windows)]
fn config_base_dir() -> Result<PathBuf, ConfigError> {
    env::var_os("APPDATA")
        .or_else(|| env::var_os("LOCALAPPDATA"))
        .map(PathBuf::from)
        .ok_or_else(|| ConfigError::invalid("APPDATA and LOCALAPPDATA are not set"))
}

#[cfg(not(windows))]
fn config_base_dir() -> Result<PathBuf, ConfigError> {
    if let Some(path) = env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(path));
    }
    env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".config"))
        .ok_or_else(|| ConfigError::invalid("XDG_CONFIG_HOME and HOME are not set"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_usable() {
        let config = AppConfig::default();
        assert_eq!(config.port, DEFAULT_LOCAL_PORT);
        assert_eq!(config.target_domains, vec![DEFAULT_TARGET_DOMAIN]);
        assert_eq!(config.upstreams.len(), 18);
        assert_eq!(
            config.local_doh_endpoint(),
            "https://127.0.0.1:5053/dns-query"
        );
    }

    #[test]
    fn config_round_trips_as_json() {
        let mut config = AppConfig::default();
        let id = config
            .add_upstream(UpstreamServer::new(
                "Example",
                "https://example.test/dns-query",
            ))
            .expect("server should be accepted");
        config
            .record_upstream_test(&id, ReachabilityResult::success("linux.do", 42))
            .expect("server should exist");

        let json = config.export_json().expect("config should serialize");
        let restored = AppConfig::from_json(&json).expect("config should deserialize");
        assert_eq!(config, restored);
    }

    #[test]
    fn import_and_export_server_list() {
        let source = AppConfig::default();
        let json = source
            .export_upstreams_json()
            .expect("list should serialize");
        let mut target = AppConfig {
            upstreams: Vec::new(),
            ..AppConfig::default()
        };
        assert_eq!(target.import_upstreams_json(&json, true).unwrap(), 18);
        assert_eq!(target.upstreams, source.upstreams);
    }

    #[test]
    fn best_reachable_ignores_disabled_and_failed_servers() {
        let mut config = AppConfig {
            upstreams: vec![
                UpstreamServer::with_id("slow", "Slow", "https://slow.test/dns-query"),
                UpstreamServer::with_id("fast", "Fast", "https://fast.test/dns-query"),
                UpstreamServer::with_id("disabled", "Disabled", "https://disabled.test/dns-query"),
            ],
            ..AppConfig::default()
        };
        config.upstreams[0].record_test(ReachabilityResult::success("linux.do", 100));
        config.upstreams[1].record_test(ReachabilityResult::success("linux.do", 20));
        config.upstreams[2].enabled = false;
        config.upstreams[2].record_test(ReachabilityResult::success("linux.do", 1));
        assert_eq!(config.select_best_reachable().as_deref(), Some("fast"));
    }

    #[test]
    fn save_and_load_from_explicit_path() {
        let temp = env::temp_dir().join(format!("doh-pilot-config-{}", new_server_id()));
        let path = temp.join("nested").join(CONFIG_FILE_NAME);
        let config = AppConfig::default();
        config.save_to(&path).expect("config should save");
        let loaded = AppConfig::load_from(&path).expect("config should load");
        assert_eq!(config, loaded);
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn old_config_receives_each_catalog_preset_once() {
        let mut old = AppConfig {
            upstreams: vec![UpstreamServer::with_id(
                "custom",
                "Custom",
                "https://custom.test/dns-query",
            )],
            preset_catalog_version: 0,
            ..AppConfig::default()
        };
        old.preset_catalog_version = 0;

        old.normalize();
        assert_eq!(old.preset_catalog_version, CURRENT_PRESET_CATALOG_VERSION);
        assert_eq!(old.upstreams.len(), 19);

        let mut old_json = serde_json::to_value(AppConfig {
            upstreams: vec![UpstreamServer::with_id(
                "custom",
                "Custom",
                "https://custom.test/dns-query",
            )],
            preset_catalog_version: 0,
            ..AppConfig::default()
        })
        .expect("old config should serialize");
        old_json
            .as_object_mut()
            .expect("config should be an object")
            .remove("preset_catalog_version");
        let loaded = AppConfig::from_json(&old_json.to_string()).expect("old config should load");
        assert_eq!(
            loaded.preset_catalog_version,
            CURRENT_PRESET_CATALOG_VERSION
        );
        assert_eq!(loaded.upstreams.len(), 19);

        old.normalize();
        assert_eq!(old.upstreams.len(), 19);
    }
}
