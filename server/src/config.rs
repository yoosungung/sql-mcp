use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::error::AppError;

/// Per-target DW pool size floor (also the default).
pub const POOL_MAX_MIN: u32 = 5;
/// Per-instance hard cap — keeps a mis-set env from exhausting PG/MySQL/Oracle.
pub const POOL_MAX_CAP: u32 = 64;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_max_rows")]
    pub max_rows: usize,
    #[serde(default = "default_sample_limit")]
    pub sample_limit: usize,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Max connections per pooled target (postgres/mysql/oracle). Default/floor 5, cap 64.
    #[serde(default = "default_pool_max")]
    pub pool_max: u32,
    /// Extra Host allowlist entries for MCP Streamable HTTP (remote/k8s).
    /// Always merged on top of loopback defaults. Portless entries also get `host:{listen_port}`.
    /// Env: `SQL_MCP_ALLOWED_HOSTS` (comma-separated) appends to this list.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub targets: Vec<TargetConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TargetConfig {
    /// Stable handle: MCP `list_databases.name` / tool `database` / document `target`.
    pub id: String,
    /// Human/agent-facing blurb (`list_databases.description`). TOML may still use `name=`.
    #[serde(alias = "name")]
    pub description: String,
    pub engine: String,
    pub url_env: String,
}

fn default_listen() -> String {
    "127.0.0.1:8080".into()
}
fn default_max_rows() -> usize {
    1000
}
fn default_sample_limit() -> usize {
    20
}
fn default_timeout_ms() -> u64 {
    30_000
}
fn default_pool_max() -> u32 {
    POOL_MAX_MIN
}

/// Validates `pool_max` is in `[POOL_MAX_MIN, POOL_MAX_CAP]`.
pub fn parse_pool_max(v: u32) -> Result<u32, AppError> {
    if (POOL_MAX_MIN..=POOL_MAX_CAP).contains(&v) {
        Ok(v)
    } else {
        Err(AppError::Validation(format!(
            "pool_max must be {POOL_MAX_MIN}..={POOL_MAX_CAP}, got {v}"
        )))
    }
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, AppError> {
        let path = path.as_ref();
        let raw = fs::read_to_string(path).map_err(|e| {
            AppError::Validation(format!(
                "cannot read config {}: {e} (set SQL_MCP_CONFIG or create the file; see --help)",
                path.display()
            ))
        })?;
        let mut cfg: Config = toml::from_str(&raw)
            .map_err(|e| AppError::Validation(format!("invalid config {}: {e}", path.display())))?;
        if let Ok(listen) = env::var("SQL_MCP_LISTEN") {
            cfg.listen = listen;
        }
        if let Ok(v) = env::var("SQL_MCP_MAX_ROWS") {
            cfg.max_rows = v
                .parse()
                .map_err(|e| AppError::Validation(format!("SQL_MCP_MAX_ROWS: {e}")))?;
        }
        if let Ok(v) = env::var("SQL_MCP_SAMPLE_LIMIT") {
            cfg.sample_limit = v
                .parse()
                .map_err(|e| AppError::Validation(format!("SQL_MCP_SAMPLE_LIMIT: {e}")))?;
        }
        if let Ok(v) = env::var("SQL_MCP_TIMEOUT_MS") {
            cfg.timeout_ms = v
                .parse()
                .map_err(|e| AppError::Validation(format!("SQL_MCP_TIMEOUT_MS: {e}")))?;
        }
        if let Ok(v) = env::var("SQL_MCP_POOL_MAX") {
            cfg.pool_max = v
                .parse()
                .map_err(|e| AppError::Validation(format!("SQL_MCP_POOL_MAX: {e}")))?;
        }
        if let Ok(v) = env::var("SQL_MCP_ALLOWED_HOSTS") {
            merge_allowed_hosts_csv(&mut cfg.allowed_hosts, &v);
        }
        cfg.pool_max = parse_pool_max(cfg.pool_max)?;
        Ok(cfg)
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    /// MCP Streamable HTTP Host allowlist: loopback defaults plus configured extras.
    pub fn mcp_allowed_hosts(&self, listen_port: u16) -> Vec<String> {
        resolve_allowed_hosts(&self.allowed_hosts, listen_port)
    }

    pub fn default_role(&self) -> Option<String> {
        env::var("SQL_MCP_DEFAULT_ROLE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn semantic_path() -> PathBuf {
        env::var("SQL_MCP_SEMANTIC_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./data/semantic.db"))
    }

    pub fn config_path() -> PathBuf {
        env::var("SQL_MCP_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./server/examples/config.example.toml"))
    }
}

