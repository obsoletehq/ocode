use std::path::{Path, PathBuf};

use ocode_config::{Config, Dialect, app_data_dir, global_config_path, project_config_path};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ToolProbe {
    pub name: String,
    pub category: String,
    pub found: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderSummary {
    pub name: String,
    pub dialect: String,
    pub base_url: String,
    pub api_key_env: String,
    pub api_key_present: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoleSummary {
    pub name: String,
    pub provider: String,
    pub model: String,
    pub context_window: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigSummary {
    pub global_path: String,
    pub global_exists: bool,
    pub project_path: Option<String>,
    pub project_exists: bool,
    pub app_data_dir: String,
    pub providers: Vec<ProviderSummary>,
    pub roles: Vec<RoleSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MacPermissions {
    pub accessibility: bool,
    pub screen_recording: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub total_ram_mb: u64,
    pub available_ram_mb: u64,
    pub recommended_subagent_slots: u32,
    pub tools: Vec<ToolProbe>,
    pub linkers: Vec<ToolProbe>,
    pub config: ConfigSummary,
    pub macos_permissions: Option<MacPermissions>,
}

pub fn collect(config: &Config, project_root: Option<&Path>) -> DoctorReport {
    let system = sysinfo::System::new_all().ok();
    let cpu_cores = system.as_ref().map_or(1, |s| s.cpus().len().max(1));
    let total_ram_mb = system
        .as_ref()
        .map_or(0, |s| s.total_memory() / (1024 * 1024));
    let available_ram_mb = system
        .as_ref()
        .map_or(0, |s| s.available_memory() / (1024 * 1024));
    let recommended_subagent_slots = recommended_slots(
        cpu_cores,
        available_ram_mb,
        config.subagents.ram_reserve_mb,
        config.subagents.max_parallel_cap,
    );

    let mut tools = Vec::new();
    for (category, candidates) in [
        ("search_text", &config.tools.search_text),
        ("find_files", &config.tools.find_files),
        ("json", &config.tools.json),
        ("awk", &config.tools.awk),
        ("disk_usage", &config.tools.disk_usage),
        ("ast_search", &config.tools.ast_search),
        ("diff", &config.tools.diff),
    ] {
        for candidate in candidates {
            tools.push(probe(category, candidate));
        }
    }
    for (category, candidate) in [
        ("optimization", config.optimization.rtk_bin.as_str()),
        ("vcs", "git"),
        ("github", config.github.cli.as_str()),
        ("snapshot", "repomix"),
        ("render", config.web.moli_bin.as_str()),
        ("render", config.web.blood_bin.as_str()),
        ("render", config.web.curl_bin.as_str()),
    ] {
        tools.push(probe(category, candidate));
    }

    let linkers = ["cc", "clang", "ld", "lld", "mold", "rust-lld"]
        .iter()
        .map(|name| probe("linker", name))
        .collect();

    let global_path = global_config_path();
    let project_path = project_root.map(project_config_path);
    let config_summary = ConfigSummary {
        global_exists: global_path.exists(),
        global_path: global_path.display().to_string(),
        project_exists: project_path.as_ref().is_some_and(|path| path.exists()),
        project_path: project_path.map(|path| path.display().to_string()),
        app_data_dir: app_data_dir().display().to_string(),
        providers: config
            .providers
            .iter()
            .map(|(name, provider)| ProviderSummary {
                name: name.clone(),
                dialect: dialect_name(provider.dialect),
                base_url: provider.base_url.clone(),
                api_key_env: provider.api_key_env.clone(),
                // Keyless providers are not missing anything.
                api_key_present: provider.api_key_env.is_empty()
                    || std::env::var(&provider.api_key_env).is_ok_and(|value| !value.is_empty()),
            })
            .collect(),
        roles: config
            .roles
            .iter()
            .map(|(name, role)| RoleSummary {
                name: name.clone(),
                provider: role.provider.clone(),
                model: role.model.clone(),
                context_window: role.context_window,
            })
            .collect(),
    };

    DoctorReport {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        cpu_cores,
        total_ram_mb,
        available_ram_mb,
        recommended_subagent_slots,
        tools,
        linkers,
        config: config_summary,
        macos_permissions: macos_permissions(),
    }
}

fn dialect_name(dialect: Dialect) -> String {
    match serde_json::to_value(dialect) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{dialect:?}"),
    }
}

pub fn recommended_slots(
    cpu_cores: usize,
    available_ram_mb: u64,
    ram_reserve_mb: u64,
    max_cap: u32,
) -> u32 {
    let by_ram = available_ram_mb.saturating_sub(ram_reserve_mb) / 512;
    let slots = (cpu_cores as u64)
        .min(by_ram)
        .max(1)
        .min(u64::from(max_cap.max(1)));
    slots as u32
}

pub fn render_text(report: &DoctorReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "ocode {} ({} {})\n",
        report.version, report.os, report.arch
    ));
    out.push_str(&format!(
        "cpu: {} cores, ram: {} MB available / {} MB total, subagent slots: {}\n",
        report.cpu_cores,
        report.available_ram_mb,
        report.total_ram_mb,
        report.recommended_subagent_slots
    ));

    out.push_str("\ntools:\n");
    for tool in &report.tools {
        out.push_str(&format!(
            "  {:<12} {:<12} {}\n",
            tool.category,
            tool.name,
            found_label(tool)
        ));
    }
    out.push_str("\nlinkers:\n");
    for linker in &report.linkers {
        out.push_str(&format!("  {:<12} {}\n", linker.name, found_label(linker)));
    }

    out.push_str("\nconfig:\n");
    out.push_str(&format!(
        "  global:  {} ({})\n",
        report.config.global_path,
        if report.config.global_exists {
            "present"
        } else {
            "missing"
        }
    ));
    if let Some(project_path) = &report.config.project_path {
        out.push_str(&format!(
            "  project: {} ({})\n",
            project_path,
            if report.config.project_exists {
                "present"
            } else {
                "missing"
            }
        ));
    }
    out.push_str(&format!("  data:    {}\n", report.config.app_data_dir));

    out.push_str("\nproviders:\n");
    if report.config.providers.is_empty() {
        out.push_str("  none configured\n");
    }
    for provider in &report.config.providers {
        let key = match (provider.api_key_env.as_str(), provider.api_key_present) {
            ("", _) => "key: not needed".to_owned(),
            (name, true) => format!("key {name}: present"),
            (name, false) => format!("key {name}: missing"),
        };
        out.push_str(&format!(
            "  {} ({} {}) {key}\n",
            provider.name, provider.dialect, provider.base_url,
        ));
    }
    out.push_str("\nroles:\n");
    if report.config.roles.is_empty() {
        out.push_str("  none configured\n");
    }
    for role in &report.config.roles {
        out.push_str(&format!(
            "  {} -> {}/{} (context {})\n",
            role.name, role.provider, role.model, role.context_window
        ));
    }

    if let Some(permissions) = &report.macos_permissions {
        out.push_str(&format!(
            "\nmacos permissions: accessibility {}, screen recording {}\n",
            granted(permissions.accessibility),
            granted(permissions.screen_recording)
        ));
    }
    out
}

fn found_label(probe: &ToolProbe) -> String {
    match &probe.found {
        Some(path) => path.clone(),
        None => "not found".to_owned(),
    }
}

fn granted(value: bool) -> &'static str {
    if value { "granted" } else { "missing" }
}

