use crate::db::{Database, Provider};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThirdPartyConfig {
    pub endpoint: String,
    pub auth_token: Option<String>,
    pub suggested_name: String,
    pub protocol: String,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterceptorInfo {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub config_path: String,
    pub is_intercepted: bool,
    pub backup_path: Option<String>,
    pub original_endpoint: Option<String>,
    pub conflict: Option<String>,
    pub third_party: Option<ThirdPartyConfig>,
    #[serde(default)]
    pub is_overwritten: bool,
    pub model: Option<String>,
}

pub struct InterceptorManager {
    db: Database,
    gateway_url: String,
}

impl InterceptorManager {
    pub fn new(db: Database, port: u16) -> Self {
        Self {
            db,
            gateway_url: format!("http://127.0.0.1:{}", port),
        }
    }

    /// 识别 URL 是否指向 Pivot 本地网关端口范围 (16888..=16899)
    pub fn is_pivot_local_endpoint(url: &str) -> bool {
        let lower = url.trim().trim_end_matches('/').to_lowercase();
        let rest = if let Some(r) = lower.strip_prefix("http://127.0.0.1:") {
            r
        } else if let Some(r) = lower.strip_prefix("http://localhost:") {
            r
        } else {
            return false;
        };
        let port_str: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(port) = port_str.parse::<u16>() {
            (16888..=16899).contains(&port)
        } else {
            false
        }
    }

    fn contains_pivot_local_endpoint(content: &str) -> bool {
        let lower = content.to_lowercase();
        for prefix in ["http://127.0.0.1:", "http://localhost:"] {
            let mut search_from = 0;
            while let Some(pos) = lower[search_from..].find(prefix) {
                let after = &lower[search_from + pos + prefix.len()..];
                let port_str: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(port) = port_str.parse::<u16>() {
                    if (16888..=16899).contains(&port) {
                        return true;
                    }
                }
                search_from += pos + prefix.len();
            }
        }
        false
    }

    /// 安全解析 JSON/JSONC（保留字符串字面量内的 `//` / `/* */`，剥离字符串外注释与尾随逗号）；
    /// 若剥离后仍无法解析则显式返回 Err，绝不静默清空用户配置。
    pub fn parse_jsonc_preserving_safety(raw: &str) -> Result<Value, String> {
        if raw.trim().is_empty() {
            return Ok(json!({}));
        }
        if let Ok(v) = serde_json::from_str::<Value>(raw) {
            return Ok(v);
        }

        // 第一遍：剥离字符串外部的 `//` 单行注释与 `/* ... */` 块注释
        let chars: Vec<char> = raw.chars().collect();
        let mut no_comments = String::with_capacity(raw.len());
        let mut i = 0;
        let mut in_string = false;
        let mut escaped = false;

        while i < chars.len() {
            let ch = chars[i];
            if in_string {
                no_comments.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }

            if ch == '"' {
                in_string = true;
                no_comments.push(ch);
                i += 1;
                continue;
            }

            if ch == '/' && i + 1 < chars.len() {
                let next = chars[i + 1];
                if next == '/' {
                    i += 2;
                    while i < chars.len() && chars[i] != '\n' {
                        i += 1;
                    }
                    continue;
                }
                if next == '*' {
                    i += 2;
                    while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                        if chars[i] == '\n' {
                            no_comments.push('\n');
                        }
                        i += 1;
                    }
                    if i + 1 < chars.len() {
                        i += 2;
                    } else {
                        i = chars.len();
                    }
                    continue;
                }
            }

            no_comments.push(ch);
            i += 1;
        }

        // 第二遍：剥离字符串外部在 `}` 或 `]` 之前的尾随逗号
        let nc_chars: Vec<char> = no_comments.chars().collect();
        let mut cleaned = String::with_capacity(no_comments.len());
        in_string = false;
        escaped = false;
        let mut j = 0;
        while j < nc_chars.len() {
            let ch = nc_chars[j];
            if in_string {
                cleaned.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
                j += 1;
                continue;
            }
            if ch == '"' {
                in_string = true;
                cleaned.push(ch);
                j += 1;
                continue;
            }
            if ch == ',' {
                let mut k = j + 1;
                while k < nc_chars.len() && nc_chars[k].is_whitespace() {
                    k += 1;
                }
                if k < nc_chars.len() && (nc_chars[k] == '}' || nc_chars[k] == ']') {
                    j += 1;
                    continue;
                }
            }
            cleaned.push(ch);
            j += 1;
        }

        serde_json::from_str::<Value>(&cleaned).map_err(|e| {
            format!(
                "配置文件包含无法解析的 JSON/JSONC 语法，为保护现有配置已中止写入: {}",
                e
            )
        })
    }

    fn home_dir() -> Option<PathBuf> {
        dirs::home_dir()
    }

    /// Check if CLI binary exists in PATH
    fn is_binary_installed(bin_name: &str) -> bool {
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let bin_path = dir.join(bin_name);
                if bin_path.is_file() {
                    return true;
                }
            }
        }
        false
    }

    /// Detect status for all supported tools
    pub fn get_all_status(&self) -> Vec<InterceptorInfo> {
        vec![
            self.get_claude_code_status(),
            self.get_codex_status(),
            self.get_gemini_cli_status(),
            self.get_pi_status(),
            self.get_opencode_status(),
        ]
    }

    /// Extract full third-party configuration (endpoint, auth token, suggested name, protocol, models)
    pub fn get_third_party_config(&self, tool_id: &str) -> Option<ThirdPartyConfig> {
        match tool_id {
            "claude_code" => {
                let mut ep_opt = None;
                let mut token = None;
                let mut configured_models = Vec::new();

                // 1. 优先检查 ~/.claude/settings.json (现代 Claude Code 全局配置)
                let settings_path = Self::claude_settings_path();
                if settings_path.exists() {
                    if let Ok(content) = fs::read_to_string(&settings_path) {
                        if let Ok(v) = Self::parse_jsonc_preserving_safety(&content) {
                            if let Some(env_obj) = v.get("env").and_then(|e| e.as_object()) {
                                if let Some(url) = env_obj.get("ANTHROPIC_BASE_URL").and_then(|u| u.as_str()) {
                                    if !url.contains(&self.gateway_url) && !Self::is_pivot_local_endpoint(url) {
                                        ep_opt = Some(url.to_string());
                                    }
                                }
                                if ep_opt.is_some() {
                                    token = env_obj
                                        .get("ANTHROPIC_AUTH_TOKEN")
                                        .or_else(|| env_obj.get("ANTHROPIC_API_KEY"))
                                        .and_then(|t| t.as_str())
                                        .map(|s| s.to_string());

                                    // 提取用户真实配置的模型
                                    for (k, val) in env_obj {
                                        if (k.contains("MODEL") || k == "model")
                                            && !k.contains("HEADER")
                                            && !k.contains("EXPORTER")
                                            && !k.contains("EFFORT")
                                        {
                                            if let Some(m) = val.as_str() {
                                                let clean = m.split('[').next().unwrap_or(m).trim();
                                                if !clean.is_empty() && !configured_models.contains(&clean.to_string()) {
                                                    configured_models.push(clean.to_string());
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if ep_opt.is_none() {
                                if let Some(url) = v.get("anthropicBaseUrl").and_then(|u| u.as_str()) {
                                    if !url.contains(&self.gateway_url) && !Self::is_pivot_local_endpoint(url) {
                                        ep_opt = Some(url.to_string());
                                    }
                                }
                            }
                        }
                    }
                }

                // 2. 检查 ~/.claude.json
                if ep_opt.is_none() {
                    let config_path = Self::claude_config_path();
                    if config_path.exists() {
                        if let Ok(content) = fs::read_to_string(&config_path) {
                            if let Ok(v) = Self::parse_jsonc_preserving_safety(&content) {
                                let url = v
                                    .get("anthropicBaseUrl")
                                    .and_then(|u| u.as_str())
                                    .or_else(|| {
                                        v.get("env")
                                            .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
                                            .and_then(|u| u.as_str())
                                    });
                                if let Some(u) = url {
                                    if !u.contains(&self.gateway_url) && !Self::is_pivot_local_endpoint(u) {
                                        ep_opt = Some(u.to_string());
                                        if token.is_none() {
                                            token = v
                                                .get("primaryApiKey")
                                                .or_else(|| v.get("apiKey"))
                                                .and_then(|t| t.as_str())
                                                .map(|s| s.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let raw_ep = ep_opt?;
                let clean_ep = raw_ep.trim().trim_end_matches('/').to_string();
                if clean_ep.is_empty()
                    || clean_ep == "https://api.anthropic.com"
                    || Self::is_pivot_local_endpoint(&clean_ep)
                {
                    return None;
                }

                let name = if clean_ep.contains("127.0.0.1") || clean_ep.contains("localhost") {
                    let port = clean_ep.rsplit(':').next().unwrap_or("代理");
                    format!("本地代理 ({})", port)
                } else {
                    let host = clean_ep
                        .trim_start_matches("http://")
                        .trim_start_matches("https://")
                        .split('/')
                        .next()
                        .unwrap_or("代理");
                    format!("第三方服务 ({})", host)
                };

                let models = if !configured_models.is_empty() {
                    configured_models
                } else {
                    vec![
                        "claude-3-5-sonnet-20241022".to_string(),
                        "claude-3-7-sonnet-20250219".to_string(),
                        "claude-3-opus-20240229".to_string(),
                        "claude-3-5-haiku-20241022".to_string(),
                    ]
                };

                Some(ThirdPartyConfig {
                    endpoint: clean_ep,
                    auth_token: token,
                    suggested_name: name,
                    protocol: "anthropic".to_string(),
                    models,
                })
            }
            "codex_cli" => {
                let config_path = Self::codex_config_path();
                if !config_path.exists() {
                    return None;
                }
                let content = fs::read_to_string(&config_path).ok()?;
                if content.contains(&self.gateway_url) {
                    return None;
                }
                let doc = toml::from_str::<toml::Value>(&content).ok()?;
                let current_provider = doc
                    .get("model_provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("custom");

                let mut token = None;
                let ep = if let Some(p) = doc
                    .get("model_providers")
                    .and_then(|mp| mp.get(current_provider))
                {
                    token = p
                        .get("experimental_bearer_token")
                        .or_else(|| p.get("api_key"))
                        .and_then(|k| k.as_str())
                        .map(|s| s.to_string());
                    p.get("base_url").and_then(|u| u.as_str())
                } else {
                    doc.get("base_url").and_then(|u| u.as_str())
                }?;

                let clean_ep = ep.trim().trim_end_matches('/').to_string();
                if clean_ep.is_empty()
                    || clean_ep == "https://api.openai.com"
                    || clean_ep == "https://api.openai.com/v1"
                    || clean_ep.contains(&self.gateway_url)
                    || Self::is_pivot_local_endpoint(&clean_ep)
                {
                    return None;
                }

                let name = if clean_ep.contains("127.0.0.1") || clean_ep.contains("localhost") {
                    let port = clean_ep.rsplit(':').next().unwrap_or("代理");
                    format!("本地代理 ({})", port)
                } else {
                    let host = clean_ep
                        .trim_start_matches("http://")
                        .trim_start_matches("https://")
                        .split('/')
                        .next()
                        .unwrap_or("代理");
                    format!("Codex 渠道 ({})", host)
                };

                let models = if let Some(m) = doc.get("model").and_then(|m| m.as_str()) {
                    let clean = m.trim();
                    if !clean.is_empty() {
                        vec![clean.to_string()]
                    } else {
                        vec![
                            "gpt-4o".to_string(),
                            "gpt-4o-mini".to_string(),
                            "o1".to_string(),
                            "o3-mini".to_string(),
                        ]
                    }
                } else {
                    vec![
                        "gpt-4o".to_string(),
                        "gpt-4o-mini".to_string(),
                        "o1".to_string(),
                        "o3-mini".to_string(),
                    ]
                };

                Some(ThirdPartyConfig {
                    endpoint: clean_ep,
                    auth_token: token,
                    suggested_name: name,
                    protocol: "openai".to_string(),
                    models,
                })
            }
            "gemini_cli" => {
                let mut ep_opt = None;
                let mut token = None;

                let env_path = Self::gemini_env_path();
                if env_path.exists() {
                    if let Ok(content) = fs::read_to_string(&env_path) {
                        if !content.contains(&self.gateway_url) {
                            for line in content.lines() {
                                let trimmed = line.trim();
                                if let Some(stripped) = trimmed.strip_prefix("GOOGLE_GEMINI_BASE_URL=") {
                                    ep_opt = Some(stripped.trim().trim_matches('"').trim_matches('\'').to_string());
                                } else if let Some(stripped) = trimmed.strip_prefix("GEMINI_BASE_URL=") {
                                    if ep_opt.is_none() {
                                        ep_opt = Some(stripped.trim().trim_matches('"').trim_matches('\'').to_string());
                                    }
                                } else if let Some(stripped) = trimmed.strip_prefix("GEMINI_API_KEY=") {
                                    token = Some(stripped.trim().trim_matches('"').trim_matches('\'').to_string());
                                }
                            }
                        }
                    }
                }

                if ep_opt.is_none() {
                    let config_path = Self::gemini_config_path();
                    if config_path.exists() {
                        if let Ok(content) = fs::read_to_string(&config_path) {
                            if let Ok(v) = Self::parse_jsonc_preserving_safety(&content) {
                                if let Some(url) = v.get("baseUrl").and_then(|u| u.as_str()) {
                                    if !url.contains(&self.gateway_url) && !Self::is_pivot_local_endpoint(url) {
                                        ep_opt = Some(url.to_string());
                                    }
                                }
                            }
                        }
                    }
                }

                let raw_ep = ep_opt?;
                let clean_ep = raw_ep.trim().trim_end_matches('/').to_string();
                if clean_ep.is_empty()
                    || clean_ep.contains("googleapis.com")
                    || clean_ep.contains(&self.gateway_url)
                    || Self::is_pivot_local_endpoint(&clean_ep)
                {
                    return None;
                }

                let name = if clean_ep.contains("127.0.0.1") || clean_ep.contains("localhost") {
                    let port = clean_ep.rsplit(':').next().unwrap_or("代理");
                    format!("本地 Gemini 代理 ({})", port)
                } else {
                    let host = clean_ep
                        .trim_start_matches("http://")
                        .trim_start_matches("https://")
                        .split('/')
                        .next()
                        .unwrap_or("代理");
                    format!("Gemini 渠道 ({})", host)
                };

                Some(ThirdPartyConfig {
                    endpoint: clean_ep,
                    auth_token: token,
                    suggested_name: name,
                    protocol: "gemini".to_string(),
                    models: vec!["gemini-2.0-flash".to_string(), "gemini-2.5-pro".to_string()],
                })
            }
            "pi" => {
                let models_path = Self::pi_models_path();
                if !models_path.exists() {
                    return None;
                }
                let content = fs::read_to_string(&models_path).ok()?;
                let val = Self::parse_jsonc_preserving_safety(&content).ok()?;
                let providers_obj = val.get("providers").and_then(|p| p.as_object())?;

                for (p_id, p_val) in providers_obj {
                    if p_id == "pivot" {
                        continue;
                    }
                    let ep = p_val.get("baseUrl").and_then(|u| u.as_str())?;
                    let clean_ep = ep.trim().trim_end_matches('/').to_string();
                    if clean_ep.is_empty()
                        || clean_ep.contains(&self.gateway_url)
                        || Self::is_pivot_local_endpoint(&clean_ep)
                    {
                        continue;
                    }

                    let token = p_val
                        .get("apiKey")
                        .and_then(|k| k.as_str())
                        .map(|s| s.to_string());
                    let api = p_val
                        .get("api")
                        .and_then(|a| a.as_str())
                        .unwrap_or("openai-completions");
                    let protocol = if api == "anthropic-messages" {
                        "anthropic".to_string()
                    } else {
                        "openai".to_string()
                    };

                    let host = if clean_ep.contains("127.0.0.1") || clean_ep.contains("localhost") {
                        let port = clean_ep.rsplit(':').next().unwrap_or("代理");
                        format!("本地代理 ({})", port)
                    } else {
                        let h = clean_ep
                            .trim_start_matches("http://")
                            .trim_start_matches("https://")
                            .split('/')
                            .next()
                            .unwrap_or(p_id);
                        format!("Pi 渠道 ({})", h)
                    };

                    let mut models = Vec::new();
                    if let Some(m_arr) = p_val.get("models").and_then(|m| m.as_array()) {
                        for item in m_arr {
                            if let Some(mid) = item.get("id").and_then(|i| i.as_str()) {
                                models.push(mid.to_string());
                            }
                        }
                    }
                    if models.is_empty() {
                        models = vec!["gpt-4o".to_string(), "claude-3-7-sonnet".to_string()];
                    }

                    return Some(ThirdPartyConfig {
                        endpoint: clean_ep,
                        auth_token: token,
                        suggested_name: host,
                        protocol,
                        models,
                    });
                }
                None
            }
            "opencode" => {
                let config_path = Self::opencode_config_path();
                let auth_path = Self::opencode_auth_path();

                let mut ep_opt = None;
                let mut token_opt = None;
                let mut configured_models = Vec::new();

                if config_path.exists() {
                    if let Ok(content) = fs::read_to_string(&config_path) {
                        if let Ok(v) = Self::parse_jsonc_preserving_safety(&content) {
                            if let Some(providers_obj) = v.get("provider").and_then(|p| p.as_object()) {
                                for (p_id, p_val) in providers_obj {
                                    if p_id == "pivot" {
                                        continue;
                                    }
                                    let ep = p_val
                                        .get("settings")
                                        .and_then(|s| s.get("baseURL"))
                                        .or_else(|| p_val.get("baseURL"))
                                        .and_then(|u| u.as_str());
                                    if let Some(endpoint) = ep {
                                        let clean_ep = endpoint.trim().trim_end_matches('/').to_string();
                                        if !clean_ep.is_empty()
                                            && !clean_ep.contains(&self.gateway_url)
                                            && !Self::is_pivot_local_endpoint(&clean_ep)
                                        {
                                            ep_opt = Some(clean_ep);
                                            if let Some(models_obj) = p_val.get("models").and_then(|m| m.as_object()) {
                                                for m_k in models_obj.keys() {
                                                    if !configured_models.contains(m_k) {
                                                        configured_models.push(m_k.clone());
                                                    }
                                                }
                                            }
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if auth_path.exists() {
                    if let Ok(content) = fs::read_to_string(&auth_path) {
                        if let Ok(auth_val) = serde_json::from_str::<Value>(&content) {
                            if let Some(auth_obj) = auth_val.as_object() {
                                for (k, item) in auth_obj {
                                    if k == "pivot" {
                                        continue;
                                    }
                                    if let Some(k_str) = item.get("key").and_then(|s| s.as_str()) {
                                        if !k_str.trim().is_empty() {
                                            token_opt = Some(k_str.trim().to_string());
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(ep) = ep_opt {
                    Some(ThirdPartyConfig {
                        endpoint: ep,
                        auth_token: token_opt,
                        suggested_name: "OpenCode Provider".to_string(),
                        protocol: "openai".to_string(),
                        models: if configured_models.is_empty() {
                            vec!["deepseek-chat".to_string(), "kimi-k1.5".to_string()]
                        } else {
                            configured_models
                        },
                    })
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Extracts the current custom endpoint from the tool's configuration if it points
    /// to a third-party service (i.e. neither official upstream nor this Pivot gateway).
    fn detect_third_party_endpoint(&self, tool_id: &str) -> Option<String> {
        self.get_third_party_config(tool_id).map(|tp| tp.endpoint)
    }

    /// Generate user-facing conflict warning message if a third-party endpoint is detected.
    fn check_third_party_conflict(&self, tool_id: &str, is_overwritten: bool) -> Option<String> {
        let ep = self.detect_third_party_endpoint(tool_id)?;
        if is_overwritten {
            Some(format!(
                "检测到当前配置已被第三方工具覆盖（{}）！为避免持续争夺权限，Pivot 已停止自动覆盖。建议在外部工具中关闭自动同步，然后重新接管或导入为上游服务商。",
                ep
            ))
        } else {
            Some(format!(
                "检测到当前配置了第三方端点（{}）。开启接管将自动备份该配置。若后台运行有其他代理管理工具，建议先关闭其自动同步，避免配置冲突。",
                ep
            ))
        }
    }

    // ================= Claude Code =================

    fn claude_settings_path() -> PathBuf {
        Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".claude")
            .join("settings.json")
    }

    fn claude_settings_backup_path() -> PathBuf {
        let base = Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".claude");
        let new_bak = base.join("settings.json.pivot.bak");
        let legacy_bak = base.join("settings.json.omniswitch.bak");
        if !new_bak.exists() && legacy_bak.exists() {
            legacy_bak
        } else {
            new_bak
        }
    }

    fn claude_config_path() -> PathBuf {
        Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".claude.json")
    }

    fn claude_backup_path() -> PathBuf {
        let base = Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."));
        let new_bak = base.join(".claude.json.pivot.bak");
        let legacy_bak = base.join(".claude.json.omniswitch.bak");
        if !new_bak.exists() && legacy_bak.exists() {
            legacy_bak
        } else {
            new_bak
        }
    }

    pub fn get_effective_tool_model(&self, id: &str) -> Option<String> {
        self.db
            .get_interceptor_model(id)
            .ok()
            .flatten()
            .or_else(|| {
                self.db
                    .get_providers()
                    .ok()
                    .and_then(|providers| resolve_default_tool_model(id, &providers))
            })
    }

    pub fn get_claude_code_status(&self) -> InterceptorInfo {
        let settings_path = Self::claude_settings_path();
        let settings_backup_path = Self::claude_settings_backup_path();
        let config_path = Self::claude_config_path();
        let backup_path = Self::claude_backup_path();

        let installed = Self::is_binary_installed("claude")
            || settings_path.exists()
            || config_path.exists()
            || Self::home_dir()
                .map(|h| h.join(".claude").exists())
                .unwrap_or(false);

        let mut db_is_intercepted = false;
        let mut original_endpoint = None;

        if let Ok(Some((db_intercepted, _, orig_ep))) = self.db.get_interceptor_state("claude_code")
        {
            db_is_intercepted = db_intercepted;
            original_endpoint = orig_ep;
        }

        let mut file_intercepted = false;
        if settings_path.exists() {
            if let Ok(content) = fs::read_to_string(&settings_path) {
                if content.contains(&self.gateway_url)
                    || Self::contains_pivot_local_endpoint(&content)
                {
                    file_intercepted = true;
                }
            }
        }
        if !file_intercepted && config_path.exists() {
            if let Ok(content) = fs::read_to_string(&config_path) {
                if content.contains(&self.gateway_url)
                    || Self::contains_pivot_local_endpoint(&content)
                {
                    file_intercepted = true;
                }
            }
        }

        let is_intercepted = if settings_path.exists() || config_path.exists() {
            file_intercepted
        } else {
            db_is_intercepted
        };

        let is_overwritten = db_is_intercepted && !file_intercepted;

        let effective_config_path = if settings_path.exists() {
            settings_path.to_string_lossy().to_string()
        } else {
            config_path.to_string_lossy().to_string()
        };

        let effective_backup_path = if settings_backup_path.exists() {
            Some(settings_backup_path.to_string_lossy().to_string())
        } else if backup_path.exists() {
            Some(backup_path.to_string_lossy().to_string())
        } else {
            None
        };

        let third_party = self.get_third_party_config("claude_code");
        let original_endpoint = third_party.as_ref().map(|tp| tp.endpoint.clone()).or(original_endpoint);

        InterceptorInfo {
            id: "claude_code".to_string(),
            name: "Claude Code CLI".to_string(),
            installed,
            config_path: effective_config_path,
            is_intercepted,
            backup_path: effective_backup_path,
            original_endpoint,
            conflict: self.check_third_party_conflict("claude_code", is_overwritten),
            third_party,
            is_overwritten,
            model: self.get_effective_tool_model("claude_code"),
        }
    }

    pub fn toggle_claude_code(&self, enable: bool) -> Result<InterceptorInfo, String> {
        let settings_path = Self::claude_settings_path();
        let settings_backup_path = Self::claude_settings_backup_path();
        let config_path = Self::claude_config_path();
        let backup_path = Self::claude_backup_path();

        if enable {
            // 获取之前已保存的 orig_ep，或提取当前配置的第三方端点
            let saved_state = self.db.get_interceptor_state("claude_code").ok().flatten();
            let prev_backup = saved_state
                .as_ref()
                .and_then(|s| s.1.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(b).ok());
            let orig_ep = saved_state
                .as_ref()
                .and_then(|s| s.2.clone())
                .or_else(|| self.detect_third_party_endpoint("claude_code"));

            // 1. 接管 ~/.claude/settings.json (现代 Claude Code 全局官方环境变量配置)
            let mut orig_settings = String::new();
            if settings_path.exists() {
                orig_settings = fs::read_to_string(&settings_path).map_err(|e| e.to_string())?;
            } else if let Some(p) = settings_path.parent() {
                let _ = fs::create_dir_all(p);
            }

            let mut settings_val = Self::parse_jsonc_preserving_safety(&orig_settings)?;
            if !settings_val.is_object() {
                settings_val = json!({});
            }

            // 捕获开启前的原始凭据与模型配置，便于关闭时无痕还原
            let (
                orig_auth_token,
                orig_env_model,
                orig_top_model,
                orig_small_fast_model,
                orig_default_haiku_model,
            ) = if prev_backup.as_ref().and_then(|b| b.get("captured")).and_then(|v| v.as_bool()) == Some(true) {
                (
                    prev_backup.as_ref().and_then(|b| b.get("orig_auth_token")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                    prev_backup.as_ref().and_then(|b| b.get("orig_env_model")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                    prev_backup.as_ref().and_then(|b| b.get("orig_top_model")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                    prev_backup.as_ref().and_then(|b| b.get("orig_small_fast_model")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                    prev_backup.as_ref().and_then(|b| b.get("orig_default_haiku_model")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                )
            } else {
                let env_obj = settings_val.get("env");
                let cur_token = env_obj
                    .and_then(|e| e.get("ANTHROPIC_AUTH_TOKEN"))
                    .and_then(|t| t.as_str())
                    .filter(|s| *s != "pivot")
                    .map(|s| s.to_string());
                let cur_env_model = env_obj
                    .and_then(|e| e.get("ANTHROPIC_MODEL"))
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string());
                let cur_top_model = settings_val
                    .get("model")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string());
                let cur_small_fast = env_obj
                    .and_then(|e| e.get("ANTHROPIC_SMALL_FAST_MODEL"))
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string());
                let cur_default_haiku = env_obj
                    .and_then(|e| e.get("ANTHROPIC_DEFAULT_HAIKU_MODEL"))
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string());
                (
                    cur_token,
                    cur_env_model,
                    cur_top_model,
                    cur_small_fast,
                    cur_default_haiku,
                )
            };

            if !settings_val["env"].is_object() {
                settings_val["env"] = json!({});
            }
            // 仅对 ANTHROPIC_BASE_URL 进行打补丁，其余 permissions / hooks / model / env 完整保留
            settings_val["env"]["ANTHROPIC_BASE_URL"] = json!(self.gateway_url);

            // 确保有有效 token，防止 Claude Code 抛出登录弹窗
            if settings_val["env"]
                .get("ANTHROPIC_AUTH_TOKEN")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .is_empty()
            {
                settings_val["env"]["ANTHROPIC_AUTH_TOKEN"] = json!("pivot");
            }

            // 清理第三方代理遗留的默认模型重定向环境变量，使 Claude Code 的请求正常流转到 Pivot 的 Agent 槽位与动态路由
            if let Some(env_obj) = settings_val["env"].as_object_mut() {
                env_obj.remove("ANTHROPIC_DEFAULT_HAIKU_MODEL");
                env_obj.remove("ANTHROPIC_DEFAULT_OPUS_MODEL");
                env_obj.remove("ANTHROPIC_DEFAULT_SONNET_MODEL");
                env_obj.remove("ANTHROPIC_SMALL_FAST_MODEL");
            }

            // 同步生成并注入 modelPicker，使得 Claude Code 的 /model 能够原生列出所有启用的服务商模型
            if let Ok(providers) = self.db.get_providers() {
                let picker = generate_claude_model_picker(&providers);
                settings_val["modelPicker"] = picker;
            }

            let selected_model = self.get_effective_tool_model("claude_code");
            apply_claude_selected_model(&mut settings_val, selected_model.as_deref());

            if let Ok(new_settings) = serde_json::to_string_pretty(&settings_val) {
                atomic_write(&settings_path, &new_settings).map_err(|e| e.to_string())?;
            }

            // 2. 同步微创接管 ~/.claude.json (如果文件存在)
            if config_path.exists() {
                let orig_config = fs::read_to_string(&config_path).map_err(|e| e.to_string())?;
                let mut config_val = Self::parse_jsonc_preserving_safety(&orig_config)?;
                config_val["anthropicBaseUrl"] = json!(self.gateway_url);
                if let Some(env_obj) = config_val.get_mut("env").and_then(|e| e.as_object_mut()) {
                    env_obj.insert("ANTHROPIC_BASE_URL".to_string(), json!(self.gateway_url));
                }
                if let Ok(new_config) = serde_json::to_string_pretty(&config_val) {
                    let _ = atomic_write(&config_path, &new_config);
                }
            }

            // 清理旧版全量备份文件，避免日后污染
            let _ = fs::remove_file(&settings_backup_path);
            let _ = fs::remove_file(&backup_path);

            let backup_info = json!({
                "captured": true,
                "orig_auth_token": orig_auth_token,
                "orig_env_model": orig_env_model,
                "orig_top_model": orig_top_model,
                "orig_small_fast_model": orig_small_fast_model,
                "orig_default_haiku_model": orig_default_haiku_model,
            });
            let _ = self.db.save_interceptor_state(
                "claude_code",
                true,
                Some(&backup_info.to_string()),
                orig_ep.as_deref(),
            );
        } else {
            let saved_state = self.db.get_interceptor_state("claude_code").ok().flatten();
            let orig_ep = saved_state.as_ref().and_then(|s| s.2.clone());
            let backup_val = saved_state
                .as_ref()
                .and_then(|s| s.1.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(b).ok());

            // 方案 B：微创增量还原 ~/.claude/settings.json
            // 重新读取磁盘当前最新内容，绝不覆盖回滚用户在接管期间新授权的命令、hooks 或修改的配置
            if settings_path.exists() {
                if let Ok(content) = fs::read_to_string(&settings_path) {
                    if let Ok(mut v) = Self::parse_jsonc_preserving_safety(&content) {
                        if let Some(obj) = v.as_object_mut() {
                            obj.remove("anthropicBaseUrl");
                            obj.remove("modelPicker");
                            if let Some(ref b) = backup_val {
                                if let Some(orig_tm) = b.get("orig_top_model").and_then(|m| m.as_str()) {
                                    obj.insert("model".to_string(), json!(orig_tm));
                                } else {
                                    obj.remove("model");
                                }
                            }
                            if let Some(env_obj) =
                                obj.get_mut("env").and_then(|e| e.as_object_mut())
                            {
                                if let Some(ref ep) = orig_ep
                                    .as_deref()
                                    .filter(|s| !s.is_empty() && !s.contains(&self.gateway_url) && !Self::is_pivot_local_endpoint(s))
                                {
                                    env_obj.insert("ANTHROPIC_BASE_URL".to_string(), json!(ep));
                                } else {
                                    env_obj.remove("ANTHROPIC_BASE_URL");
                                }

                                if env_obj.get("ANTHROPIC_AUTH_TOKEN").and_then(|t| t.as_str()) == Some("pivot") {
                                    if let Some(orig_tok) = backup_val
                                        .as_ref()
                                        .and_then(|b| b.get("orig_auth_token"))
                                        .and_then(|t| t.as_str())
                                    {
                                        env_obj.insert("ANTHROPIC_AUTH_TOKEN".to_string(), json!(orig_tok));
                                    } else {
                                        env_obj.remove("ANTHROPIC_AUTH_TOKEN");
                                    }
                                }

                                if let Some(ref b) = backup_val {
                                    for (backup_key, env_key) in [
                                        ("orig_env_model", "ANTHROPIC_MODEL"),
                                        ("orig_small_fast_model", "ANTHROPIC_SMALL_FAST_MODEL"),
                                        ("orig_default_haiku_model", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
                                    ] {
                                        if let Some(orig_val) = b.get(backup_key).and_then(|m| m.as_str()) {
                                            env_obj.insert(env_key.to_string(), json!(orig_val));
                                        } else {
                                            env_obj.remove(env_key);
                                        }
                                    }
                                }
                            }
                        }
                        if let Ok(updated) = serde_json::to_string_pretty(&v) {
                            let _ = atomic_write(&settings_path, &updated);
                        }
                    }
                }
            }

            // 同样微创还原 ~/.claude.json
            if config_path.exists() {
                if let Ok(content) = fs::read_to_string(&config_path) {
                    if let Ok(mut v) = Self::parse_jsonc_preserving_safety(&content) {
                        if let Some(obj) = v.as_object_mut() {
                            let has_env = obj.get("env").and_then(|e| e.as_object()).is_some();
                            if !has_env {
                                if let Some(ref ep) = orig_ep
                                    .as_deref()
                                    .filter(|s| !s.is_empty() && !s.contains(&self.gateway_url) && !Self::is_pivot_local_endpoint(s))
                                {
                                    obj.insert("anthropicBaseUrl".to_string(), json!(ep));
                                } else {
                                    obj.remove("anthropicBaseUrl");
                                }
                            } else {
                                obj.remove("anthropicBaseUrl");
                            }

                            if let Some(env_obj) =
                                obj.get_mut("env").and_then(|e| e.as_object_mut())
                            {
                                if let Some(ref ep) = orig_ep
                                    .as_deref()
                                    .filter(|s| !s.is_empty() && !s.contains(&self.gateway_url) && !Self::is_pivot_local_endpoint(s))
                                {
                                    env_obj.insert("ANTHROPIC_BASE_URL".to_string(), json!(ep));
                                } else {
                                    env_obj.remove("ANTHROPIC_BASE_URL");
                                }
                            }
                        }
                        if let Ok(updated) = serde_json::to_string_pretty(&v) {
                            let _ = atomic_write(&config_path, &updated);
                        }
                    }
                }
            }

            let _ = fs::remove_file(&settings_backup_path);
            let _ = fs::remove_file(&backup_path);

            let _ = self
                .db
                .save_interceptor_state("claude_code", false, None, None);
        }

        Ok(self.get_claude_code_status())
    }

    fn do_sync_claude_settings(&self) -> Result<(), String> {
        let settings_path = Self::claude_settings_path();
        if settings_path.exists() {
            let content = fs::read_to_string(&settings_path).map_err(|e| e.to_string())?;
            let mut v = Self::parse_jsonc_preserving_safety(&content)?;
            if v.is_object() {
                if !v["env"].is_object() {
                    v["env"] = json!({});
                }
                v["env"]["ANTHROPIC_BASE_URL"] = json!(self.gateway_url);

                let providers = self.db.get_providers().map_err(|e| e.to_string())?;
                v["modelPicker"] = generate_claude_model_picker(&providers);
                if let Some(env_obj) = v.get_mut("env").and_then(|e| e.as_object_mut()) {
                    env_obj.remove("ANTHROPIC_DEFAULT_HAIKU_MODEL");
                    env_obj.remove("ANTHROPIC_DEFAULT_OPUS_MODEL");
                    env_obj.remove("ANTHROPIC_DEFAULT_SONNET_MODEL");
                    env_obj.remove("ANTHROPIC_SMALL_FAST_MODEL");
                }
                let selected_model = self.get_effective_tool_model("claude_code");
                apply_claude_selected_model(&mut v, selected_model.as_deref());
                if let Ok(updated) = serde_json::to_string_pretty(&v) {
                    atomic_write(&settings_path, &updated).map_err(|e| e.to_string())?;
                }
            }
        }

        let config_path = Self::claude_config_path();
        if config_path.exists() {
            if let Ok(content) = fs::read_to_string(&config_path) {
                if Self::contains_pivot_local_endpoint(&content) {
                    if let Ok(mut cv) = Self::parse_jsonc_preserving_safety(&content) {
                        cv["anthropicBaseUrl"] = json!(self.gateway_url);
                        if let Some(env_obj) = cv.get_mut("env").and_then(|e| e.as_object_mut()) {
                            env_obj.insert("ANTHROPIC_BASE_URL".to_string(), json!(self.gateway_url));
                        }
                        if let Ok(updated) = serde_json::to_string_pretty(&cv) {
                            let _ = atomic_write(&config_path, &updated);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn sync_claude_settings_if_intercepted(&self) -> Result<(), String> {
        let status = self.get_claude_code_status();
        if status.is_intercepted {
            self.do_sync_claude_settings()?;
        }
        Ok(())
    }

    // ================= Codex CLI =================

    fn codex_config_path() -> PathBuf {
        Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".codex")
            .join("config.toml")
    }

    fn codex_backup_path() -> PathBuf {
        let base = Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".codex");
        let new_bak = base.join("config.toml.pivot.bak");
        let legacy_bak = base.join("config.toml.omniswitch.bak");
        if !new_bak.exists() && legacy_bak.exists() {
            legacy_bak
        } else {
            new_bak
        }
    }

    pub fn get_codex_status(&self) -> InterceptorInfo {
        let config_path = Self::codex_config_path();
        let backup_path = Self::codex_backup_path();
        let installed = Self::is_binary_installed("codex")
            || config_path.exists()
            || Self::home_dir()
                .map(|h| h.join(".codex").exists())
                .unwrap_or(false);

        let mut db_is_intercepted = false;
        let mut original_endpoint = None;

        if let Ok(Some((db_intercepted, _, orig_ep))) = self.db.get_interceptor_state("codex_cli") {
            db_is_intercepted = db_intercepted;
            original_endpoint = orig_ep;
        }

        let mut file_intercepted = false;
        if config_path.exists() {
            if let Ok(content) = fs::read_to_string(&config_path) {
                let target_endpoint = format!("{}/v1", self.gateway_url);
                if content.contains(&self.gateway_url)
                    || content.contains(&target_endpoint)
                    || Self::contains_pivot_local_endpoint(&content)
                {
                    file_intercepted = true;
                }
            }
        }

        let is_intercepted = if config_path.exists() {
            file_intercepted
        } else {
            db_is_intercepted
        };

        let is_overwritten = db_is_intercepted && !file_intercepted;

        let third_party = self.get_third_party_config("codex_cli");
        let original_endpoint = third_party.as_ref().map(|tp| tp.endpoint.clone()).or(original_endpoint);

        InterceptorInfo {
            id: "codex_cli".to_string(),
            name: "OpenAI Codex CLI".to_string(),
            installed,
            config_path: config_path.to_string_lossy().to_string(),
            is_intercepted,
            backup_path: if backup_path.exists() {
                Some(backup_path.to_string_lossy().to_string())
            } else {
                None
            },
            original_endpoint,
            conflict: self.check_third_party_conflict("codex_cli", is_overwritten),
            third_party,
            is_overwritten,
            model: self.get_effective_tool_model("codex_cli"),
        }
    }

    pub const CODEX_CATALOG_FILENAME: &'static str = "pivot-model-catalog.json";

    fn codex_catalog_path() -> PathBuf {
        Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".codex")
            .join(Self::CODEX_CATALOG_FILENAME)
    }

    fn do_sync_codex_catalog(&self) -> Result<(), String> {
        let providers = self.db.get_providers().map_err(|e| e.to_string())?;
        let catalog = generate_codex_catalog_json(&providers);
        let catalog_path = Self::codex_catalog_path();
        if let Ok(catalog_str) = serde_json::to_string_pretty(&catalog) {
            let _ = atomic_write(&catalog_path, &catalog_str);
        }

        let config_path = Self::codex_config_path();
        if config_path.exists() {
            if let Ok(content) = fs::read_to_string(&config_path) {
                let target_endpoint = format!("{}/v1", self.gateway_url);
                let preferred_model = self.get_effective_tool_model("codex_cli");
                if let Ok(updated) = update_codex_config_toml(
                    &content,
                    &target_endpoint,
                    Some(Self::CODEX_CATALOG_FILENAME),
                    preferred_model.as_deref(),
                ) {
                    let _ = atomic_write(&config_path, &updated);
                }
            }
        }

        Ok(())
    }

    pub fn sync_codex_catalog_if_intercepted(&self) -> Result<(), String> {
        let status = self.get_codex_status();
        if status.is_intercepted {
            self.do_sync_codex_catalog()?;
        }
        Ok(())
    }

    pub fn toggle_codex(&self, enable: bool) -> Result<InterceptorInfo, String> {
        let config_path = Self::codex_config_path();
        let backup_path = Self::codex_backup_path();
        let catalog_path = Self::codex_catalog_path();
        let target_endpoint = format!("{}/v1", self.gateway_url);

        if enable {
            let saved_state = self.db.get_interceptor_state("codex_cli").ok().flatten();
            let prev_backup = saved_state
                .as_ref()
                .and_then(|s| s.1.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(b).ok());
            let orig_ep = saved_state
                .as_ref()
                .and_then(|s| s.2.clone())
                .or_else(|| self.detect_third_party_endpoint("codex_cli"));

            let mut original_content = String::new();
            if config_path.exists() {
                original_content = fs::read_to_string(&config_path).unwrap_or_default();
            } else if let Some(p) = config_path.parent() {
                let _ = fs::create_dir_all(p);
            }

            let (orig_model, orig_model_provider) = if prev_backup
                .as_ref()
                .and_then(|b| b.get("captured"))
                .and_then(|v| v.as_bool())
                == Some(true)
            {
                (
                    prev_backup
                        .as_ref()
                        .and_then(|b| b.get("orig_model"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    prev_backup
                        .as_ref()
                        .and_then(|b| b.get("orig_model_provider"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                )
            } else if let Ok(toml::Value::Table(tbl)) = toml::from_str::<toml::Value>(&original_content) {
                let m = tbl
                    .get("model")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let raw_mp = tbl
                    .get("model_provider")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let is_pivot_custom = raw_mp.as_deref() == Some("custom")
                    && tbl
                        .get("model_providers")
                        .and_then(|v| v.get("custom"))
                        .and_then(|v| v.get("name"))
                        .and_then(|v| v.as_str())
                        == Some("Pivot");
                (m, if is_pivot_custom { None } else { raw_mp })
            } else {
                (None, None)
            };

            // 生成并写入 catalog 文件
            let providers = self.db.get_providers().unwrap_or_default();
            let catalog = generate_codex_catalog_json(&providers);
            if let Ok(catalog_str) = serde_json::to_string_pretty(&catalog) {
                let _ = atomic_write(&catalog_path, &catalog_str);
            }

            let preferred_model = self.get_effective_tool_model("codex_cli")
                .or_else(|| {
                    catalog["models"]
                        .as_array()
                        .and_then(|arr| arr.first())
                        .and_then(|m| m["slug"].as_str().map(|s| s.to_string()))
                });

            let new_content = update_codex_config_toml(
                &original_content,
                &target_endpoint,
                Some(Self::CODEX_CATALOG_FILENAME),
                preferred_model.as_deref(),
            )?;
            atomic_write(&config_path, &new_content).map_err(|e| e.to_string())?;

            let _ = fs::remove_file(&backup_path);
            let backup_info = json!({
                "captured": true,
                "orig_model": orig_model,
                "orig_model_provider": orig_model_provider,
            });
            let _ = self.db.save_interceptor_state(
                "codex_cli",
                true,
                Some(&backup_info.to_string()),
                orig_ep.as_deref(),
            );
        } else {
            let saved_state = self.db.get_interceptor_state("codex_cli").ok().flatten();
            let orig_ep = saved_state.as_ref().and_then(|s| s.2.clone());
            let backup_val = saved_state
                .as_ref()
                .and_then(|s| s.1.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(b).ok());
            let orig_model = backup_val
                .as_ref()
                .and_then(|b| b.get("orig_model"))
                .and_then(|v| v.as_str());
            let orig_model_provider = backup_val
                .as_ref()
                .and_then(|b| b.get("orig_model_provider"))
                .and_then(|v| v.as_str());

            // 方案 B：微创增量还原 ~/.codex/config.toml
            if config_path.exists() {
                if let Ok(content) = fs::read_to_string(&config_path) {
                    if let Ok(cleaned) = restore_codex_config_toml_with_backup(
                        &content,
                        orig_ep.as_deref(),
                        Self::CODEX_CATALOG_FILENAME,
                        orig_model,
                        orig_model_provider,
                        backup_val.is_some(),
                    ) {
                        let _ = atomic_write(&config_path, &cleaned);
                    }
                }
            }

            let _ = fs::remove_file(&backup_path);
            if catalog_path.exists() {
                let _ = fs::remove_file(&catalog_path);
            }

            let _ = self
                .db
                .save_interceptor_state("codex_cli", false, None, None);
        }

        Ok(self.get_codex_status())
    }

    // ================= Gemini CLI =================

    fn gemini_config_path() -> PathBuf {
        Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".gemini")
            .join("config.json")
    }

    fn gemini_backup_path() -> PathBuf {
        let base = Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".gemini");
        let new_bak = base.join("config.json.pivot.bak");
        let legacy_bak = base.join("config.json.omniswitch.bak");
        if !new_bak.exists() && legacy_bak.exists() {
            legacy_bak
        } else {
            new_bak
        }
    }

    fn gemini_env_path() -> PathBuf {
        Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".gemini")
            .join(".env")
    }

    fn gemini_env_backup_path() -> PathBuf {
        let base = Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".gemini");
        let new_bak = base.join(".env.pivot.bak");
        let legacy_bak = base.join(".env.omniswitch.bak");
        if !new_bak.exists() && legacy_bak.exists() {
            legacy_bak
        } else {
            new_bak
        }
    }

    pub fn get_gemini_cli_status(&self) -> InterceptorInfo {
        let env_path = Self::gemini_env_path();
        let config_path = Self::gemini_config_path();
        let backup_path = Self::gemini_backup_path();
        let installed = Self::is_binary_installed("gemini")
            || env_path.exists()
            || config_path.exists()
            || Self::home_dir()
                .map(|h| h.join(".gemini").exists())
                .unwrap_or(false);

        let mut db_is_intercepted = false;
        let mut original_endpoint = None;

        if let Ok(Some((db_intercepted, _, orig_ep))) = self.db.get_interceptor_state("gemini_cli")
        {
            db_is_intercepted = db_intercepted;
            original_endpoint = orig_ep;
        }

        let mut file_intercepted = false;
        if env_path.exists() {
            if let Ok(content) = fs::read_to_string(&env_path) {
                if content.contains(&self.gateway_url)
                    || Self::contains_pivot_local_endpoint(&content)
                {
                    file_intercepted = true;
                }
            }
        }
        if !file_intercepted && config_path.exists() {
            if let Ok(content) = fs::read_to_string(&config_path) {
                if content.contains(&self.gateway_url)
                    || Self::contains_pivot_local_endpoint(&content)
                {
                    file_intercepted = true;
                }
            }
        }

        let is_intercepted = if env_path.exists() || config_path.exists() {
            file_intercepted
        } else {
            db_is_intercepted
        };

        let is_overwritten = db_is_intercepted && !file_intercepted;

        let third_party = self.get_third_party_config("gemini_cli");
        let original_endpoint = third_party.as_ref().map(|tp| tp.endpoint.clone()).or(original_endpoint);

        InterceptorInfo {
            id: "gemini_cli".to_string(),
            name: "Gemini CLI".to_string(),
            installed,
            config_path: if env_path.exists() {
                env_path.to_string_lossy().to_string()
            } else {
                config_path.to_string_lossy().to_string()
            },
            is_intercepted,
            backup_path: if backup_path.exists() {
                Some(backup_path.to_string_lossy().to_string())
            } else {
                None
            },
            original_endpoint,
            conflict: self.check_third_party_conflict("gemini_cli", is_overwritten),
            third_party,
            is_overwritten,
            model: self.get_effective_tool_model("gemini_cli"),
        }
    }

    pub fn toggle_gemini_cli(&self, enable: bool) -> Result<InterceptorInfo, String> {
        let config_path = Self::gemini_config_path();
        let backup_path = Self::gemini_backup_path();
        let env_path = Self::gemini_env_path();
        let env_backup_path = Self::gemini_env_backup_path();

        if enable {
            let saved_state = self.db.get_interceptor_state("gemini_cli").ok().flatten();
            let prev_backup = saved_state
                .as_ref()
                .and_then(|s| s.1.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(b).ok());
            let orig_ep = saved_state
                .as_ref()
                .and_then(|s| s.2.clone())
                .or_else(|| self.detect_third_party_endpoint("gemini_cli"));

            // 1. 接管 ~/.gemini/.env (Gemini CLI 官方真实环境变量文件)
            let mut orig_env = String::new();
            if env_path.exists() {
                orig_env = fs::read_to_string(&env_path).unwrap_or_default();
            } else if let Some(p) = env_path.parent() {
                let _ = fs::create_dir_all(p);
            }

            let orig_env_model = if prev_backup.as_ref().and_then(|b| b.get("captured")).and_then(|v| v.as_bool()) == Some(true) {
                prev_backup.as_ref().and_then(|b| b.get("orig_env_model")).and_then(|v| v.as_str()).map(|s| s.to_string())
            } else {
                orig_env.lines().find_map(|line| {
                    line.trim()
                        .strip_prefix("GEMINI_MODEL=")
                        .map(|v| v.trim().trim_matches('"').trim_matches('\'').to_string())
                        .filter(|s| !s.is_empty())
                })
            };

            let selected_model = self.get_effective_tool_model("gemini_cli");
            let new_env = update_gemini_env_with_model(&orig_env, &self.gateway_url, selected_model.as_deref());
            let _ = atomic_write(&env_path, &new_env);

            // 2. 同时维护 config.json (兼容旧配置和测试用例)
            let mut parsed: Value = json!({});
            if config_path.exists() {
                let original_content = fs::read_to_string(&config_path).map_err(|e| e.to_string())?;
                parsed = Self::parse_jsonc_preserving_safety(&original_content)?;
            } else if let Some(p) = config_path.parent() {
                let _ = fs::create_dir_all(p);
            }
            let orig_json_model = if prev_backup.as_ref().and_then(|b| b.get("captured")).and_then(|v| v.as_bool()) == Some(true) {
                prev_backup.as_ref().and_then(|b| b.get("orig_json_model")).and_then(|v| v.as_str()).map(|s| s.to_string())
            } else {
                parsed.get("model").and_then(|m| m.as_str()).map(|s| s.to_string())
            };

            parsed["baseUrl"] = json!(self.gateway_url);
            if let Some(ref m) = selected_model {
                parsed["model"] = json!(m);
            } else if let Some(obj) = parsed.as_object_mut() {
                obj.remove("model");
            }
            if let Ok(new_content) = serde_json::to_string_pretty(&parsed) {
                let _ = atomic_write(&config_path, &new_content);
            }

            let _ = fs::remove_file(&env_backup_path);
            let _ = fs::remove_file(&backup_path);

            let backup_info = json!({
                "captured": true,
                "orig_env_model": orig_env_model,
                "orig_json_model": orig_json_model,
            });
            let _ = self.db.save_interceptor_state(
                "gemini_cli",
                true,
                Some(&backup_info.to_string()),
                orig_ep.as_deref(),
            );
        } else {
            let saved_state = self.db.get_interceptor_state("gemini_cli").ok().flatten();
            let orig_ep = saved_state.as_ref().and_then(|s| s.2.clone());
            let backup_val = saved_state
                .as_ref()
                .and_then(|s| s.1.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(b).ok());
            let orig_env_model = backup_val
                .as_ref()
                .and_then(|b| b.get("orig_env_model"))
                .and_then(|v| v.as_str());

            // 方案 B：微创增量还原 ~/.gemini/.env
            if env_path.exists() {
                if let Ok(content) = fs::read_to_string(&env_path) {
                    let cleaned = restore_gemini_env(
                        &content,
                        orig_ep.as_deref(),
                        &self.gateway_url,
                        orig_env_model,
                        backup_val.is_some(),
                    );
                    let _ = atomic_write(&env_path, &cleaned);
                }
            }

            // 恢复 config.json
            if config_path.exists() {
                if let Ok(content) = fs::read_to_string(&config_path) {
                    if let Ok(mut v) = Self::parse_jsonc_preserving_safety(&content) {
                        if let Some(obj) = v.as_object_mut() {
                            if let Some(ref ep) = orig_ep
                                .as_deref()
                                .filter(|s| !s.is_empty() && !s.contains(&self.gateway_url) && !Self::is_pivot_local_endpoint(s))
                            {
                                obj.insert("baseUrl".to_string(), json!(ep));
                            } else {
                                obj.remove("baseUrl");
                            }
                            if let Some(ref b) = backup_val {
                                if let Some(orig_jm) = b.get("orig_json_model").and_then(|m| m.as_str()) {
                                    obj.insert("model".to_string(), json!(orig_jm));
                                } else {
                                    obj.remove("model");
                                }
                            }
                        }
                        if let Ok(updated) = serde_json::to_string_pretty(&v) {
                            let _ = atomic_write(&config_path, &updated);
                        }
                    }
                }
            }

            let _ = fs::remove_file(&env_backup_path);
            let _ = fs::remove_file(&backup_path);

            let _ = self
                .db
                .save_interceptor_state("gemini_cli", false, None, None);
        }

        Ok(self.get_gemini_cli_status())
    }

    // ================= Pi Agent =================

    fn pi_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("PI_CODING_AGENT_DIR") {
            let p = PathBuf::from(dir);
            if !p.as_os_str().is_empty() {
                return p;
            }
        }
        Self::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".pi")
            .join("agent")
    }

    fn pi_models_path() -> PathBuf {
        Self::pi_dir().join("models.json")
    }

    fn pi_models_backup_path() -> PathBuf {
        let base = Self::pi_dir();
        let new_bak = base.join("models.json.pivot.bak");
        let legacy_bak = base.join("models.json.omniswitch.bak");
        if !new_bak.exists() && legacy_bak.exists() {
            legacy_bak
        } else {
            new_bak
        }
    }

    fn pi_settings_path() -> PathBuf {
        Self::pi_dir().join("settings.json")
    }

    pub fn get_pi_status(&self) -> InterceptorInfo {
        let models_path = Self::pi_models_path();
        let models_backup_path = Self::pi_models_backup_path();
        let settings_path = Self::pi_settings_path();

        let installed = Self::is_binary_installed("pi")
            || models_path.exists()
            || settings_path.exists()
            || Self::pi_dir().exists()
            || Self::home_dir()
                .map(|h| h.join(".pi").exists())
                .unwrap_or(false);

        let mut db_is_intercepted = false;
        let mut original_endpoint = None;

        if let Ok(Some((db_intercepted, _, orig_ep))) = self.db.get_interceptor_state("pi") {
            db_is_intercepted = db_intercepted;
            original_endpoint = orig_ep;
        }

        let mut file_intercepted = false;
        if models_path.exists() {
            if let Ok(content) = fs::read_to_string(&models_path) {
                if content.contains(&self.gateway_url)
                    || Self::contains_pivot_local_endpoint(&content)
                {
                    file_intercepted = true;
                }
            }
        }

        let is_intercepted = if models_path.exists() {
            file_intercepted
        } else {
            db_is_intercepted
        };

        let is_overwritten = db_is_intercepted && !file_intercepted;

        let third_party = self.get_third_party_config("pi");
        let original_endpoint = third_party.as_ref().map(|tp| tp.endpoint.clone()).or(original_endpoint);

        InterceptorInfo {
            id: "pi".to_string(),
            name: "Pi Agent".to_string(),
            installed,
            config_path: models_path.to_string_lossy().to_string(),
            is_intercepted,
            backup_path: if models_backup_path.exists() {
                Some(models_backup_path.to_string_lossy().to_string())
            } else {
                None
            },
            original_endpoint,
            conflict: self.check_third_party_conflict("pi", is_overwritten),
            third_party,
            is_overwritten,
            model: self.get_effective_tool_model("pi"),
        }
    }

    fn do_sync_pi_models(&self) -> Result<(), String> {
        let models_path = Self::pi_models_path();
        if !models_path.exists() {
            return Ok(());
        }
        let content = fs::read_to_string(&models_path).unwrap_or_default();
        let mut v: Value = if content.trim().is_empty() {
            json!({})
        } else {
            Self::parse_jsonc_preserving_safety(&content)?
        };
        if !v.is_object() || !v["providers"].is_object() {
            return Ok(());
        }
        if v["providers"].get("pivot").is_none() {
            return Ok(());
        }

        let providers = self.db.get_providers().map_err(|e| e.to_string())?;
        let (pi_models, preferred_model) = generate_pi_models_list(&providers);

        let target_endpoint = format!("{}/v1", self.gateway_url);
        v["providers"]["pivot"] = json!({
            "baseUrl": target_endpoint,
            "api": "openai-completions",
            "apiKey": "pivot",
            "models": pi_models,
        });

        if let Ok(serialized) = serde_json::to_string_pretty(&v) {
            let _ = atomic_write(&models_path, &serialized);
        }

        let settings_path = Self::pi_settings_path();
        if settings_path.exists() {
            if let Ok(content) = fs::read_to_string(&settings_path) {
                if let Ok(mut sv) = Self::parse_jsonc_preserving_safety(&content) {
                    if sv.get("defaultProvider").and_then(|p| p.as_str()) == Some("pivot") {
                        let selected_model = self.get_effective_tool_model("pi");
                        let effective_model = selected_model.or(preferred_model);
                        if let Some(ref pm) = effective_model {
                            sv["defaultModel"] = json!(pm);
                            if let Ok(serialized) = serde_json::to_string_pretty(&sv) {
                                let _ = atomic_write(&settings_path, &serialized);
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    pub fn sync_pi_models_if_intercepted(&self) -> Result<(), String> {
        let status = self.get_pi_status();
        if status.is_intercepted {
            self.do_sync_pi_models()?;
        }
        Ok(())
    }

    pub fn toggle_pi(&self, enable: bool) -> Result<InterceptorInfo, String> {
        let models_path = Self::pi_models_path();
        let models_backup_path = Self::pi_models_backup_path();
        let settings_path = Self::pi_settings_path();
        let target_endpoint = format!("{}/v1", self.gateway_url);

        if enable {
            let saved_state = self.db.get_interceptor_state("pi").ok().flatten();
            let orig_ep = saved_state
                .as_ref()
                .and_then(|s| s.2.clone())
                .or_else(|| self.detect_third_party_endpoint("pi"));

            if let Some(p) = models_path.parent() {
                let _ = fs::create_dir_all(p);
            }

            // 1. 读取或初始化 models.json
            let mut models_val: Value = if models_path.exists() {
                let content = fs::read_to_string(&models_path).unwrap_or_default();
                if content.trim().is_empty() {
                    json!({})
                } else {
                    Self::parse_jsonc_preserving_safety(&content)?
                }
            } else {
                json!({})
            };
            if !models_val.is_object() {
                models_val = json!({});
            }
            if !models_val["providers"].is_object() {
                models_val["providers"] = json!({});
            }

            // 2. 生成 pivot provider 的 models 列表
            let providers = self.db.get_providers().unwrap_or_default();
            let (pi_models, preferred_model) = generate_pi_models_list(&providers);

            models_val["providers"]["pivot"] = json!({
                "baseUrl": target_endpoint,
                "api": "openai-completions",
                "apiKey": "pivot",
                "models": pi_models,
            });

            if let Ok(serialized) = serde_json::to_string_pretty(&models_val) {
                atomic_write(&models_path, &serialized).map_err(|e| e.to_string())?;
            }

            // 3. 更新 settings.json 的 defaultProvider 和 defaultModel
            let prev_backup = saved_state
                .as_ref()
                .and_then(|s| s.1.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(b).ok());

            let mut orig_default_provider = prev_backup
                .as_ref()
                .and_then(|b| b.get("orig_default_provider"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let mut orig_default_model = prev_backup
                .as_ref()
                .and_then(|b| b.get("orig_default_model"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());

            let mut settings_val: Value = if settings_path.exists() {
                let content = fs::read_to_string(&settings_path).unwrap_or_default();
                if content.trim().is_empty() {
                    json!({})
                } else {
                    Self::parse_jsonc_preserving_safety(&content)?
                }
            } else {
                json!({})
            };
            if !settings_val.is_object() {
                settings_val = json!({});
            }
            if orig_default_provider.is_none() {
                if let Some(dp) = settings_val.get("defaultProvider").and_then(|v| v.as_str()) {
                    if dp != "pivot" {
                        orig_default_provider = Some(dp.to_string());
                    }
                }
            }
            if orig_default_model.is_none() {
                if let Some(dm) = settings_val.get("defaultModel").and_then(|v| v.as_str()) {
                    orig_default_model = Some(dm.to_string());
                }
            }

            settings_val["defaultProvider"] = json!("pivot");
            let selected_model = self.db.get_interceptor_model("pi").ok().flatten();
            let effective_model = selected_model.or(preferred_model);
            if let Some(ref pm) = effective_model {
                settings_val["defaultModel"] = json!(pm);
            }
            if let Ok(serialized) = serde_json::to_string_pretty(&settings_val) {
                let _ = atomic_write(&settings_path, &serialized);
            }

            let _ = fs::remove_file(&models_backup_path);

            let backup_info = json!({
                "orig_default_provider": orig_default_provider,
                "orig_default_model": orig_default_model,
            });
            let _ = self.db.save_interceptor_state(
                "pi",
                true,
                Some(&backup_info.to_string()),
                orig_ep.as_deref(),
            );
        } else {
            let saved_state = self.db.get_interceptor_state("pi").ok().flatten();
            let orig_ep = saved_state.as_ref().and_then(|s| s.2.clone());
            let backup_val = saved_state
                .as_ref()
                .and_then(|s| s.1.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(b).ok());

            // 1. 还原 models.json
            if models_path.exists() {
                if let Ok(content) = fs::read_to_string(&models_path) {
                    if let Ok(mut v) = Self::parse_jsonc_preserving_safety(&content) {
                        if let Some(providers_obj) = v.get_mut("providers").and_then(|p| p.as_object_mut()) {
                            providers_obj.remove("pivot");
                        }
                        let remaining_keys = v.as_object().map(|o| o.keys().count()).unwrap_or(0);
                        let providers_empty = v.get("providers")
                            .and_then(|p| p.as_object())
                            .map(|p| p.is_empty())
                            .unwrap_or(false);

                        if remaining_keys == 1 && providers_empty {
                            let _ = fs::remove_file(&models_path);
                        } else if let Ok(serialized) = serde_json::to_string_pretty(&v) {
                            let _ = atomic_write(&models_path, &serialized);
                        }
                    }
                }
            }

            // 2. 还原 settings.json
            if settings_path.exists() {
                if let Ok(content) = fs::read_to_string(&settings_path) {
                    if let Ok(mut v) = Self::parse_jsonc_preserving_safety(&content) {
                        if v.get("defaultProvider").and_then(|p| p.as_str()) == Some("pivot") {
                            if let Some(ref b) = backup_val {
                                if let Some(orig_p) = b.get("orig_default_provider").and_then(|p| p.as_str()) {
                                    v["defaultProvider"] = json!(orig_p);
                                } else if let Some(obj) = v.as_object_mut() {
                                    obj.remove("defaultProvider");
                                }
                                if let Some(orig_m) = b.get("orig_default_model").and_then(|m| m.as_str()) {
                                    v["defaultModel"] = json!(orig_m);
                                } else if let Some(obj) = v.as_object_mut() {
                                    obj.remove("defaultModel");
                                }
                            } else if let Some(obj) = v.as_object_mut() {
                                obj.remove("defaultProvider");
                                obj.remove("defaultModel");
                            }
                        }
                        if let Ok(serialized) = serde_json::to_string_pretty(&v) {
                            let _ = atomic_write(&settings_path, &serialized);
                        }
                    }
                }
            }

            let _ = fs::remove_file(&models_backup_path);
            let _ = self.db.save_interceptor_state("pi", false, None, orig_ep.as_deref());
        }

        Ok(self.get_pi_status())
    }

    fn opencode_dir() -> PathBuf {
        if let Some(h) = Self::home_dir() {
            let config_dir = h.join(".config").join("opencode");
            if config_dir.exists() {
                return config_dir;
            }
            let dot_dir = h.join(".opencode");
            if dot_dir.exists() {
                return dot_dir;
            }
            config_dir
        } else {
            PathBuf::from(".config/opencode")
        }
    }

    fn opencode_config_path() -> PathBuf {
        Self::opencode_dir().join("opencode.json")
    }

    fn opencode_config_backup_path() -> PathBuf {
        let base = Self::opencode_dir();
        base.join("opencode.json.pivot.bak")
    }

    fn opencode_auth_path() -> PathBuf {
        if let Some(h) = Self::home_dir() {
            h.join(".local").join("share").join("opencode").join("auth.json")
        } else {
            PathBuf::from(".local/share/opencode/auth.json")
        }
    }

    pub fn get_opencode_status(&self) -> InterceptorInfo {
        let config_path = Self::opencode_config_path();
        let backup_path = Self::opencode_config_backup_path();

        let installed = Self::is_binary_installed("opencode")
            || Self::opencode_dir().exists();

        let mut db_is_intercepted = false;
        let mut original_endpoint = None;

        if let Ok(Some((db_intercepted, _, orig_ep))) = self.db.get_interceptor_state("opencode") {
            db_is_intercepted = db_intercepted;
            original_endpoint = orig_ep;
        }

        let mut file_intercepted = false;
        if config_path.exists() {
            if let Ok(content) = fs::read_to_string(&config_path) {
                if content.contains(&self.gateway_url)
                    || Self::contains_pivot_local_endpoint(&content)
                {
                    file_intercepted = true;
                }
            }
        }

        let is_intercepted = if config_path.exists() {
            file_intercepted
        } else {
            db_is_intercepted
        };

        let is_overwritten = db_is_intercepted && !file_intercepted;

        let third_party = self.get_third_party_config("opencode");
        let original_endpoint = third_party.as_ref().map(|tp| tp.endpoint.clone()).or(original_endpoint);

        InterceptorInfo {
            id: "opencode".to_string(),
            name: "OpenCode".to_string(),
            installed,
            config_path: config_path.to_string_lossy().to_string(),
            is_intercepted,
            backup_path: if backup_path.exists() {
                Some(backup_path.to_string_lossy().to_string())
            } else {
                None
            },
            original_endpoint,
            conflict: self.check_third_party_conflict("opencode", is_overwritten),
            third_party,
            is_overwritten,
            model: self.get_effective_tool_model("opencode"),
        }
    }

    fn do_sync_opencode_models(&self) -> Result<(), String> {
        let config_path = Self::opencode_config_path();
        if !config_path.exists() {
            return Ok(());
        }
        let content = fs::read_to_string(&config_path).unwrap_or_default();
        let mut v: Value = if content.trim().is_empty() {
            json!({})
        } else {
            Self::parse_jsonc_preserving_safety(&content)?
        };
        if !v.is_object() || !v["provider"].is_object() {
            return Ok(());
        }
        if v["provider"].get("pivot").is_none() {
            return Ok(());
        }

        let providers = self.db.get_providers().map_err(|e| e.to_string())?;
        let (models_map, preferred_model) = generate_opencode_models_map(&providers);

        let target_endpoint = format!("{}/v1", self.gateway_url);
        v["provider"]["pivot"] = json!({
            "name": "Pivot",
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": {
                "baseURL": target_endpoint,
            },
            "models": models_map,
        });

        let selected_model = self.get_effective_tool_model("opencode");
        let effective_model = selected_model.or(preferred_model);
        if let Some(ref em) = effective_model {
            let model_ref = if em.starts_with("pivot/") {
                em.clone()
            } else {
                format!("pivot/{}", em)
            };
            v["model"] = json!(model_ref);
        }

        if let Ok(serialized) = serde_json::to_string_pretty(&v) {
            let _ = atomic_write(&config_path, &serialized);
        }

        Ok(())
    }

    pub fn sync_opencode_models_if_intercepted(&self) -> Result<(), String> {
        let status = self.get_opencode_status();
        if status.is_intercepted {
            self.do_sync_opencode_models()?;
        }
        Ok(())
    }

    pub fn toggle_opencode(&self, enable: bool) -> Result<InterceptorInfo, String> {
        let config_path = Self::opencode_config_path();
        let backup_path = Self::opencode_config_backup_path();
        let target_endpoint = format!("{}/v1", self.gateway_url);

        if enable {
            let saved_state = self.db.get_interceptor_state("opencode").ok().flatten();
            let orig_ep = saved_state
                .as_ref()
                .and_then(|s| s.2.clone())
                .or_else(|| self.detect_third_party_endpoint("opencode"));

            if let Some(p) = config_path.parent() {
                let _ = fs::create_dir_all(p);
            }

            if config_path.exists() && !backup_path.exists() {
                if let Ok(content) = fs::read_to_string(&config_path) {
                    if !content.contains(&self.gateway_url)
                        && !Self::contains_pivot_local_endpoint(&content)
                    {
                        let _ = fs::copy(&config_path, &backup_path);
                    }
                }
            }

            let mut config_val: Value = if config_path.exists() {
                let content = fs::read_to_string(&config_path).unwrap_or_default();
                if content.trim().is_empty() {
                    json!({ "$schema": "https://opencode.ai/config.json" })
                } else {
                    Self::parse_jsonc_preserving_safety(&content)?
                }
            } else {
                json!({ "$schema": "https://opencode.ai/config.json" })
            };

            if !config_val.is_object() {
                config_val = json!({ "$schema": "https://opencode.ai/config.json" });
            }
            if !config_val["provider"].is_object() {
                config_val["provider"] = json!({});
            }

            let providers = self.db.get_providers().unwrap_or_default();
            let (models_map, preferred_model) = generate_opencode_models_map(&providers);

            config_val["provider"]["pivot"] = json!({
                "name": "Pivot",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": {
                    "baseURL": target_endpoint,
                },
                "models": models_map,
            });

            let selected_model = self.get_effective_tool_model("opencode");
            let effective_model = selected_model.or(preferred_model);
            if let Some(ref em) = effective_model {
                let model_ref = if em.starts_with("pivot/") {
                    em.clone()
                } else {
                    format!("pivot/{}", em)
                };
                config_val["model"] = json!(model_ref);
            }

            if let Ok(serialized) = serde_json::to_string_pretty(&config_val) {
                atomic_write(&config_path, &serialized).map_err(|e| e.to_string())?;
            }

            let backup_str = if backup_path.exists() {
                Some(backup_path.to_string_lossy().to_string())
            } else {
                None
            };
            let _ = self.db.save_interceptor_state(
                "opencode",
                true,
                backup_str.as_deref(),
                orig_ep.as_deref(),
            );
        } else {
            let saved_state = self.db.get_interceptor_state("opencode").ok().flatten();
            let orig_ep = saved_state.as_ref().and_then(|s| s.2.clone());

            if backup_path.exists() {
                let _ = fs::copy(&backup_path, &config_path);
                let _ = fs::remove_file(&backup_path);
            } else if config_path.exists() {
                if let Ok(content) = fs::read_to_string(&config_path) {
                    if let Ok(mut v) = Self::parse_jsonc_preserving_safety(&content) {
                        if let Some(providers_obj) = v.get_mut("provider").and_then(|p| p.as_object_mut()) {
                            providers_obj.remove("pivot");
                        }
                        if v.get("model").and_then(|m| m.as_str()).map_or(false, |s| s.starts_with("pivot/")) {
                            if let Some(obj) = v.as_object_mut() {
                                obj.remove("model");
                            }
                        }
                        if let Ok(serialized) = serde_json::to_string_pretty(&v) {
                            let _ = atomic_write(&config_path, &serialized);
                        }
                    }
                }
            }

            let _ = self.db.save_interceptor_state("opencode", false, None, orig_ep.as_deref());
        }

        Ok(self.get_opencode_status())
    }

    pub fn toggle_tool(&self, id: &str, enable: bool) -> Result<InterceptorInfo, String> {
        match id {
            "claude_code" => self.toggle_claude_code(enable),
            "codex_cli" => self.toggle_codex(enable),
            "gemini_cli" => self.toggle_gemini_cli(enable),
            "pi" => self.toggle_pi(enable),
            "opencode" => self.toggle_opencode(enable),
            _ => Err(format!("Unknown tool id: {}", id)),
        }
    }

    pub fn get_tool_status(&self, id: &str) -> Result<InterceptorInfo, String> {
        match id {
            "claude_code" => Ok(self.get_claude_code_status()),
            "codex_cli" => Ok(self.get_codex_status()),
            "gemini_cli" => Ok(self.get_gemini_cli_status()),
            "pi" => Ok(self.get_pi_status()),
            "opencode" => Ok(self.get_opencode_status()),
            _ => Err(format!("Unknown tool id: {}", id)),
        }
    }

    pub fn set_tool_model(&self, id: &str, model: Option<&str>) -> Result<InterceptorInfo, String> {
        let clean_model = model.map(str::trim).filter(|s| !s.is_empty());
        self.db
            .save_interceptor_model(id, clean_model)
            .map_err(|e| e.to_string())?;

        // 若当前已被接管，即时重新同步该工具的配置文件
        match id {
            "claude_code" => {
                let status = self.get_claude_code_status();
                if status.is_intercepted {
                    let _ = self.do_sync_claude_settings();
                }
            }
            "codex_cli" => {
                let status = self.get_codex_status();
                if status.is_intercepted {
                    let _ = self.do_sync_codex_catalog();
                }
            }
            "gemini_cli" => {
                let status = self.get_gemini_cli_status();
                if status.is_intercepted {
                    let _ = self.toggle_gemini_cli(true);
                }
            }
            "pi" => {
                let status = self.get_pi_status();
                if status.is_intercepted {
                    let _ = self.do_sync_pi_models();
                }
            }
            "opencode" => {
                let status = self.get_opencode_status();
                if status.is_intercepted {
                    let _ = self.do_sync_opencode_models();
                }
            }
            _ => return Err(format!("Unknown tool id: {}", id)),
        }

        self.get_tool_status(id)
    }

    /// 启动时全量检查 5 个客户端：凡是已被 Pivot 接管的，同步其端点到当前动态端口与最新模型列表
    pub fn sync_all_if_intercepted(&self) -> Result<(), String> {
        if self.get_claude_code_status().is_intercepted {
            let _ = self.do_sync_claude_settings();
        }
        if self.get_codex_status().is_intercepted {
            let _ = self.do_sync_codex_catalog();
        }
        if self.get_gemini_cli_status().is_intercepted {
            let _ = self.toggle_gemini_cli(true);
        }
        if self.get_pi_status().is_intercepted {
            let _ = self.do_sync_pi_models();
        }
        if self.get_opencode_status().is_intercepted {
            let _ = self.do_sync_opencode_models();
        }
        Ok(())
    }
}

/// Update Codex config.toml while preserving all sections, comments, and modern model_providers tables
fn update_codex_config_toml(
    original: &str,
    target_endpoint: &str,
    catalog_filename: Option<&str>,
    preferred_model: Option<&str>,
) -> Result<String, String> {
    let mut doc: toml::Value = if original.trim().is_empty() {
        toml::Value::Table(toml::map::Map::new())
    } else {
        toml::from_str(original).map_err(|e| format!("解析 Codex config.toml 失败: {}", e))?
    };

    if let toml::Value::Table(ref mut map) = doc {
        // 1. 设置根级 base_url 兼容旧版 CLI 与工具
        map.insert(
            "base_url".to_string(),
            toml::Value::String(target_endpoint.to_string()),
        );

        // 2. 注入或移除 model_catalog_json (必须处于 TOML 根级)
        if let Some(catalog) = catalog_filename {
            map.insert(
                "model_catalog_json".to_string(),
                toml::Value::String(catalog.to_string()),
            );
        } else {
            map.remove("model_catalog_json");
        }

        // 3. 设定优先模型（如果有指定）
        if let Some(model) = preferred_model {
            map.insert(
                "model".to_string(),
                toml::Value::String(model.to_string()),
            );
        }

        // 4. 兼容现代多 Provider 模式 (如 model_providers.custom)
        let current_provider = map
            .get("model_provider")
            .and_then(|v| v.as_str())
            .unwrap_or("custom")
            .to_string();

        map.insert(
            "model_provider".to_string(),
            toml::Value::String(current_provider.clone()),
        );

        let model_providers = map
            .entry("model_providers".to_string())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));

        if let toml::Value::Table(ref mut providers_map) = model_providers {
            for (p_key, p_val) in providers_map.iter_mut() {
                if let toml::Value::Table(ref mut p_tbl) = p_val {
                    if p_key == &current_provider {
                        p_tbl.insert(
                            "base_url".to_string(),
                            toml::Value::String(target_endpoint.to_string()),
                        );
                        p_tbl.insert(
                            "supports_websockets".to_string(),
                            toml::Value::Boolean(false),
                        );
                    } else if let Some(bu) = p_tbl.get("base_url").and_then(|v| v.as_str()) {
                        if InterceptorManager::is_pivot_local_endpoint(bu) {
                            p_tbl.insert(
                                "supports_websockets".to_string(),
                                toml::Value::Boolean(false),
                            );
                        }
                    }
                }
            }

            if !providers_map.contains_key(&current_provider) {
                let mut p = toml::map::Map::new();
                p.insert("name".to_string(), toml::Value::String("Pivot".to_string()));
                p.insert("base_url".to_string(), toml::Value::String(target_endpoint.to_string()));
                p.insert("wire_api".to_string(), toml::Value::String("responses".to_string()));
                p.insert("requires_openai_auth".to_string(), toml::Value::Boolean(true));
                p.insert("supports_websockets".to_string(), toml::Value::Boolean(false));
                providers_map.insert(current_provider, toml::Value::Table(p));
            }
        }
    }

    toml::to_string_pretty(&doc).map_err(|e| format!("序列化 Codex config.toml 失败: {}", e))
}

/// Restore Codex config.toml while preserving all other user modifications
#[allow(dead_code)]
fn restore_codex_config_toml(
    content: &str,
    original_endpoint: Option<&str>,
    catalog_filename: &str,
) -> Result<String, String> {
    restore_codex_config_toml_with_backup(content, original_endpoint, catalog_filename, None, None, false)
}

fn restore_codex_config_toml_with_backup(
    content: &str,
    original_endpoint: Option<&str>,
    catalog_filename: &str,
    orig_model: Option<&str>,
    orig_model_provider: Option<&str>,
    has_backup: bool,
) -> Result<String, String> {
    if content.trim().is_empty() {
        return Ok(String::new());
    }
    let mut doc: toml::Value =
        toml::from_str(content).map_err(|e| format!("解析 Codex config.toml 失败: {}", e))?;

    if let toml::Value::Table(ref mut map) = doc {
        // 1. 移除注入的 model_catalog_json
        if let Some(cat) = map.get("model_catalog_json").and_then(|v| v.as_str()) {
            if cat == catalog_filename {
                map.remove("model_catalog_json");
            }
        }

        // 2. 还原或移除 base_url
        if let Some(ep) = original_endpoint
            .filter(|s| !s.trim().is_empty() && !InterceptorManager::is_pivot_local_endpoint(s))
        {
            map.insert("base_url".to_string(), toml::Value::String(ep.to_string()));
        } else {
            map.remove("base_url");
        }

        // 3. 按备份还原或清理注入的 model
        if has_backup {
            if let Some(m) = orig_model.filter(|s| !s.trim().is_empty()) {
                map.insert("model".to_string(), toml::Value::String(m.to_string()));
            } else {
                map.remove("model");
            }
        }

        // 4. 还原 model_providers 与悬空的 model_provider
        let current_provider = map
            .get("model_provider")
            .and_then(|v| v.as_str())
            .unwrap_or("custom")
            .to_string();

        let mut removed_current_provider = false;
        let mut providers_empty = false;
        if let Some(toml::Value::Table(ref mut providers_map)) = map.get_mut("model_providers") {
            if let Some(toml::Value::Table(ref mut p_map)) = providers_map.get_mut(&current_provider) {
                if let Some(ep) = original_endpoint
                    .filter(|s| !s.trim().is_empty() && !InterceptorManager::is_pivot_local_endpoint(s))
                {
                    p_map.insert("base_url".to_string(), toml::Value::String(ep.to_string()));
                } else {
                    p_map.remove("base_url");
                }
                // 如果这是 Pivot 自动创建的临时 custom provider 且没有 base_url，清理它
                if p_map.get("name").and_then(|v| v.as_str()) == Some("Pivot") {
                    removed_current_provider = true;
                }
            }
            if removed_current_provider {
                providers_map.remove(&current_provider);
            }
            providers_empty = providers_map.is_empty();
        }

        if providers_empty {
            map.remove("model_providers");
        }
        if removed_current_provider {
            if map.get("model_provider").and_then(|v| v.as_str()) == Some(current_provider.as_str()) {
                if let Some(mp) = orig_model_provider.filter(|s| !s.trim().is_empty()) {
                    map.insert("model_provider".to_string(), toml::Value::String(mp.to_string()));
                } else {
                    map.remove("model_provider");
                }
            }
        } else if has_backup && map.get("model_provider").and_then(|v| v.as_str()) == Some("custom") {
            if let Some(mp) = orig_model_provider.filter(|s| !s.trim().is_empty()) {
                map.insert("model_provider".to_string(), toml::Value::String(mp.to_string()));
            }
        }
    }

    toml::to_string_pretty(&doc).map_err(|e| format!("序列化 Codex config.toml 失败: {}", e))
}

fn load_native_codex_models_cache() -> HashMap<String, Value> {
    let mut map = HashMap::new();
    let cache_path = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".codex")
        .join("models_cache.json");

    if let Ok(content) = fs::read_to_string(&cache_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&content) {
            if let Some(models) = val.get("models").and_then(Value::as_array) {
                for item in models {
                    if let Some(slug) = item.get("slug").and_then(Value::as_str) {
                        map.insert(slug.to_lowercase(), item.clone());
                    }
                }
            }
        }
    }
    map
}

pub fn resolve_model_context_window(model_name: &str) -> (u64, u64) {
    let lower = model_name.to_lowercase();
    let explicit_1m = lower.contains("[1m]");

    // 目录命中优先：models.dev 的上下文与输出上限比名称猜测准确
    if let Some(m) = crate::model_catalog::lookup(model_name, None) {
        if let Some(ctx) = m.context_window {
            let effective_ctx = if explicit_1m && ctx < 1_000_000 {
                1_000_000
            } else {
                ctx
            };
            let max_out = m.max_output.unwrap_or(effective_ctx);
            return (effective_ctx, max_out);
        }
    }

    if explicit_1m {
        return (1_000_000, 1_000_000);
    }

    let raw_name = lower.split('/').last().unwrap_or(&lower);
    let name = raw_name
        .strip_suffix(']')
        .and_then(|s| s.rsplit_once('[').map(|(base, _)| base))
        .unwrap_or(raw_name)
        .trim();

    if name.starts_with("gemini-1.0") {
        (32_768, 32_768)
    } else if name.contains("gemini") {
        (1_048_576, 1_048_576)
    } else if name.starts_with("gpt-4.1") {
        (1_047_576, 1_047_576)
    } else if name.starts_with("gpt-5.5")
        || name.starts_with("gpt-5.6")
        || name.starts_with("gpt-5.7")
        || name.starts_with("gpt-6")
        || name.starts_with("gpt-7")
        || (name.starts_with("gpt-5.4") && !name.contains("-mini") && !name.contains("-nano"))
    {
        (1_050_000, 1_050_000)
    } else if name.contains("codex-spark") {
        (128_000, 128_000)
    } else if name.starts_with("gpt-5")
        || name.starts_with("gpt-reserve")
        || name.contains("codex-auto-review")
    {
        (400_000, 400_000)
    } else if name.starts_with("o1") || name.starts_with("o3") || name.starts_with("o4") {
        (200_000, 200_000)
    } else if name.contains("claude-fable-5")
        || name.contains("claude-opus-5")
        || name.contains("claude-sonnet-5")
        || name.contains("claude-haiku-5")
        || name.contains("claude-opus-4-6")
        || name.contains("claude-opus-4-7")
        || name.contains("claude-opus-4-8")
        || name.contains("claude-sonnet-4-6")
    {
        (1_000_000, 1_000_000)
    } else if name.contains("claude") {
        (200_000, 200_000)
    } else if name.contains("deepseek-flash") || name.contains("deepseek-v4") {
        (1_048_576, 1_048_576)
    } else if name.contains("deepseek") {
        (128_000, 128_000)
    } else if name.starts_with("qwen3.5")
        || name.starts_with("qwen3.6")
        || name.starts_with("qwen3.7")
        || name.starts_with("qwen3.8")
        || name.starts_with("qwen3-coder")
        || name.starts_with("qwen-plus")
        || name.starts_with("qwen-flash")
        || name.starts_with("qwen-turbo")
        || name.starts_with("glm-5.2")
        || name.starts_with("glm-5.3")
        || name.starts_with("glm-5-2")
        || name.starts_with("glm-5-3")
        || name.starts_with("grok-4.3")
    {
        (1_000_000, 1_000_000)
    } else if name.starts_with("grok-4.20") {
        (2_000_000, 2_000_000)
    } else if name.starts_with("grok-4.5") || name.starts_with("grok-4.6") || name.starts_with("grok-4.7") {
        (500_000, 500_000)
    } else if name.starts_with("grok-build") {
        (256_000, 256_000)
    } else if name.starts_with("grok-composer") {
        (200_000, 200_000)
    } else if name.starts_with("kimi-k3")
        || name.starts_with("mistral-large-4")
        || name.contains("llama-4")
        || name.starts_with("muse-")
    {
        (1_048_576, 1_048_576)
    } else if name.starts_with("kimi-k2") {
        (262_144, 262_144)
    } else {
        (128_000, 128_000)
    }
}

/// 按模型名推断可接受的输入模态。
/// 默认只声明 text：漏标多模态的代价只是用户少贴一张图，而误标成 image
/// 会让不支持图片的上游直接返回 400，所以只有明确识别为视觉模型时才放开。
pub fn resolve_model_input_modalities(model_name: &str) -> Vec<&'static str> {
    let lower = model_name.to_lowercase();
    let name = lower.split('/').last().unwrap_or(&lower);

    // 图像生成 / 嵌入 / 语音等辅助模型不接收图片输入。
    // 这条判断先于目录：目录把生图模型的 text+image 理解为「输出/处理」而非对话输入
    let is_aux = name.contains("image")
        || name.contains("imagen")
        || name.contains("dall-e")
        || name.contains("flux")
        || name.contains("embed")
        || name.contains("tts")
        || name.contains("whisper")
        || name.contains("audio")
        || name.contains("realtime");
    if is_aux {
        return vec!["text"];
    }

    // 目录命中优先，未命中或目录没写模态时回落到名称启发式
    if let Some(m) = crate::model_catalog::lookup(model_name, None) {
        let mods = m.client_input_modalities();
        if !mods.is_empty() {
            return mods;
        }
    }

    let is_vision = name.starts_with("gpt-4o")
        || name.starts_with("gpt-4.1")
        || name.starts_with("gpt-4-turbo")
        || name.starts_with("gpt-5")
        || name.starts_with("gpt-6")
        || name.starts_with("chatgpt-4o")
        || name.starts_with("o1")
        || name.starts_with("o3")
        || name.starts_with("o4")
        || name.starts_with("claude-3")
        || name.starts_with("claude-4")
        || name.starts_with("claude-sonnet")
        || name.starts_with("claude-opus")
        || name.starts_with("claude-haiku")
        || (name.starts_with("gemini")
            && !name.starts_with("gemini-1.0")
            && !name.starts_with("gemini-pro"))
        || name.starts_with("grok-4")
        || name.contains("-vl")
        || name.contains("vision")
        || name.contains("llava")
        || name.contains("pixtral")
        || name.contains("internvl")
        || name.contains("glm-4v")
        || name.contains("glm-4.1v")
        || name.contains("step-1v")
        || name.contains("llama-4");

    if is_vision {
        vec!["text", "image"]
    } else {
        vec!["text"]
    }
}

/// 为指定 Agent 智能解析默认启动模型（动态家族匹配，绝不硬编码过时模型版本号）
pub fn resolve_default_tool_model(tool_id: &str, providers: &[Provider]) -> Option<String> {
    let active_providers: Vec<&Provider> = providers
        .iter()
        .filter(|p| p.enabled && !p.models.is_empty())
        .collect();
    if active_providers.is_empty() {
        return None;
    }

    let model_counts = count_logical_model_providers(providers);
    let format_selected = |p: &Provider, m: &str| -> String {
        if model_counts.get(m).copied().unwrap_or(0) > 1 && !m.contains('/') {
            format!("{}/{}", crate::gateway::router::provider_route_prefix(&p.name), m)
        } else {
            m.to_string()
        }
    };

    match tool_id {
        "claude_code" => {
            // 优先匹配 Anthropic 协议/名称的服务商首个模型，或包含 claude 的模型
            for p in &active_providers {
                let logical = provider_logical_models(p);
                if p.protocol == "anthropic" || p.name.to_lowercase().contains("anthropic") {
                    if let Some(entry) = logical.first() {
                        return Some(format_selected(p, &entry.logical_id));
                    }
                }
                if let Some(entry) = logical
                    .iter()
                    .find(|e| e.logical_id.to_lowercase().contains("claude"))
                {
                    return Some(format_selected(p, &entry.logical_id));
                }
            }
        }
        "codex_cli" => {
            // 优先匹配 OpenAI/ChatGPT 协议/名称的服务商首个模型，或包含 gpt / codex 的模型
            for p in &active_providers {
                let logical = provider_logical_models(p);
                let lower_name = p.name.to_lowercase();
                if p.protocol == "openai"
                    || p.protocol == "chatgpt"
                    || lower_name.contains("openai")
                    || lower_name.contains("chatgpt")
                {
                    if let Some(entry) = logical.first() {
                        return Some(format_selected(p, &entry.logical_id));
                    }
                }
                if let Some(entry) = logical.iter().find(|e| {
                    let lower = e.logical_id.to_lowercase();
                    lower.contains("gpt") || lower.contains("codex")
                }) {
                    return Some(format_selected(p, &entry.logical_id));
                }
            }
        }
        "gemini_cli" => {
            // 优先匹配 Gemini 协议/名称的服务商首个模型，或包含 gemini 的模型
            for p in &active_providers {
                let logical = provider_logical_models(p);
                if p.protocol == "gemini" || p.name.to_lowercase().contains("gemini") {
                    if let Some(entry) = logical.first() {
                        return Some(format_selected(p, &entry.logical_id));
                    }
                }
                if let Some(entry) = logical
                    .iter()
                    .find(|e| e.logical_id.to_lowercase().contains("gemini"))
                {
                    return Some(format_selected(p, &entry.logical_id));
                }
            }
        }
        _ => {}
    }

    // 未命中家族匹配时，一律回退到排在第一位的已启用服务商的首个逻辑模型
    active_providers.first().and_then(|p| {
        provider_logical_models(p)
            .first()
            .map(|e| format_selected(p, &e.logical_id))
    })
}

/// 获取服务商已声明的全部模型（去重）
fn provider_declared_models(provider: &Provider) -> Vec<String> {
    let mut models = Vec::new();
    for m in &provider.models {
        let trimmed = m.trim().to_string();
        if !trimmed.is_empty() && !models.contains(&trimmed) {
            models.push(trimmed);
        }
    }
    models
}

fn provider_logical_models(provider: &Provider) -> Vec<crate::model_catalog::LogicalModelEntry> {
    crate::model_catalog::collapse_provider_models(&provider_declared_models(provider))
}

fn count_logical_model_providers(providers: &[Provider]) -> HashMap<String, usize> {
    let mut count = HashMap::new();
    for provider in providers.iter().filter(|p| p.enabled) {
        let mut seen_in_provider = HashSet::new();
        for entry in provider_logical_models(provider) {
            if seen_in_provider.insert(entry.logical_id.clone()) {
                *count.entry(entry.logical_id).or_insert(0) += 1;
            }
        }
    }
    count
}

fn codex_effort_description(effort: crate::model_catalog::ModelEffort) -> &'static str {
    use crate::model_catalog::ModelEffort;
    match effort {
        ModelEffort::Minimal => "Minimal reasoning depth for instant responses",
        ModelEffort::Low => "Fast responses with lighter reasoning",
        ModelEffort::Medium => "Balances speed and reasoning depth for everyday tasks",
        ModelEffort::High => "Greater reasoning depth for complex problems",
        ModelEffort::XHigh => "Extra high reasoning depth for complex problems",
        ModelEffort::Max => "Maximum reasoning depth for the hardest problems",
    }
}

pub fn generate_codex_catalog_json(providers: &[Provider]) -> Value {
    let native_cache = load_native_codex_models_cache();
    let mut models = Vec::new();
    let mut seen_slugs = HashSet::new();
    let mut priority = 1000;

    let model_provider_count = count_logical_model_providers(providers);

    for provider in providers.iter().filter(|p| p.enabled) {
        let logical_models = provider_logical_models(provider);
        let provider_prefix = crate::gateway::router::provider_route_prefix(&provider.name);
        for entry in logical_models {
            let model_name = entry.logical_id;
            let is_duplicate = model_provider_count
                .get(&model_name)
                .copied()
                .unwrap_or(0) > 1;

            let slug = if model_name.to_lowercase().starts_with(&format!("{}/", provider_prefix)) {
                model_name.clone()
            } else if is_duplicate {
                format!("{}/{}", provider_prefix, model_name)
            } else {
                model_name.clone()
            };

            if seen_slugs.contains(&slug) {
                continue;
            }
            seen_slugs.insert(slug.clone());

            let display_name = format!("{} · {}", model_name, provider.name);
            let description = format!("via Pivot ({})", provider.name);

            let lower = model_name.to_lowercase();
            let base_name = lower.split('/').last().unwrap_or(&lower);

            let model_entry = if entry.variants.is_empty() {
                if let Some(native_item) = native_cache.get(base_name) {
                    let mut obj = native_item.clone();
                    obj["slug"] = json!(slug);
                    obj["display_name"] = json!(display_name);
                    obj["description"] = json!(description);
                    obj["priority"] = json!(priority);
                    obj["visibility"] = json!("list");
                    obj["supported_in_api"] = json!(true);
                    obj
                } else {
                    let (supported_reasoning_levels, default_reasoning_level) =
                        resolve_model_reasoning_spec(&model_name);
                    let (context_window, max_context_window) =
                        resolve_model_context_window(&model_name);
                    let effective_context_window_percent = if context_window >= 1_000_000 {
                        90
                    } else {
                        95
                    };

                    json!({
                        "slug": slug,
                        "display_name": display_name,
                        "description": description,
                        "priority": priority,
                        "visibility": "list",
                        "supported_in_api": true,
                        "context_window": context_window,
                        "max_context_window": max_context_window,
                        "effective_context_window_percent": effective_context_window_percent,
                        "input_modalities": resolve_model_input_modalities(&model_name),
                        "shell_type": "shell_command",
                        "base_instructions": "You are Codex, a coding agent. You and the user share the same workspace and collaborate to achieve the user's goals.",
                        "default_reasoning_level": default_reasoning_level,
                        "default_reasoning_summary": "none",
                        "supported_reasoning_levels": supported_reasoning_levels,
                        "supports_image_detail_original": false,
                        "supports_parallel_tool_calls": false,
                        "supports_reasoning_summaries": true,
                        "supports_search_tool": false,
                        "truncation_policy": {
                            "limit": 10000,
                            "mode": "bytes"
                        },
                        "additional_speed_tiers": [],
                        "service_tiers": [],
                        "experimental_supported_tools": [],
                        "support_verbosity": false,
                        "availability_nux": Value::Null,
                        "upgrade": Value::Null
                    })
                }
            } else {
                let supported_reasoning_levels: Vec<Value> = entry
                    .variants
                    .iter()
                    .map(|v| {
                        json!({
                            "description": codex_effort_description(v.effort),
                            "effort": v.effort.api_value(),
                        })
                    })
                    .collect();
                let default_reasoning_level = crate::model_catalog::select_variant_for_effort(
                    &entry.variants,
                    None,
                    false,
                )
                .map(|v| v.effort.api_value())
                .unwrap_or("medium");
                let (context_window, max_context_window) =
                    resolve_model_context_window(&model_name);
                let effective_context_window_percent = if context_window >= 1_000_000 {
                    90
                } else {
                    95
                };

                json!({
                    "slug": slug,
                    "display_name": display_name,
                    "description": description,
                    "priority": priority,
                    "visibility": "list",
                    "supported_in_api": true,
                    "context_window": context_window,
                    "max_context_window": max_context_window,
                    "effective_context_window_percent": effective_context_window_percent,
                    "input_modalities": resolve_model_input_modalities(&model_name),
                    "shell_type": "shell_command",
                    "base_instructions": "You are Codex, a coding agent. You and the user share the same workspace and collaborate to achieve the user's goals.",
                    "default_reasoning_level": default_reasoning_level,
                    "default_reasoning_summary": "none",
                    "supported_reasoning_levels": supported_reasoning_levels,
                    "supports_image_detail_original": false,
                    "supports_parallel_tool_calls": false,
                    "supports_reasoning_summaries": true,
                    "supports_search_tool": false,
                    "truncation_policy": {
                        "limit": 10000,
                        "mode": "bytes"
                    },
                    "additional_speed_tiers": [],
                    "service_tiers": [],
                    "experimental_supported_tools": [],
                    "support_verbosity": false,
                    "availability_nux": Value::Null,
                    "upgrade": Value::Null
                })
            };

            models.push(model_entry);
            priority += 1;
        }
    }

    json!({ "models": models })
}

/// Resolve the behavesAs model ID for Claude Code client-side capability mapping
pub fn resolve_claude_behaves_as(model_name: &str) -> &'static str {
    let lower = model_name.to_lowercase();
    let name = lower.split('/').last().unwrap_or(&lower);
    let (ctx_window, _) = resolve_model_context_window(model_name);
    let is_1m = ctx_window >= 1_000_000;

    // 0. 明确的经典非推理模型（排除 1M 窗口的 gpt-4.1 系列，保持不支持思考调节的 200k 轻量基底）
    let is_explicit_non_reasoning = (name.starts_with("gpt-4")
        && !name.starts_with("gpt-4.1")
        && !name.contains("o1")
        && !name.contains("o3"))
        || name.starts_with("gpt-3")
        || name.starts_with("chatgpt-4")
        || name.contains("claude-3-5-haiku")
        || name.contains("claude-3-5-sonnet")
        || name.contains("claude-3-opus")
        || (name.starts_with("gemini-1.") && !name.contains("thinking"))
        || ((name == "deepseek-chat" || name == "deepseek-coder")
            && !name.contains("v4")
            && !name.contains("r1")
            && !name.contains("reason"));

    if is_explicit_non_reasoning {
        return "claude-3-5-haiku";
    }

    // 1. 深度推理 / 极致智力模型 -> 1M 模型映射到原生 1M Opus 4.7，其余映射到 Opus 4.6
    if name.contains("opus")
        || name.contains("reason")
        || name.contains("r1")
        || name.contains("o1")
        || name.contains("o3")
        || name.contains("fable")
        || name.contains("qwq")
    {
        if is_1m {
            "claude-opus-4-7"
        } else {
            "claude-opus-4-6"
        }
    } else if !is_1m
        && (name.contains("-mini")
            || name.ends_with("mini")
            || name.contains("small")
            || name.contains("instant"))
        && !name.contains("thinking")
        && !name.contains("deepseek")
        && !name.contains("high")
        && !name.contains("flash")
        && !name.contains("v4")
        && !name.contains("gemini")
    {
        // 纯轻量 < 1M 辅助模型（且不带 thinking/flash/deepseek/gemini 等特征）
        "claude-3-5-haiku"
    } else if is_1m {
        // 原生 >= 1M 主力通用/推理模型 -> 映射到 Claude Code 原生 1M 基底 Sonnet 5（支持 Low/Medium/High/xHigh/Max）
        "claude-sonnet-5"
    } else {
        // < 1M 主力通用/推理模型 -> 映射到 Sonnet 4.6（200k 窗口，支持 Effort 调节）
        "claude-sonnet-4-6"
    }
}

/// Applies (or clears) the selected model and auxiliary lightweight env vars for Claude Code.
fn apply_claude_selected_model(settings_val: &mut Value, selected_model: Option<&str>) {
    if let Some(m) = selected_model {
        settings_val["model"] = json!(m);
        if let Some(env_obj) = settings_val.get_mut("env").and_then(|e| e.as_object_mut()) {
            env_obj.insert("ANTHROPIC_MODEL".to_string(), json!(m));
            env_obj.insert("ANTHROPIC_SMALL_FAST_MODEL".to_string(), json!(m));
            env_obj.insert("ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(), json!(m));
        }
    } else {
        if let Some(obj) = settings_val.as_object_mut() {
            obj.remove("model");
        }
        if let Some(env_obj) = settings_val.get_mut("env").and_then(|e| e.as_object_mut()) {
            env_obj.remove("ANTHROPIC_MODEL");
            env_obj.remove("ANTHROPIC_SMALL_FAST_MODEL");
            env_obj.remove("ANTHROPIC_DEFAULT_HAIKU_MODEL");
        }
    }
}

/// Generates the modelPicker configuration for ~/.claude/settings.json
pub fn generate_claude_model_picker(
    providers: &[Provider],
) -> Value {
    let mut options = Vec::new();
    let mut seen_models = HashSet::new();

    // 统计各逻辑模型在不同服务商中的出现频次以判断是否需要前缀以防同名冲突
    let model_provider_count = count_logical_model_providers(providers);

    // 所有已启用服务商的所有可用逻辑模型
    for provider in providers.iter().filter(|p| p.enabled) {
        let provider_models = provider_logical_models(provider);
        let provider_prefix = crate::gateway::router::provider_route_prefix(&provider.name);

        for entry in provider_models {
            let model_name = entry.logical_id.clone();
            let behaves_as = resolve_claude_behaves_as(&model_name);
            let is_duplicate = model_provider_count
                .get(&model_name)
                .copied()
                .unwrap_or(0) > 1;

            let (label_name, description) = if !entry.variants.is_empty() {
                let title = if entry.extra_tags.is_empty() {
                    entry.base_name.clone()
                } else {
                    format!("{} ({})", entry.base_name, entry.extra_tags.join(", "))
                };
                let tiers = entry
                    .variants
                    .iter()
                    .map(|v| v.effort.short_label())
                    .collect::<Vec<_>>()
                    .join(" / ");
                (title, format!("via Pivot ({}) · {}", provider.name, tiers))
            } else {
                let display_name =
                    crate::model_catalog::resolve_model_display_name(&model_name, Some(&provider.name));
                let lbl = if display_name != model_name {
                    display_name
                } else {
                    model_name.clone()
                };
                (lbl, format!("via Pivot ({}) · {}", provider.name, model_name))
            };

            let option_model = if is_duplicate && !model_name.to_lowercase().starts_with(&format!("{}/", provider_prefix)) {
                format!("{}/{}", provider_prefix, model_name)
            } else {
                model_name
            };

            if seen_models.insert(option_model.clone()) {
                options.push(json!({
                    "model": option_model,
                    "label": format!("{} · {}", label_name, provider.name),
                    "description": description,
                    "behavesAs": behaves_as,
                }));
            }
        }
    }

    json!({
        "options": options,
        "replaceBuiltInOptions": true
    })
}

/// Generate Pi models list and preferred model from configured providers
pub fn generate_pi_models_list(
    providers: &[Provider],
) -> (Vec<Value>, Option<String>) {
    let mut models = Vec::new();
    let mut seen_ids = HashSet::new();

    // 统计各模型在不同服务商中的出现频次以判断是否需要前缀以防同名冲突
    let model_provider_count = count_logical_model_providers(providers);

    for provider in providers.iter().filter(|p| p.enabled) {
        let provider_models = provider_logical_models(provider);
        let provider_prefix = crate::gateway::router::provider_route_prefix(&provider.name);

        for entry in provider_models {
            let model_name = entry.logical_id;
            let is_duplicate = model_provider_count
                .get(&model_name)
                .copied()
                .unwrap_or(0) > 1;

            // 跨服务商重名才带前缀，否则用模型原名：每个模型在列表里只出现一次
            let id = if model_name.to_lowercase().starts_with(&format!("{}/", provider_prefix)) {
                model_name.clone()
            } else if is_duplicate {
                format!("{}/{}", provider_prefix, model_name)
            } else {
                model_name.clone()
            };

            if !seen_ids.insert(id.clone()) {
                continue;
            }

            let is_reasoning = if !entry.variants.is_empty() {
                true
            } else {
                let (levels, default_lvl) = resolve_model_reasoning_spec(&model_name);
                !levels.is_empty() && default_lvl != "none"
            };
            let (ctx, _) = resolve_model_context_window(&model_name);
            models.push(json!({
                "id": id,
                "name": format!("{} · {}", model_name, provider.name),
                "reasoning": is_reasoning,
                "input": resolve_model_input_modalities(&model_name),
                "contextWindow": ctx,
                "maxTokens": 16384,
            }));
        }
    }

    let preferred_model = models.first().and_then(|m| m.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()));

    (models, preferred_model)
}

/// Generate OpenCode models map and preferred model from configured providers
pub fn generate_opencode_models_map(
    providers: &[Provider],
) -> (serde_json::Map<String, Value>, Option<String>) {
    let mut map = serde_json::Map::new();
    let mut preferred_model = None;
    let model_provider_count = count_logical_model_providers(providers);

    for provider in providers.iter().filter(|p| p.enabled) {
        let provider_models = provider_logical_models(provider);
        let provider_prefix = crate::gateway::router::provider_route_prefix(&provider.name);

        for entry in provider_models {
            let model_name = entry.logical_id;
            let is_duplicate = model_provider_count
                .get(&model_name)
                .copied()
                .unwrap_or(0) > 1;

            let id = if model_name.to_lowercase().starts_with(&format!("{}/", provider_prefix)) {
                model_name.clone()
            } else if is_duplicate {
                format!("{}/{}", provider_prefix, model_name)
            } else {
                model_name.clone()
            };

            if map.contains_key(&id) {
                continue;
            }

            if preferred_model.is_none() {
                preferred_model = Some(id.clone());
            }

            map.insert(
                id,
                json!({
                    "name": format!("{} · {}", model_name, provider.name)
                }),
            );
        }
    }

    (map, preferred_model)
}

/// Accurately resolves supported reasoning levels and default effort for a model
pub fn resolve_model_reasoning_spec(model_name: &str) -> (Vec<Value>, &'static str) {
    // 目录只用来补强：聚合商条目的 reasoning 标记并不可靠，
    // 因此目录说 true 时给未知模型补一组通用档位，说 false 时不推翻名称启发式
    let catalog_reasoning = crate::model_catalog::lookup(model_name, None).map(|m| m.reasoning);

    let lower = model_name.to_lowercase();
    let name = lower.split('/').last().unwrap_or(&lower);

    // 0. Non-text / Non-Reasoning Modalities (生图、图像生成、语音、嵌入等辅助模型)
    let is_media_or_aux = name.contains("image")
        || name.contains("imagen")
        || name.contains("dall-e")
        || name.contains("flux")
        || name.contains("embedding")
        || name.contains("embed")
        || name.contains("tts")
        || name.contains("whisper")
        || name.contains("audio")
        || name.contains("realtime");

    if is_media_or_aux {
        return (
            vec![json!({ "description": "Default", "effort": "none" })],
            "none",
        );
    }

    // 1. Explicit Non-Reasoning Models (纯经典非推理模型，不支持思考深度调节)
    let is_openai_chat = name.starts_with("gpt-4")
        || name.starts_with("gpt-3")
        || name.starts_with("chatgpt-4");

    let is_claude_non_thinking = (name.contains("claude-3-5")
        || name.contains("claude-3-opus")
        || name.contains("claude-3-haiku")
        || name.starts_with("claude-2"))
        && !name.contains("thinking");

    let is_gemini_non_thinking = (name.starts_with("gemini-1.")
        || name.starts_with("gemini-pro")
        || name.starts_with("gemini-flash"))
        && !name.contains("thinking")
        && !name.contains("2.")
        && !name.contains("3.");

    let is_deepseek_chat = (name == "deepseek-chat" || name == "deepseek-coder")
        && !name.contains("r1")
        && !name.contains("reason")
        && !name.contains("v4");

    let is_llama_or_qwen_chat = (name.starts_with("llama") || (name.starts_with("qwen") && !name.contains("qwq")))
        && !name.contains("thinking")
        && !name.contains("r1");

    if is_openai_chat
        || is_claude_non_thinking
        || is_gemini_non_thinking
        || is_deepseek_chat
        || is_llama_or_qwen_chat
    {
        return (
            vec![json!({ "description": "Default", "effort": "none" })],
            "none",
        );
    }

    // 2. OpenAI Reasoning Models (o1, o3, gpt-5, gpt-6)
    if name.starts_with("o1") || name.starts_with("o3") {
        return (
            vec![
                json!({ "description": "Low Thinking", "effort": "low" }),
                json!({ "description": "Medium Thinking", "effort": "medium" }),
                json!({ "description": "High Thinking", "effort": "high" }),
            ],
            "medium",
        );
    }

    if name.starts_with("gpt-5") || name.starts_with("gpt-6") {
        return (
            vec![
                json!({ "description": "Fast responses with lighter reasoning", "effort": "low" }),
                json!({ "description": "Balances speed and reasoning depth for everyday tasks", "effort": "medium" }),
                json!({ "description": "Greater reasoning depth for complex problems", "effort": "high" }),
                json!({ "description": "Extra high reasoning depth for complex problems", "effort": "xhigh" }),
                json!({ "description": "Maximum reasoning depth for the hardest problems", "effort": "max" }),
                json!({ "description": "Maximum reasoning with automatic task delegation", "effort": "ultra" }),
            ],
            if name.contains("sol") { "low" } else { "medium" },
        );
    }

    // 2.5 Grok Models (grok-4.6/4.7 支持 low/medium/high/xhigh, grok-4.3 支持 none..high, composer/build/non-reasoning 不调节思考)
    if name.starts_with("grok-") {
        if name.starts_with("grok-composer")
            || name.starts_with("grok-build")
            || name.contains("non-reasoning")
        {
            return (
                vec![json!({ "description": "Default", "effort": "none" })],
                "none",
            );
        }
        if name.starts_with("grok-4.7") || name.starts_with("grok-4.6") {
            return (
                vec![
                    json!({ "description": "Low Thinking", "effort": "low" }),
                    json!({ "description": "Medium Thinking", "effort": "medium" }),
                    json!({ "description": "High Thinking", "effort": "high" }),
                    json!({ "description": "Extra High Thinking", "effort": "xhigh" }),
                ],
                "medium",
            );
        }
        if name.starts_with("grok-4.3") {
            return (
                vec![
                    json!({ "description": "Disable Thinking", "effort": "none" }),
                    json!({ "description": "Low Thinking", "effort": "low" }),
                    json!({ "description": "Medium Thinking", "effort": "medium" }),
                    json!({ "description": "High Thinking", "effort": "high" }),
                ],
                "medium",
            );
        }
        if name.starts_with("grok-4.5")
            || name.starts_with("grok-4.20-multi-agent")
            || name.starts_with("grok-3-mini")
        {
            return (
                vec![
                    json!({ "description": "Low Thinking", "effort": "low" }),
                    json!({ "description": "Medium Thinking", "effort": "medium" }),
                    json!({ "description": "High Thinking", "effort": "high" }),
                ],
                "medium",
            );
        }
    }

    // 3. Claude Extended Thinking (Claude 3.7 Sonnet, Claude 4.x, or explicitly named thinking)
    if name.contains("claude-3-7")
        || name.contains("opus-4")
        || name.contains("sonnet-4")
        || name.contains("thinking")
    {
        return (
            vec![
                json!({ "description": "Disable Thinking", "effort": "none" }),
                json!({ "description": "Low Thinking", "effort": "low" }),
                json!({ "description": "Medium Thinking", "effort": "medium" }),
                json!({ "description": "High Thinking", "effort": "high" }),
            ],
            if name.contains("thinking") {
                "high"
            } else {
                "medium"
            },
        );
    }

    // 4. DeepSeek Reasoning Models (R1, Reasoner, V4)
    if name.contains("reason") || name.contains("r1") || name.contains("deepseek-v4") {
        return (
            vec![
                json!({ "description": "Disable Thinking", "effort": "none" }),
                json!({ "description": "Low Thinking", "effort": "low" }),
                json!({ "description": "Medium Thinking", "effort": "medium" }),
                json!({ "description": "High Thinking", "effort": "high" }),
            ],
            "high",
        );
    }

    // 5. Gemini Reasoning Models (2.5, 3.x, High, Thinking)
    if name.contains("gemini-2.5")
        || name.contains("gemini-3")
        || name.contains("high")
        || name.contains("thinking")
    {
        return (
            vec![
                json!({ "description": "Disable Thinking", "effort": "none" }),
                json!({ "description": "Low Thinking", "effort": "low" }),
                json!({ "description": "Medium Thinking", "effort": "medium" }),
                json!({ "description": "High Thinking", "effort": "high" }),
            ],
            "medium",
        );
    }

    // 6. Other Reasoning Models (QwQ, etc.)
    if name.contains("qwq") {
        return (
            vec![
                json!({ "description": "Disable Thinking", "effort": "none" }),
                json!({ "description": "Low Thinking", "effort": "low" }),
                json!({ "description": "Medium Thinking", "effort": "medium" }),
                json!({ "description": "High Thinking", "effort": "high" }),
            ],
            "medium",
        );
    }

    // 7. General Custom / Unknown Models: Default to none with option to configure
    // 目录已知是推理模型但名称规则不认识时，默认给一组通用档位
    (
        vec![
            json!({ "description": "Default", "effort": "none" }),
            json!({ "description": "Low Thinking", "effort": "low" }),
            json!({ "description": "Medium Thinking", "effort": "medium" }),
            json!({ "description": "High Thinking", "effort": "high" }),
        ],
        if catalog_reasoning == Some(true) {
            "medium"
        } else {
            "none"
        },
    )
}

/// Update Gemini CLI official .env file with gateway base URLs
#[allow(dead_code)]
fn update_gemini_env(original: &str, gateway_url: &str) -> String {
    update_gemini_env_with_model(original, gateway_url, None)
}

fn update_gemini_env_with_model(original: &str, gateway_url: &str, model: Option<&str>) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut found_google = false;
    let mut found_gemini = false;
    let mut found_model = false;

    for line in original.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("GOOGLE_GEMINI_BASE_URL=") {
            lines.push(format!("GOOGLE_GEMINI_BASE_URL={}", gateway_url));
            found_google = true;
        } else if trimmed.starts_with("GEMINI_BASE_URL=") {
            lines.push(format!("GEMINI_BASE_URL={}", gateway_url));
            found_gemini = true;
        } else if trimmed.starts_with("GEMINI_MODEL=") {
            if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
                lines.push(format!("GEMINI_MODEL={}", m));
            }
            found_model = true;
        } else {
            lines.push(line.to_string());
        }
    }

    if !found_google {
        lines.push(format!("GOOGLE_GEMINI_BASE_URL={}", gateway_url));
    }
    if !found_gemini {
        lines.push(format!("GEMINI_BASE_URL={}", gateway_url));
    }
    if !found_model {
        if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
            lines.push(format!("GEMINI_MODEL={}", m));
        }
    }

    lines.join("\n") + "\n"
}

/// Restore Gemini CLI official .env file while preserving user API keys and all other variables
fn restore_gemini_env(
    content: &str,
    original_endpoint: Option<&str>,
    gateway_url: &str,
    orig_model: Option<&str>,
    has_backup: bool,
) -> String {
    let mut lines = Vec::new();
    let clean_orig = original_endpoint.filter(|s| {
        !s.trim().is_empty()
            && !s.contains(gateway_url)
            && !InterceptorManager::is_pivot_local_endpoint(s)
    });
    let mut wrote_model = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("GOOGLE_GEMINI_BASE_URL=") || trimmed.starts_with("GEMINI_BASE_URL=") {
            if let Some(orig) = clean_orig {
                if trimmed.starts_with("GOOGLE_GEMINI_BASE_URL=") {
                    lines.push(format!("GOOGLE_GEMINI_BASE_URL={}", orig));
                } else {
                    lines.push(format!("GEMINI_BASE_URL={}", orig));
                }
            }
            // 若原先没有配置，则直接移除，恢复为官方默认直连
        } else if has_backup && trimmed.starts_with("GEMINI_MODEL=") {
            if let Some(m) = orig_model.filter(|s| !s.trim().is_empty()) {
                lines.push(format!("GEMINI_MODEL={}", m));
                wrote_model = true;
            }
        } else {
            lines.push(line.to_string());
        }
    }

    if has_backup && !wrote_model {
        if let Some(m) = orig_model.filter(|s| !s.trim().is_empty()) {
            lines.push(format!("GEMINI_MODEL={}", m));
        }
    }

    if lines.is_empty() {
        String::new()
    } else {
        lines.join("\n") + "\n"
    }
}

/// Safely write to file via a temporary file + rename to guarantee atomicity and crash-safety
fn atomic_write<P: AsRef<Path>>(path: P, content: &str) -> std::io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let temp_path = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    fs::write(&temp_path, content)?;
    fs::rename(temp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn repeated_enable_preserves_original_cli_configuration() {
        let _lock = crate::lock_test_env();
        let home = std::env::temp_dir().join(format!(
            "pivot-interceptor-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&home).unwrap();
        let old_home = std::env::var_os("HOME");
        std::env::set_var("HOME", &home);

        let result = (|| -> Result<(), String> {
            let db_path = home.join("state.db");
            let db = Database::new(db_path).map_err(|e| e.to_string())?;
            let manager = InterceptorManager::new(db, 16888);

            let claude_original = r#"{"env":{"ANTHROPIC_BASE_URL":"https://claude.example"},"theme":"dark"}"#;
            fs::write(home.join(".claude.json"), claude_original).map_err(|e| e.to_string())?;
            manager.toggle_claude_code(true)?;
            manager.toggle_claude_code(true)?;
            manager.toggle_claude_code(false)?;
            let claude_actual: Value = serde_json::from_str(&fs::read_to_string(home.join(".claude.json")).map_err(|e| e.to_string())?).unwrap();
            let claude_expected: Value = serde_json::from_str(claude_original).unwrap();
            assert_eq!(claude_actual, claude_expected);

            let codex_dir = home.join(".codex");
            fs::create_dir_all(&codex_dir).map_err(|e| e.to_string())?;
            let codex_original = "model = \"gpt-4o\"\n\n";
            fs::write(codex_dir.join("config.toml"), codex_original)
                .map_err(|e| e.to_string())?;
            manager.toggle_codex(true)?;
            manager.toggle_codex(true)?;
            manager.toggle_codex(false)?;
            let codex_actual: toml::Value = toml::from_str(&fs::read_to_string(codex_dir.join("config.toml")).map_err(|e| e.to_string())?).unwrap();
            let codex_expected: toml::Value = toml::from_str(codex_original).unwrap();
            assert_eq!(codex_actual, codex_expected);

            let gemini_dir = home.join(".gemini");
            fs::create_dir_all(&gemini_dir).map_err(|e| e.to_string())?;
            let gemini_original = "{\"theme\":\"dark\",\"baseUrl\":\"https://gemini.example\"}";
            fs::write(gemini_dir.join("config.json"), gemini_original)
                .map_err(|e| e.to_string())?;
            manager.toggle_gemini_cli(true)?;
            manager.toggle_gemini_cli(true)?;
            manager.toggle_gemini_cli(false)?;
            let gemini_actual: Value = serde_json::from_str(&fs::read_to_string(gemini_dir.join("config.json")).map_err(|e| e.to_string())?).unwrap();
            let gemini_expected: Value = serde_json::from_str(gemini_original).unwrap();
            assert_eq!(gemini_actual, gemini_expected);

            let pi_dir = home.join(".pi").join("agent");
            fs::create_dir_all(&pi_dir).map_err(|e| e.to_string())?;
            let pi_models_original = r#"{"providers":{"other":{"baseUrl":"https://pi.example","api":"openai-completions","apiKey":"sk-other"}}}"#;
            let pi_settings_original = r#"{"defaultProvider":"other","defaultModel":"gpt-4o"}"#;
            fs::write(pi_dir.join("models.json"), pi_models_original).map_err(|e| e.to_string())?;
            fs::write(pi_dir.join("settings.json"), pi_settings_original).map_err(|e| e.to_string())?;

            manager.toggle_pi(true)?;
            let pi_intercepted = manager.get_pi_status();
            assert!(pi_intercepted.is_intercepted);
            let models_content = fs::read_to_string(pi_dir.join("models.json")).unwrap();
            assert!(models_content.contains("http://127.0.0.1:16888/v1"));
            let settings_content = fs::read_to_string(pi_dir.join("settings.json")).unwrap();
            assert!(settings_content.contains("\"defaultProvider\": \"pivot\""));

            manager.toggle_pi(true)?;
            manager.toggle_pi(false)?;

            let pi_models_actual: Value = serde_json::from_str(&fs::read_to_string(pi_dir.join("models.json")).unwrap()).unwrap();
            let pi_models_expected: Value = serde_json::from_str(pi_models_original).unwrap();
            assert_eq!(pi_models_actual, pi_models_expected);

            let pi_settings_actual: Value = serde_json::from_str(&fs::read_to_string(pi_dir.join("settings.json")).unwrap()).unwrap();
            let pi_settings_expected: Value = serde_json::from_str(pi_settings_original).unwrap();
            assert_eq!(pi_settings_actual, pi_settings_expected);
            Ok(())
        })();

        if let Some(home) = old_home {
            std::env::set_var("HOME", home);
        } else {
            std::env::remove_var("HOME");
        }
            let _ = fs::remove_dir_all(&home);
        result.unwrap();
    }

    #[test]
    fn test_update_codex_config_toml_modern_format() {
        let original = r#"model_provider = "custom"
model = "gpt-6-astra"

[model_providers.custom]
name = "OpenAI"
base_url = "https://sub2api.vonote.com"
requires_openai_auth = true
wire_api = "responses"

[desktop]
followUpQueueMode = "queue"
"#;
        let updated = update_codex_config_toml(
            original,
            "http://127.0.0.1:16888/v1",
            Some("pivot-model-catalog.json"),
            None,
        )
        .unwrap();
        assert!(updated.contains("http://127.0.0.1:16888/v1"));
        assert!(updated.contains("model_catalog_json = \"pivot-model-catalog.json\""));
        assert!(updated.contains("[desktop]"));
        assert!(updated.contains("followUpQueueMode = \"queue\""));
        assert!(!updated.contains("https://sub2api.vonote.com"));
        assert!(updated.contains("supports_websockets = false"));
    }

    #[test]
    fn test_generate_codex_catalog_json() {
        let provider1 = Provider {
            id: "p1".to_string(),
            name: "DeepSeek".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.deepseek.com".to_string(),
            preset_id: None,
            auth_type: None,
            api_keys: vec!["sk-test".to_string()],
            models: vec!["deepseek-v4-pro".to_string(), "deepseek-reasoner".to_string()],
            default_model: None,
            is_default: false,
            enabled: true,
            priority: 10,
            weight: 1,
            timeout_secs: 30,
            latency_ms: None,
            created_at: None,
            updated_at: None,
        };
        let provider2 = Provider {
            id: "p2".to_string(),
            name: "Work".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://work.example.com".to_string(),
            preset_id: None,
            auth_type: None,
            api_keys: vec!["sk-work".to_string()],
            models: vec!["gpt-6-astra".to_string()],
            default_model: Some("gpt-6-astra".to_string()),
            is_default: true,
            enabled: true,
            priority: 20,
            weight: 1,
            timeout_secs: 30,
            latency_ms: None,
            created_at: None,
            updated_at: None,
        };

        let catalog = generate_codex_catalog_json(&[provider1, provider2]);
        let models = catalog["models"].as_array().expect("models must be array");
        assert_eq!(models.len(), 3);
        assert_eq!(models[0]["slug"], "deepseek-v4-pro");
        assert_eq!(models[0]["display_name"], "deepseek-v4-pro · DeepSeek");
        assert_eq!(models[1]["slug"], "deepseek-reasoner");
        assert_eq!(models[1]["display_name"], "deepseek-reasoner · DeepSeek");
        assert_eq!(models[1]["default_reasoning_level"], "high");
        assert_eq!(models[2]["slug"], "gpt-6-astra");
        assert_eq!(models[2]["display_name"], "gpt-6-astra · Work");
        assert!(models[2]["context_window"] == 272000 || models[2]["context_window"] == 1050000);
        assert!(models[2]["max_context_window"] == 872000 || models[2]["max_context_window"] == 1050000);
        let levels = models[2]["supported_reasoning_levels"].as_array().unwrap();
        assert_eq!(levels.len(), 6);
        assert_eq!(levels[5]["effort"], "ultra");
    }

    #[test]
    fn test_generate_pi_models_list() {
        let provider1 = Provider {
            id: "p1".to_string(),
            name: "Anthropic".to_string(),
            protocol: "anthropic".to_string(),
            base_url: "https://api.anthropic.com".to_string(),
            preset_id: None,
            auth_type: None,
            api_keys: vec!["sk-ant".to_string()],
            models: vec!["claude-3-7-sonnet".to_string()],
            default_model: Some("claude-3-7-sonnet".to_string()),
            is_default: true,
            enabled: true,
            priority: 10,
            weight: 1,
            timeout_secs: 30,
            latency_ms: None,
            created_at: None,
            updated_at: None,
        };

        let (models, preferred_model) = generate_pi_models_list(&[provider1]);
        assert!(!models.is_empty());
        // 模型不重名时用原名，且 defaultModel 必须指向清单里真实存在的 id
        assert_eq!(preferred_model, Some("claude-3-7-sonnet".to_string()));
        let sonnet_count = models.iter().filter(|m| m["id"] == "claude-3-7-sonnet").count();
        assert_eq!(sonnet_count, 1, "每个模型在清单里只能出现一次");
    }

    #[test]
    fn test_resolve_model_input_modalities() {
        assert_eq!(resolve_model_input_modalities("gpt-4o-mini"), vec!["text", "image"]);
        assert_eq!(resolve_model_input_modalities("claude-3-7-sonnet"), vec!["text", "image"]);
        assert_eq!(resolve_model_input_modalities("gemini-2.5-pro"), vec!["text", "image"]);
        assert_eq!(resolve_model_input_modalities("qwen2.5-vl-72b"), vec!["text", "image"]);
        // 未识别的模型保守只声明 text，避免上游 400
        assert_eq!(resolve_model_input_modalities("deepseek-v4-pro"), vec!["text"]);
        assert_eq!(resolve_model_input_modalities("gpt-3.5-turbo"), vec!["text"]);
        // 辅助模型不接收图片输入
        assert_eq!(resolve_model_input_modalities("gpt-image-1"), vec!["text"]);
        assert_eq!(resolve_model_input_modalities("text-embedding-3-large"), vec!["text"]);
    }

    #[test]
    fn test_resolve_model_reasoning_spec() {
        // Non-reasoning models
        let (levels, default_lvl) = resolve_model_reasoning_spec("gpt-4o");
        assert_eq!(default_lvl, "none");
        assert_eq!(levels.len(), 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("claude-3-5-sonnet-20241022");
        assert_eq!(default_lvl, "none");
        assert_eq!(levels.len(), 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("gemini-1.5-flash");
        assert_eq!(default_lvl, "none");
        assert_eq!(levels.len(), 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("deepseek-chat");
        assert_eq!(default_lvl, "none");
        assert_eq!(levels.len(), 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("gemini-3.1-flash-image");
        assert_eq!(default_lvl, "none");
        assert_eq!(levels.len(), 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("dall-e-3");
        assert_eq!(default_lvl, "none");
        assert_eq!(levels.len(), 1);

        // Reasoning models
        let (levels, default_lvl) = resolve_model_reasoning_spec("claude-3-7-sonnet-20250219");
        assert_eq!(default_lvl, "medium");
        assert!(levels.len() > 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("claude-opus-4-6-thinking");
        assert_eq!(default_lvl, "high");
        assert!(levels.len() > 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("deepseek-reasoner");
        assert_eq!(default_lvl, "high");
        assert!(levels.len() > 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("gemini-3.8-flash-high");
        assert_eq!(default_lvl, "medium");
        assert!(levels.len() > 1);

        let (levels, default_lvl) = resolve_model_reasoning_spec("gpt-5.6-sol");
        assert_eq!(default_lvl, "low");
        assert_eq!(levels.len(), 6);
        assert_eq!(levels[5]["effort"], "ultra");

        let (levels, default_lvl) = resolve_model_reasoning_spec("gpt-6-astra");
        assert_eq!(default_lvl, "medium");
        assert_eq!(levels.len(), 6);
        assert_eq!(levels[0]["effort"], "low");
        assert_eq!(levels[4]["effort"], "max");
        assert_eq!(levels[5]["effort"], "ultra");

        let (cw, mcw) = resolve_model_context_window("gpt-6-astra");
        assert_eq!(cw, 1_050_000);
        assert!(mcw == 128_000 || mcw == 1_050_000);

        assert_eq!(resolve_model_context_window("gemini-4-hydrogen-high").0, 1_048_576);
        assert_eq!(resolve_model_context_window("deepseek-flash").0, 1_048_576);
        assert_eq!(resolve_model_context_window("claude-fable-5-1-reversed").0, 1_000_000);
        assert_eq!(resolve_model_context_window("gpt-4.1-mini").0, 1_047_576);
        assert_eq!(resolve_model_context_window("claude-3-5-sonnet-20241022").0, 200_000);
        assert_eq!(resolve_model_context_window("gpt-5.2").0, 400_000);
        assert_eq!(resolve_model_context_window("gpt-5.2[1m]").0, 1_000_000);
    }

    #[test]
    fn test_update_gemini_env() {
        let original = "GEMINI_API_KEY=sk-test1234\nGOOGLE_GEMINI_BASE_URL=https://old.proxy.com\n";
        let updated = update_gemini_env(original, "http://127.0.0.1:16888");
        assert!(updated.contains("GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:16888"));
        assert!(updated.contains("GEMINI_BASE_URL=http://127.0.0.1:16888"));
        assert!(updated.contains("GEMINI_API_KEY=sk-test1234"));
    }

    #[test]
    fn test_detect_third_party_endpoint_and_conflict() {
        let _lock = crate::lock_test_env();
        let home = std::env::temp_dir().join(format!(
            "pivot-conflict-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&home).unwrap();
        let old_home = std::env::var_os("HOME");
        std::env::set_var("HOME", &home);

        let result = (|| -> Result<(), String> {
            let db_path = home.join("state.db");
            let db = Database::new(db_path).map_err(|e| e.to_string())?;
            let manager = InterceptorManager::new(db, 16888);

            // 1. Claude Code
            // 官方地址不应报警
            fs::write(
                home.join(".claude.json"),
                r#"{"anthropicBaseUrl":"https://api.anthropic.com"}"#,
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(manager.detect_third_party_endpoint("claude_code"), None);
            assert_eq!(manager.check_third_party_conflict("claude_code", false), None);

            // 第三方代理地址应当被检出并给出提示
            fs::write(
                home.join(".claude.json"),
                r#"{"anthropicBaseUrl":"https://my-proxy.example.com"}"#,
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(
                manager.detect_third_party_endpoint("claude_code"),
                Some("https://my-proxy.example.com".to_string())
            );
            assert!(manager
                .check_third_party_conflict("claude_code", false)
                .unwrap()
                .contains("https://my-proxy.example.com"));

            // 验证现代 ~/.claude/settings.json 中的第三方端点优先检出
            let claude_dir = home.join(".claude");
            fs::create_dir_all(&claude_dir).map_err(|e| e.to_string())?;
            fs::write(
                claude_dir.join("settings.json"),
                r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:8317"}}"#,
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(
                manager.detect_third_party_endpoint("claude_code"),
                Some("http://127.0.0.1:8317".to_string())
            );
            assert!(manager
                .check_third_party_conflict("claude_code", false)
                .unwrap()
                .contains("http://127.0.0.1:8317"));
            // 验证争夺冲突提示 (is_overwritten = true)
            assert!(manager
                .check_third_party_conflict("claude_code", true)
                .unwrap()
                .contains("停止自动覆盖"));
            let claude_tp = manager.get_third_party_config("claude_code").unwrap();
            assert_eq!(claude_tp.endpoint, "http://127.0.0.1:8317");
            assert!(claude_tp.suggested_name.contains("本地代理"));
            assert_eq!(claude_tp.protocol, "anthropic");

            // 2. Codex
            let codex_dir = home.join(".codex");
            fs::create_dir_all(&codex_dir).map_err(|e| e.to_string())?;
            fs::write(
                codex_dir.join("config.toml"),
                "base_url = \"https://api.openai.com/v1\"\n",
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(manager.detect_third_party_endpoint("codex_cli"), None);
            assert_eq!(manager.check_third_party_conflict("codex_cli", false), None);

            fs::write(
                codex_dir.join("config.toml"),
                "base_url = \"https://sub2api.vonote.com\"\n",
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(
                manager.detect_third_party_endpoint("codex_cli"),
                Some("https://sub2api.vonote.com".to_string())
            );
            assert!(manager
                .check_third_party_conflict("codex_cli", false)
                .unwrap()
                .contains("https://sub2api.vonote.com"));
            let codex_tp = manager.get_third_party_config("codex_cli").unwrap();
            assert_eq!(codex_tp.endpoint, "https://sub2api.vonote.com");
            assert_eq!(codex_tp.protocol, "openai");

            // 3. Gemini CLI
            let gemini_dir = home.join(".gemini");
            fs::create_dir_all(&gemini_dir).map_err(|e| e.to_string())?;
            fs::write(
                gemini_dir.join(".env"),
                "GOOGLE_GEMINI_BASE_URL=\"https://gemini-proxy.com\"\n",
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(
                manager.detect_third_party_endpoint("gemini_cli"),
                Some("https://gemini-proxy.com".to_string())
            );
            assert!(manager
                .check_third_party_conflict("gemini_cli", false)
                .unwrap()
                .contains("https://gemini-proxy.com"));
            let gemini_tp = manager.get_third_party_config("gemini_cli").unwrap();
            assert_eq!(gemini_tp.endpoint, "https://gemini-proxy.com");
            assert_eq!(gemini_tp.protocol, "gemini");

            // 4. Pi Agent
            let pi_dir = home.join(".pi").join("agent");
            fs::create_dir_all(&pi_dir).map_err(|e| e.to_string())?;
            fs::write(
                pi_dir.join("models.json"),
                r#"{"providers":{"thirdparty":{"baseUrl":"https://pi-proxy.example.com/v1","apiKey":"sk-pi-123"}}}"#,
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(
                manager.detect_third_party_endpoint("pi"),
                Some("https://pi-proxy.example.com/v1".to_string())
            );
            assert!(manager
                .check_third_party_conflict("pi", false)
                .unwrap()
                .contains("https://pi-proxy.example.com/v1"));
            let pi_tp = manager.get_third_party_config("pi").unwrap();
            assert_eq!(pi_tp.endpoint, "https://pi-proxy.example.com/v1");
            assert_eq!(pi_tp.auth_token, Some("sk-pi-123".to_string()));
            assert_eq!(pi_tp.protocol, "openai");

            Ok(())
        })();

        if let Some(h) = old_home {
            std::env::set_var("HOME", h);
        } else {
            std::env::remove_var("HOME");
        }
        let _ = fs::remove_dir_all(&home);
        result.unwrap();
    }

    #[test]
    fn test_claude_settings_incremental_patch_preserves_new_user_configs() {
        let _lock = crate::lock_test_env();
        let home = std::env::temp_dir().join(format!(
            "pivot-inc-patch-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&home).unwrap();
        let old_home = std::env::var_os("HOME");
        std::env::set_var("HOME", &home);

        let result = (|| -> Result<(), String> {
            let db_path = home.join("state.db");
            let db = Database::new(db_path).map_err(|e| e.to_string())?;
            let manager = InterceptorManager::new(db, 16888);

            let claude_dir = home.join(".claude");
            fs::create_dir_all(&claude_dir).map_err(|e| e.to_string())?;
            let settings_file = claude_dir.join("settings.json");

            // 1. 用户最初的配置
            let initial = r#"{
  "permissions": {
    "allow": ["Bash(git status*)"]
  },
  "theme": "dark"
}"#;
            fs::write(&settings_file, initial).map_err(|e| e.to_string())?;

            // 2. 开启接管
            manager.toggle_claude_code(true)?;
            let intercepted_content = fs::read_to_string(&settings_file).map_err(|e| e.to_string())?;
            assert!(intercepted_content.contains("http://127.0.0.1:16888"));

            // 3. 模拟用户在接管期间使用 Claude Code，授权了新命令，并新增了 hook
            let mut v: Value = serde_json::from_str(&intercepted_content).map_err(|e| e.to_string())?;
            v["permissions"]["allow"] = json!(["Bash(git status*)", "Bash(cargo test*)"]);
            v["hooks"] = json!({ "PostToolUse": [{ "matcher": "*" }] });
            fs::write(&settings_file, serde_json::to_string_pretty(&v).unwrap()).map_err(|e| e.to_string())?;

            // 4. 关闭接管
            manager.toggle_claude_code(false)?;
            let restored_content = fs::read_to_string(&settings_file).map_err(|e| e.to_string())?;
            let restored: Value = serde_json::from_str(&restored_content).map_err(|e| e.to_string())?;

            // 验证：网关地址被安全移除
            assert_eq!(restored.get("env").and_then(|e| e.get("ANTHROPIC_BASE_URL")), None);
            // 验证：用户在接管期间新授权的命令和新设置的 hooks 100% 完整保留！
            let allowed = restored["permissions"]["allow"].as_array().unwrap();
            assert_eq!(allowed.len(), 2);
            assert_eq!(allowed[1], "Bash(cargo test*)");
            assert!(restored.get("hooks").is_some());
            assert_eq!(restored["theme"], "dark");

            Ok(())
        })();

        if let Some(h) = old_home {
            std::env::set_var("HOME", h);
        } else {
            std::env::remove_var("HOME");
        }
        let _ = fs::remove_dir_all(&home);
        result.unwrap();
    }

    #[test]
    fn test_generate_claude_model_picker() {
        let provider1 = Provider {
            id: "p1".to_string(),
            name: "DeepSeek".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://api.deepseek.com".to_string(),
            preset_id: None,
            auth_type: None,
            api_keys: vec!["sk-test".to_string()],
            models: vec!["deepseek-v4-pro".to_string(), "deepseek-reasoner".to_string()],
            default_model: None,
            is_default: false,
            enabled: true,
            priority: 10,
            weight: 1,
            timeout_secs: 30,
            latency_ms: None,
            created_at: None,
            updated_at: None,
        };
        let provider2 = Provider {
            id: "p2".to_string(),
            name: "Work".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://work.example.com".to_string(),
            preset_id: None,
            auth_type: None,
            api_keys: vec!["sk-work".to_string()],
            models: vec!["gpt-6-astra".to_string()],
            default_model: Some("gpt-6-astra".to_string()),
            is_default: true,
            enabled: true,
            priority: 20,
            weight: 1,
            timeout_secs: 30,
            latency_ms: None,
            created_at: None,
            updated_at: None,
        };

        let picker = generate_claude_model_picker(&[provider1, provider2]);
        assert_eq!(picker["replaceBuiltInOptions"], true);
        let options = picker["options"].as_array().expect("options must be array");

        // Models (>= 1M 映射到原生 1M 基底，非 1M 保持 200k 基底)
        assert_eq!(options[0]["model"], "deepseek-v4-pro");
        assert_eq!(options[0]["behavesAs"], "claude-sonnet-5");
        assert_eq!(options[1]["model"], "deepseek-reasoner");
        assert_eq!(options[1]["behavesAs"], "claude-opus-4-6");
        assert_eq!(options[2]["model"], "gpt-6-astra");
        assert_eq!(options[2]["behavesAs"], "claude-sonnet-5");

        // Test explicit non-reasoning vs reasoning & 1M context window helpers
        assert_eq!(resolve_claude_behaves_as("gpt-4o"), "claude-3-5-haiku");
        assert_eq!(resolve_claude_behaves_as("gpt-4o-mini"), "claude-3-5-haiku");
        assert_eq!(resolve_claude_behaves_as("gpt-4.1"), "claude-sonnet-5");
        assert_eq!(resolve_claude_behaves_as("gpt-4.1-mini"), "claude-sonnet-5");
        assert_eq!(resolve_claude_behaves_as("gemini-4-argon"), "claude-sonnet-5");
        assert_eq!(resolve_claude_behaves_as("gemini-4-hydrogen-high"), "claude-sonnet-5");
        assert_eq!(resolve_claude_behaves_as("deepseek-flash"), "claude-sonnet-5");
        assert_eq!(resolve_claude_behaves_as("gemini-3.8-flash-high"), "claude-sonnet-5");
        assert_eq!(resolve_claude_behaves_as("claude-fable-5-2"), "claude-opus-4-7");
        assert_eq!(resolve_claude_behaves_as("claude-opus-4-6-thinking"), "claude-opus-4-7");
        assert_eq!(resolve_claude_behaves_as("gpt-5.2"), "claude-sonnet-4-6");
        assert_eq!(resolve_claude_behaves_as("kimi-k2.6"), "claude-sonnet-4-6");
        assert_eq!(resolve_claude_behaves_as("claude-3-5-sonnet-20241022"), "claude-3-5-haiku");
    }

    #[test]
    fn test_generate_opencode_models_map() {
        let provider1 = Provider {
            id: "p1".to_string(),
            name: "OpenCode".to_string(),
            protocol: "openai".to_string(),
            base_url: "https://opencode.ai/zen/go/v1".to_string(),
            preset_id: Some("opencode".to_string()),
            auth_type: None,
            api_keys: vec!["oc_sk_test".to_string()],
            models: vec!["deepseek-reasoner".to_string(), "kimi-k1.5".to_string()],
            default_model: None,
            is_default: false,
            enabled: true,
            priority: 10,
            weight: 1,
            timeout_secs: 30,
            latency_ms: None,
            created_at: None,
            updated_at: None,
        };

        let (map, preferred) = generate_opencode_models_map(&[provider1]);
        assert_eq!(preferred, Some("deepseek-reasoner".to_string()));
        assert!(map.contains_key("deepseek-reasoner"));
        assert!(map.contains_key("kimi-k1.5"));
        assert_eq!(map["deepseek-reasoner"]["name"], "deepseek-reasoner · OpenCode");
    }

    #[test]
    fn test_parse_jsonc_preserving_safety_comments_and_rejects_broken() {
        let jsonc = r#"{
            // line comment
            "env": {
                "FOO": "bar", /* inline comment */
            },
        }"#;
        let parsed = InterceptorManager::parse_jsonc_preserving_safety(jsonc).unwrap();
        assert_eq!(parsed["env"]["FOO"], "bar");

        let invalid = r#"{ "env": { "FOO": "#;
        assert!(InterceptorManager::parse_jsonc_preserving_safety(invalid).is_err());
    }

    #[test]
    fn test_resolve_default_tool_model_adds_prefix_on_duplicate() {
        let make_provider = |id: &str, name: &str| Provider {
            id: id.to_string(),
            name: name.to_string(),
            protocol: "anthropic".to_string(),
            base_url: "https://example.com".to_string(),
            preset_id: None,
            auth_type: None,
            api_keys: vec!["sk-test".to_string()],
            models: vec!["claude-sonnet-4-6".to_string()],
            default_model: None,
            is_default: false,
            enabled: true,
            priority: 1,
            weight: 1,
            timeout_secs: 30,
            latency_ms: None,
            created_at: None,
            updated_at: None,
        };
        let p1 = make_provider("1", "My Proxy One");
        let p2 = make_provider("2", "Backup Proxy");
        let selected = resolve_default_tool_model("claude_code", &[p1, p2]);
        assert_eq!(selected, Some("my-proxy-one/claude-sonnet-4-6".to_string()));
    }

    #[test]
    fn test_antigravity_variants_collapse_in_claude_and_codex_pickers() {
        let antigravity = Provider {
            id: "ag".to_string(),
            name: "Antigravity".to_string(),
            protocol: "gemini".to_string(),
            base_url: "https://daily-cloudcode-pa.googleapis.com".to_string(),
            preset_id: Some("antigravity".to_string()),
            auth_type: Some("subscription_pool".to_string()),
            api_keys: vec![],
            models: vec![
                "gemini-4-neon-low".to_string(),
                "gemini-4-neon-medium".to_string(),
                "gemini-4-neon-high".to_string(),
                "gemini-4-neon-xhigh".to_string(),
                "gemini-3.8-flash-low".to_string(),
                "gemini-3.8-flash-medium".to_string(),
                "gemini-3.8-flash-high".to_string(),
                "claude-opus-4-6-thinking".to_string(),
            ],
            default_model: None,
            is_default: false,
            enabled: true,
            priority: 10,
            weight: 1,
            timeout_secs: 60,
            latency_ms: None,
            created_at: None,
            updated_at: None,
        };

        let picker = generate_claude_model_picker(std::slice::from_ref(&antigravity));
        let options = picker["options"].as_array().unwrap();
        assert_eq!(options.len(), 3);
        assert_eq!(options[0]["model"], "gemini-4-neon");
        assert!(options[0]["description"]
            .as_str()
            .unwrap()
            .contains("Low / Med / High / XHigh"));
        assert_eq!(options[1]["model"], "gemini-3.8-flash");
        assert!(options[1]["description"]
            .as_str()
            .unwrap()
            .contains("Low / Med / High"));
        assert_eq!(options[2]["model"], "claude-opus-4-6-thinking");

        let codex = generate_codex_catalog_json(&[antigravity]);
        let codex_models = codex["models"].as_array().unwrap();
        assert_eq!(codex_models.len(), 3);
        assert_eq!(codex_models[0]["slug"], "gemini-4-neon");
        assert_eq!(codex_models[0]["default_reasoning_level"], "medium");
        let neon_levels = codex_models[0]["supported_reasoning_levels"]
            .as_array()
            .unwrap();
        assert_eq!(neon_levels.len(), 4);
        assert_eq!(neon_levels[3]["effort"], "xhigh");

        assert_eq!(codex_models[1]["slug"], "gemini-3.8-flash");
        let g38_levels = codex_models[1]["supported_reasoning_levels"]
            .as_array()
            .unwrap();
        assert_eq!(g38_levels.len(), 3);
        assert_eq!(g38_levels[2]["effort"], "high");
    }

    #[test]
    fn test_restore_codex_config_toml_cleans_dangling_model_provider() {
        let intercepted = r#"
model = "pivot-slug"
model_provider = "custom"
model_catalog_json = "pivot_models.json"

[model_providers.custom]
name = "Pivot"
base_url = "http://127.0.0.1:16888/v1"

[model_providers.other]
name = "Other"
base_url = "https://api.other.com/v1"
"#;
        let restored = restore_codex_config_toml_with_backup(
            intercepted,
            None,
            "pivot_models.json",
            Some("o3"),
            None,
            true,
        )
        .unwrap();
        let val: toml::Value = toml::from_str(&restored).unwrap();
        let tbl = val.as_table().unwrap();
        assert_eq!(tbl.get("model").and_then(|v| v.as_str()), Some("o3"));
        assert!(!tbl.contains_key("model_provider"));
        assert!(!tbl.contains_key("model_catalog_json"));
        let providers = tbl.get("model_providers").unwrap().as_table().unwrap();
        assert!(!providers.contains_key("custom"));
        assert!(providers.contains_key("other"));
    }

    #[test]
    fn test_claude_code_syncs_and_restores_small_fast_and_haiku_models() {
        let _lock = crate::lock_test_env();
        let home = std::env::temp_dir().join(format!(
            "pivot-claude-aux-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&home).unwrap();
        let old_home = std::env::var_os("HOME");
        std::env::set_var("HOME", &home);

        let result = (|| -> Result<(), String> {
            let db_path = home.join("state.db");
            let db = Database::new(db_path).map_err(|e| e.to_string())?;
            let manager = InterceptorManager::new(db, 16888);

            let claude_dir = home.join(".claude");
            fs::create_dir_all(&claude_dir).map_err(|e| e.to_string())?;
            let settings_file = claude_dir.join("settings.json");

            let initial = r#"{
  "env": {
    "ANTHROPIC_SMALL_FAST_MODEL": "legacy-fast"
  },
  "theme": "dark"
}"#;
            fs::write(&settings_file, initial).map_err(|e| e.to_string())?;

            manager.set_tool_model("claude_code", Some("gemini-4-hydrogen-high"))?;
            manager.toggle_claude_code(true)?;

            let intercepted: Value = serde_json::from_str(
                &fs::read_to_string(&settings_file).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(intercepted["model"], "gemini-4-hydrogen-high");
            assert_eq!(intercepted["env"]["ANTHROPIC_MODEL"], "gemini-4-hydrogen-high");
            assert_eq!(
                intercepted["env"]["ANTHROPIC_SMALL_FAST_MODEL"],
                "gemini-4-hydrogen-high"
            );
            assert_eq!(
                intercepted["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"],
                "gemini-4-hydrogen-high"
            );

            manager.toggle_claude_code(false)?;
            let restored: Value = serde_json::from_str(
                &fs::read_to_string(&settings_file).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            assert_eq!(restored["env"].get("ANTHROPIC_MODEL"), None);
            assert_eq!(
                restored["env"].get("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
                None
            );
            assert_eq!(restored["env"]["ANTHROPIC_SMALL_FAST_MODEL"], "legacy-fast");
            Ok(())
        })();

        if let Some(h) = old_home {
            std::env::set_var("HOME", h);
        } else {
            std::env::remove_var("HOME");
        }
        let _ = fs::remove_dir_all(&home);
        result.unwrap();
    }
}