/// Append comma-separated host entries (trim, skip empty, case-insensitive dedupe).
pub fn merge_allowed_hosts_csv(into: &mut Vec<String>, csv: &str) {
    for part in csv.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if !into.iter().any(|h| h.eq_ignore_ascii_case(part)) {
            into.push(part.to_string());
        }
    }
}

/// Whether `host` already includes an explicit port (`host:port` or `[ipv6]:port`).
fn authority_has_explicit_port(host: &str) -> bool {
    let host = host.trim();
    if let Some(end) = host.find(']') {
        // IPv6 with brackets: [::1]:8080
        return host[end + 1..].starts_with(':');
    }
    // hostname / IPv4: a single colon means host:port (bare IPv6 has many colons)
    host.matches(':').count() == 1
}

/// Loopback defaults + extras. Portless extras also get `host:{listen_port}`.
pub fn resolve_allowed_hosts(extra: &[String], listen_port: u16) -> Vec<String> {
    let mut out = vec![
        "127.0.0.1".into(),
        "localhost".into(),
        format!("127.0.0.1:{listen_port}"),
        format!("localhost:{listen_port}"),
    ];
    for raw in extra {
        let host = raw.trim();
        if host.is_empty() {
            continue;
        }
        if !out.iter().any(|h| h.eq_ignore_ascii_case(host)) {
            out.push(host.to_string());
        }
        if !authority_has_explicit_port(host) {
            let with_port = format!("{host}:{listen_port}");
            if !out.iter().any(|h| h.eq_ignore_ascii_case(&with_port)) {
                out.push(with_port);
            }
        }
    }
    out
}

/// D29: comma-separated cube `target` ids. Unset or empty keeps fan-out/chasm checks off.
pub fn grain_guard_on(target: &str) -> bool {
    let Some(raw) = grain_guard_raw() else {
        return false;
    };
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .any(|s| s == target)
}