fn probe(category: &str, name: &str) -> ToolProbe {
    ToolProbe {
        name: name.to_owned(),
        category: category.to_owned(),
        found: find_in_path(name).map(|path| path.display().to_string()),
    }
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(target_os = "windows")]
        for suffix in ["exe", "cmd", "bat"] {
            let candidate = dir.join(format!("{name}.{suffix}"));
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(target_os = "macos")]
fn macos_permissions() -> Option<MacPermissions> {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }
    // SAFETY: both functions take no arguments and only query the process TCC state.
    let (accessibility, screen_recording) =
        unsafe { (AXIsProcessTrusted(), CGPreflightScreenCaptureAccess()) };
    Some(MacPermissions {
        accessibility,
        screen_recording,
    })
}

#[cfg(not(target_os = "macos"))]
fn macos_permissions() -> Option<MacPermissions> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_clamped_between_one_and_cap() {
        assert_eq!(recommended_slots(8, 16_384, 2048, 12), 8);
        assert_eq!(recommended_slots(32, 16_384, 2048, 12), 12);
        assert_eq!(recommended_slots(8, 1024, 2048, 12), 1);
        assert_eq!(recommended_slots(0, 0, 2048, 12), 1);
    }

    #[test]
    fn report_renders_tools_and_config() {
        let config = Config::default();
        let report = collect(&config, None);
        let text = render_text(&report);
        assert!(text.contains("tools:"));
        assert!(text.contains("rtk"));
        assert!(text.contains("config:"));
        assert!(text.contains("providers:"));
    }

    #[test]
    fn keyless_provider_is_not_reported_as_missing_a_key() {
        let mut config = Config::default();
        config.providers.insert(
            "local".into(),
            ocode_config::ProviderConfig {
                base_url: "http://localhost:1234/v1".into(),
                ..Default::default()
            },
        );
        let text = render_text(&collect(&config, None));
        assert!(
            text.contains("local (openai http://localhost:1234/v1) key: not needed"),
            "{text}"
        );
    }
}