fn grain_guard_raw() -> Option<String> {
    #[cfg(test)]
    {
        if let Some(over) = GRAIN_GUARD_OVERRIDE.with(|slot| slot.borrow().clone()) {
            return over.filter(|s| !s.is_empty());
        }
    }
    env::var("SQL_MCP_GRAIN_GUARD")
        .ok()
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
thread_local! {
    static GRAIN_GUARD_OVERRIDE: std::cell::RefCell<Option<Option<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Forces `SQL_MCP_GRAIN_GUARD` for this thread. `None` turns the guard off.
/// Parallel tests must not use `env::set_var` for this flag.
#[cfg(test)]
pub struct GrainGuardOverride {
    prev: Option<Option<String>>,
}

#[cfg(test)]
impl GrainGuardOverride {
    pub fn set(value: Option<&str>) -> Self {
        let prev = GRAIN_GUARD_OVERRIDE.with(|slot| slot.replace(Some(value.map(str::to_string))));
        Self { prev }
    }
}

#[cfg(test)]
impl Drop for GrainGuardOverride {
    fn drop(&mut self) {
        let prev = self.prev.take();
        GRAIN_GUARD_OVERRIDE.with(|slot| *slot.borrow_mut() = prev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn missing_config_names_path_and_hint() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("no-such-config.toml");
        let err = Config::load(&missing).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(missing.to_string_lossy().as_ref()), "{msg}");
        assert!(msg.contains("SQL_MCP_CONFIG"), "{msg}");
        assert!(msg.contains("--help"), "{msg}");
    }

    #[test]
    fn invalid_toml_names_path() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("bad.toml");
        fs::write(&path, "listen = [").unwrap();
        let err = Config::load(&path).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(path.to_string_lossy().as_ref()), "{msg}");
        assert!(msg.contains("invalid config"), "{msg}");
    }

    #[test]
    fn grain_guard_matches_listed_targets_only() {
        let _off = GrainGuardOverride::set(None);
        assert!(!grain_guard_on("dw"));
        drop(_off);
        let _other = GrainGuardOverride::set(Some("other_db"));
        assert!(!grain_guard_on("dw"));
        drop(_other);
        let _listed = GrainGuardOverride::set(Some(" dw , other "));
        assert!(grain_guard_on("dw"));
        assert!(grain_guard_on("other"));
        assert!(!grain_guard_on("other_db"));
    }

    #[test]
    fn target_description_accepts_name_alias() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("cfg.toml");
        fs::write(
            &path,
            r#"
listen = "127.0.0.1:0"
[[targets]]
id = "dw"
name = "legacy display"
engine = "sqlite"
url_env = "SQL_MCP_TARGET_DW_URL"
"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.targets[0].id, "dw");
        assert_eq!(cfg.targets[0].description, "legacy display");
    }

    #[test]
    fn pool_max_defaults_to_five() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("cfg.toml");
        fs::write(&path, "listen = \"127.0.0.1:0\"\n").unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.pool_max, 5);
    }

    #[test]
    fn pool_max_toml_accepted_in_range() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("cfg.toml");
        fs::write(&path, "pool_max = 16\n").unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.pool_max, 16);
    }

    #[test]
    fn pool_max_rejects_below_floor_and_above_cap() {
        assert!(parse_pool_max(4).is_err());
        assert!(parse_pool_max(65).is_err());
        assert_eq!(parse_pool_max(5).unwrap(), 5);
        assert_eq!(parse_pool_max(64).unwrap(), 64);

        let dir = tempdir().unwrap();
        let low = dir.path().join("low.toml");
        fs::write(&low, "pool_max = 4\n").unwrap();
        let err = Config::load(&low).unwrap_err().to_string();
        assert!(err.contains("pool_max"), "{err}");

        let high = dir.path().join("high.toml");
        fs::write(&high, "pool_max = 65\n").unwrap();
        let err = Config::load(&high).unwrap_err().to_string();
        assert!(err.contains("pool_max"), "{err}");
    }

    #[test]
    fn resolve_allowed_hosts_keeps_loopback_only_by_default() {
        let hosts = resolve_allowed_hosts(&[], 8080);
        assert!(hosts.iter().any(|h| h == "127.0.0.1"));
        assert!(hosts.iter().any(|h| h == "localhost"));
        assert!(hosts.iter().any(|h| h == "127.0.0.1:8080"));
        assert!(hosts.iter().any(|h| h == "localhost:8080"));
        assert!(!hosts.iter().any(|h| h.contains("example.com")));
    }

    #[test]
    fn resolve_allowed_hosts_appends_listen_port_when_missing() {
        let hosts = resolve_allowed_hosts(
            &["sql-mcp.example.com".into(), "api.example.com:443".into()],
            8080,
        );
        assert!(hosts.iter().any(|h| h == "sql-mcp.example.com"));
        assert!(hosts.iter().any(|h| h == "sql-mcp.example.com:8080"));
        assert!(hosts.iter().any(|h| h == "api.example.com:443"));
        assert!(!hosts.iter().any(|h| h == "api.example.com:8080"));
        // loopback still present
        assert!(hosts.iter().any(|h| h == "localhost:8080"));
    }

    #[test]
    fn merge_allowed_hosts_csv_dedupes_case_insensitively() {
        let mut hosts = vec!["Host1".into()];
        merge_allowed_hosts_csv(&mut hosts, " host1 , host2 ,, ");
        assert_eq!(hosts, vec!["Host1".to_string(), "host2".to_string()]);
    }

    #[test]
    fn allowed_hosts_toml_loads() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("cfg.toml");
        fs::write(
            &path,
            r#"
listen = "0.0.0.0:8080"
allowed_hosts = ["sql-mcp.svc", "ingress.example.com:443"]
"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(
            cfg.allowed_hosts,
            vec![
                "sql-mcp.svc".to_string(),
                "ingress.example.com:443".to_string()
            ]
        );
        let resolved = cfg.mcp_allowed_hosts(8080);
        assert!(resolved.iter().any(|h| h == "sql-mcp.svc:8080"));
        assert!(resolved.iter().any(|h| h == "ingress.example.com:443"));
    }
}
